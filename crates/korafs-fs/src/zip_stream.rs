use chrono::{DateTime, Datelike, Local, Timelike};
use std::path::{Path, PathBuf};
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};

const U32_MAX: u64 = 0xFFFF_FFFF;
const FLAG_UTF8: u16 = 0x0800;
const FLAG_DATA_DESCRIPTOR: u16 = 0x0008;

const CRC32_TABLE: [u32; 256] = const {
    let mut table = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut c = i as u32;
        let mut k = 0;
        while k < 8 {
            c = if c & 1 != 0 {
                0xEDB8_8320 ^ (c >> 1)
            } else {
                c >> 1
            };
            k += 1;
        }
        table[i] = c;
        i += 1;
    }
    table
};

fn crc32_update(mut crc: u32, data: &[u8]) -> u32 {
    for &b in data {
        crc = CRC32_TABLE[((crc ^ u32::from(b)) & 0xFF) as usize] ^ (crc >> 8);
    }
    crc
}

fn dos_datetime(t: Option<std::time::SystemTime>) -> (u16, u16) {
    let Some(st) = t else { return (0, 0x0021) };
    let dt: DateTime<Local> = st.into();
    let y = dt.year().clamp(1980, 2107) as u16;
    let m = dt.month() as u16;
    let d = dt.day() as u16;
    let hh = dt.hour() as u16;
    let mm = dt.minute() as u16;
    let ss = (dt.second() / 2) as u16;
    ((hh << 11) | (mm << 5) | ss, ((y - 1980) << 9) | (m << 5) | d)
}

#[derive(Clone, Debug)]
pub struct ZipEntryPlan {
    pub fs_path: PathBuf,
    pub archive_name: String,
    pub is_dir: bool,
    pub size: u64,
    pub dos_time: u16,
    pub dos_date: u16,
    pub local_offset: u64,
    pub is_zip64_size: bool,
    pub need_cd_z64_uncomp: bool,
    pub need_cd_z64_comp: bool,
    pub need_cd_z64_off: bool,
}

pub struct ZipPlan {
    pub entries: Vec<ZipEntryPlan>,
    pub cd_offset: u64,
    pub cd_size: u64,
    pub need_zip64_eocd: bool,
    pub total_size: u64,
}

impl ZipPlan {
    pub fn from_dir(root: &Path, root_label: &str, include_hidden: bool) -> Result<Self, std::io::Error> {
        let base_prefix = if root_label.trim().is_empty() {
            "archive"
        } else {
            root_label.trim()
        };
        let mut raw = Vec::new();
        let root_meta = std::fs::symlink_metadata(root).ok();
        let (rt, rd) = dos_datetime(root_meta.and_then(|m| m.modified().ok()));
        raw.push((root.to_path_buf(), format!("{base_prefix}/"), true, 0u64, rt, rd));
        collect_dir_recursive(root, base_prefix, include_hidden, &mut raw)?;
        Ok(Self::from_raw_entries(raw))
    }

    pub fn from_entries(items: &[(PathBuf, String)], include_hidden: bool) -> Result<Self, std::io::Error> {
        let mut raw = Vec::new();
        let mut used_names = std::collections::HashSet::<String>::new();
        for (path, raw_label) in items {
            let base = if raw_label.trim().is_empty() {
                path.file_name()
                    .and_then(|n| n.to_str())
                    .filter(|s| !s.is_empty())
                    .unwrap_or("item")
                    .to_string()
            } else {
                raw_label.trim().to_string()
            };
            let mut label = base.clone();
            let mut seq = 2usize;
            while !used_names.insert(label.to_lowercase()) {
                if let Some((stem, ext)) = base.rsplit_once('.')
                    && !stem.is_empty()
                    && !path.is_dir()
                {
                    label = format!("{stem} ({seq}).{ext}");
                } else {
                    label = format!("{base} ({seq})");
                }
                seq += 1;
            }
            let meta = match std::fs::symlink_metadata(path) {
                Ok(m) => m,
                Err(_) => continue,
            };
            let (t, d) = dos_datetime(meta.modified().ok());
            if meta.is_dir() {
                raw.push((path.clone(), format!("{label}/"), true, 0u64, t, d));
                collect_dir_recursive(path, &label, include_hidden, &mut raw)?;
            } else if meta.is_file() {
                raw.push((path.clone(), label, false, meta.len(), t, d));
            }
        }
        Ok(Self::from_raw_entries(raw))
    }

    fn from_raw_entries(raw: Vec<(PathBuf, String, bool, u64, u16, u16)>) -> Self {
        let mut offset = 0u64;
        let mut entries = Vec::with_capacity(raw.len());
        let mut cd_size = 0u64;
        let mut any_z64_size = false;

        for (fs_path, archive_name, is_dir, size, dos_time, dos_date) in raw {
            let name_len = archive_name.len() as u64;
            let is_zip64_size = !is_dir && size >= U32_MAX;
            if is_zip64_size {
                any_z64_size = true;
            }
            let local_offset = offset;
            let lfh_len = 30 + name_len + if is_zip64_size { 20 } else { 0 };
            let dd_len = if is_dir {
                0
            } else if is_zip64_size {
                24
            } else {
                16
            };
            offset += lfh_len + size + dd_len;

            let need_cd_z64_uncomp = !is_dir && size >= U32_MAX;
            let need_cd_z64_comp = !is_dir && size >= U32_MAX;
            let need_cd_z64_off = local_offset >= U32_MAX;
            let z64_fields = usize::from(need_cd_z64_uncomp)
                + usize::from(need_cd_z64_comp)
                + usize::from(need_cd_z64_off);
            let z64_extra_len = if z64_fields > 0 {
                (4 + z64_fields * 8) as u64
            } else {
                0
            };
            cd_size += 46 + name_len + z64_extra_len;

            entries.push(ZipEntryPlan {
                fs_path,
                archive_name,
                is_dir,
                size,
                dos_time,
                dos_date,
                local_offset,
                is_zip64_size,
                need_cd_z64_uncomp,
                need_cd_z64_comp,
                need_cd_z64_off,
            });
        }

        let cd_offset = offset;
        let need_zip64_eocd = any_z64_size
            || (entries.len() as u64) >= 0xFFFF
            || cd_size >= U32_MAX
            || cd_offset >= U32_MAX;
        let total_size = cd_offset + cd_size + if need_zip64_eocd { 76 } else { 0 } + 22;

        Self {
            entries,
            cd_offset,
            cd_size,
            need_zip64_eocd,
            total_size,
        }
    }
}

type RawEntry = (PathBuf, String, bool, u64, u16, u16);

fn collect_dir_recursive(
    dir: &Path,
    prefix: &str,
    include_hidden: bool,
    out: &mut Vec<RawEntry>,
) -> Result<(), std::io::Error> {
    const MAX_DEPTH: usize = 64;
    const MAX_ENTRIES: usize = 100_000;
    let mut stack: Vec<(PathBuf, String, usize)> = vec![(dir.to_path_buf(), prefix.to_string(), 0)];
    while let Some((cur_dir, cur_prefix, depth)) = stack.pop() {
        if depth > MAX_DEPTH {
            continue;
        }
        let mut children: Vec<_> = std::fs::read_dir(&cur_dir)?.flatten().collect();
        children.sort_by_key(|e| e.file_name());
        let mut subdirs: Vec<(PathBuf, String, usize)> = Vec::new();
        for ent in children {
            if out.len() >= MAX_ENTRIES {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::FileTooLarge,
                    "ZIP entry count limit exceeded",
                ));
            }
            let path = ent.path();
            let Ok(meta) = std::fs::symlink_metadata(&path) else {
                continue;
            };
            if meta.file_type().is_symlink() {
                continue;
            }
            let name = ent.file_name().to_string_lossy().into_owned();
            if korafs_core::sandbox::is_forbidden_segment(&name) {
                continue;
            }
            if !include_hidden && name.starts_with('.') {
                continue;
            }
            let (dos_time, dos_date) = dos_datetime(meta.modified().ok());
            let rel = format!("{cur_prefix}/{name}");
            if meta.is_dir() {
                out.push((path.clone(), format!("{rel}/"), true, 0, dos_time, dos_date));
                if depth < MAX_DEPTH {
                    subdirs.push((path, rel, depth + 1));
                }
            } else if meta.is_file() {
                out.push((path, rel, false, meta.len(), dos_time, dos_date));
            }
        }
        for sub in subdirs.into_iter().rev() {
            stack.push(sub);
        }
    }
    Ok(())
}

pub async fn write_store_zip<W: tokio::io::AsyncWrite + Unpin>(
    plan: ZipPlan,
    mut w: W,
) -> std::io::Result<()> {
    let mut crcs = Vec::with_capacity(plan.entries.len());
    let mut buf = vec![0u8; 64 * 1024];

    for e in &plan.entries {
        let name_bytes = e.archive_name.as_bytes();
        let mut lfh = Vec::with_capacity(64 + name_bytes.len());
        lfh.extend_from_slice(&0x0403_4B50u32.to_le_bytes());
        let ver_needed: u16 = if e.is_zip64_size { 45 } else { 20 };
        let flags: u16 = if e.is_dir {
            FLAG_UTF8
        } else {
            FLAG_UTF8 | FLAG_DATA_DESCRIPTOR
        };
        lfh.extend_from_slice(&ver_needed.to_le_bytes());
        lfh.extend_from_slice(&flags.to_le_bytes());
        lfh.extend_from_slice(&0u16.to_le_bytes()); // method 0 = Store (zero compression)
        lfh.extend_from_slice(&e.dos_time.to_le_bytes());
        lfh.extend_from_slice(&e.dos_date.to_le_bytes());
        lfh.extend_from_slice(&0u32.to_le_bytes()); // crc32 (deferred to DD for files)
        let hdr_size = if e.is_zip64_size { 0xFFFF_FFFFu32 } else { 0u32 };
        lfh.extend_from_slice(&hdr_size.to_le_bytes());
        lfh.extend_from_slice(&hdr_size.to_le_bytes());
        lfh.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        let extra_len: u16 = if e.is_zip64_size { 20 } else { 0 };
        lfh.extend_from_slice(&extra_len.to_le_bytes());
        lfh.extend_from_slice(name_bytes);
        if e.is_zip64_size {
            // APPNOTE 4.5.3: 已知文件尺寸时在 LFH ZIP64 扩展块写入精确 64 位尺寸，兼容严格解压器
            lfh.extend_from_slice(&0x0001u16.to_le_bytes());
            lfh.extend_from_slice(&16u16.to_le_bytes());
            lfh.extend_from_slice(&e.size.to_le_bytes());
            lfh.extend_from_slice(&e.size.to_le_bytes());
        }
        w.write_all(&lfh).await?;

        if e.is_dir {
            crcs.push(0);
            continue;
        }

        let mut crc = 0xFFFF_FFFFu32;
        let mut remaining = e.size;
        if let Ok(mut f) = tokio::fs::File::open(&e.fs_path).await {
            while remaining > 0 {
                let want = (remaining as usize).min(buf.len());
                let n = f.read(&mut buf[..want]).await?;
                if n == 0 {
                    break;
                }
                crc = crc32_update(crc, &buf[..n]);
                w.write_all(&buf[..n]).await?;
                remaining -= n as u64;
            }
        }
        while remaining > 0 {
            let want = (remaining as usize).min(buf.len());
            buf[..want].fill(0);
            crc = crc32_update(crc, &buf[..want]);
            w.write_all(&buf[..want]).await?;
            remaining -= want as u64;
        }
        let final_crc = !crc;
        crcs.push(final_crc);

        let mut dd = Vec::with_capacity(24);
        dd.extend_from_slice(&0x0807_4B50u32.to_le_bytes());
        dd.extend_from_slice(&final_crc.to_le_bytes());
        if e.is_zip64_size {
            dd.extend_from_slice(&e.size.to_le_bytes());
            dd.extend_from_slice(&e.size.to_le_bytes());
        } else {
            dd.extend_from_slice(&(e.size as u32).to_le_bytes());
            dd.extend_from_slice(&(e.size as u32).to_le_bytes());
        }
        w.write_all(&dd).await?;
    }

    for (e, &crc) in plan.entries.iter().zip(crcs.iter()) {
        let name_bytes = e.archive_name.as_bytes();
        let z64_fields = usize::from(e.need_cd_z64_uncomp)
            + usize::from(e.need_cd_z64_comp)
            + usize::from(e.need_cd_z64_off);
        let z64_data_len = (z64_fields * 8) as u16;
        let extra_len = if z64_fields > 0 { 4 + z64_data_len } else { 0 };

        let mut cd = Vec::with_capacity(64 + name_bytes.len() + extra_len as usize);
        cd.extend_from_slice(&0x0201_4B50u32.to_le_bytes());
        let made_by: u16 = if plan.need_zip64_eocd {
            (3 << 8) | 45
        } else {
            (3 << 8) | 20
        };
        let ver_needed: u16 = if z64_fields > 0 { 45 } else { 20 };
        let flags: u16 = if e.is_dir {
            FLAG_UTF8
        } else {
            FLAG_UTF8 | FLAG_DATA_DESCRIPTOR
        };
        cd.extend_from_slice(&made_by.to_le_bytes());
        cd.extend_from_slice(&ver_needed.to_le_bytes());
        cd.extend_from_slice(&flags.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes()); // method 0 = Store
        cd.extend_from_slice(&e.dos_time.to_le_bytes());
        cd.extend_from_slice(&e.dos_date.to_le_bytes());
        cd.extend_from_slice(&crc.to_le_bytes());
        let comp32 = if e.need_cd_z64_comp { U32_MAX as u32 } else { e.size as u32 };
        let uncomp32 = if e.need_cd_z64_uncomp { U32_MAX as u32 } else { e.size as u32 };
        let off32 = if e.need_cd_z64_off { U32_MAX as u32 } else { e.local_offset as u32 };
        cd.extend_from_slice(&comp32.to_le_bytes());
        cd.extend_from_slice(&uncomp32.to_le_bytes());
        cd.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        cd.extend_from_slice(&extra_len.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes()); // comment len
        cd.extend_from_slice(&0u16.to_le_bytes()); // disk start
        cd.extend_from_slice(&0u16.to_le_bytes()); // internal attrs
        let ext_attr: u32 = if e.is_dir { (0o040755 << 16) | 0x10 } else { 0o100644 << 16 };
        cd.extend_from_slice(&ext_attr.to_le_bytes());
        cd.extend_from_slice(&off32.to_le_bytes());
        cd.extend_from_slice(name_bytes);
        if z64_fields > 0 {
            cd.extend_from_slice(&0x0001u16.to_le_bytes());
            cd.extend_from_slice(&z64_data_len.to_le_bytes());
            if e.need_cd_z64_uncomp {
                cd.extend_from_slice(&e.size.to_le_bytes());
            }
            if e.need_cd_z64_comp {
                cd.extend_from_slice(&e.size.to_le_bytes());
            }
            if e.need_cd_z64_off {
                cd.extend_from_slice(&e.local_offset.to_le_bytes());
            }
        }
        w.write_all(&cd).await?;
    }

    let count = plan.entries.len() as u64;
    if plan.need_zip64_eocd {
        let z64_eocd_off = plan.cd_offset + plan.cd_size;
        let mut z64 = Vec::with_capacity(76);
        z64.extend_from_slice(&0x0606_4B50u32.to_le_bytes());
        z64.extend_from_slice(&44u64.to_le_bytes());
        z64.extend_from_slice(&((3u16 << 8) | 45).to_le_bytes());
        z64.extend_from_slice(&45u16.to_le_bytes());
        z64.extend_from_slice(&0u32.to_le_bytes());
        z64.extend_from_slice(&0u32.to_le_bytes());
        z64.extend_from_slice(&count.to_le_bytes());
        z64.extend_from_slice(&count.to_le_bytes());
        z64.extend_from_slice(&plan.cd_size.to_le_bytes());
        z64.extend_from_slice(&plan.cd_offset.to_le_bytes());

        z64.extend_from_slice(&0x0706_4B50u32.to_le_bytes());
        z64.extend_from_slice(&0u32.to_le_bytes());
        z64.extend_from_slice(&z64_eocd_off.to_le_bytes());
        z64.extend_from_slice(&1u32.to_le_bytes());
        w.write_all(&z64).await?;
    }

    let mut eocd = Vec::with_capacity(22);
    eocd.extend_from_slice(&0x0605_4B50u32.to_le_bytes());
    eocd.extend_from_slice(&0u16.to_le_bytes());
    eocd.extend_from_slice(&0u16.to_le_bytes());
    let cnt16 = count.min(0xFFFF) as u16;
    eocd.extend_from_slice(&cnt16.to_le_bytes());
    eocd.extend_from_slice(&cnt16.to_le_bytes());
    let cd_sz32 = plan.cd_size.min(U32_MAX) as u32;
    let cd_off32 = plan.cd_offset.min(U32_MAX) as u32;
    eocd.extend_from_slice(&cd_sz32.to_le_bytes());
    eocd.extend_from_slice(&cd_off32.to_le_bytes());
    eocd.extend_from_slice(&0u16.to_le_bytes());
    w.write_all(&eocd).await?;
    w.flush().await
}

async fn emit_slice<W: tokio::io::AsyncWrite + Unpin>(
    w: &mut W,
    pos: &mut u64,
    start: u64,
    end: u64,
    data: &[u8],
) -> std::io::Result<()> {
    let seg_start = *pos;
    let seg_end = seg_start + data.len() as u64;
    *pos = seg_end;
    if seg_end <= start || seg_start > end {
        return Ok(());
    }
    let from = start.saturating_sub(seg_start) as usize;
    let to = ((end + 1).min(seg_end) - seg_start) as usize;
    if from < to {
        w.write_all(&data[from..to]).await?;
    }
    Ok(())
}

/// 支持 HTTP Range (206 Partial Content) 的零拷贝流式 STORE-ZIP 输出：
/// 多线程下载器请求的中间分片直接 O(1) seek 定位磁盘原文件，零额外 CPU 与零临时盘占用。
pub async fn write_store_zip_range<W: tokio::io::AsyncWrite + Unpin>(
    plan: ZipPlan,
    start: u64,
    end: u64,
    mut w: W,
) -> std::io::Result<()> {
    if start == 0 && end + 1 >= plan.total_size {
        return write_store_zip(plan, w).await;
    }

    let need_cd = end >= plan.cd_offset;
    let mut crcs = vec![0u32; plan.entries.len()];
    let mut buf = vec![0u8; 64 * 1024];
    let mut pos = 0u64;

    for (idx, e) in plan.entries.iter().enumerate() {
        if pos > end && !need_cd {
            break;
        }
        let name_bytes = e.archive_name.as_bytes();
        let mut lfh = Vec::with_capacity(64 + name_bytes.len());
        lfh.extend_from_slice(&0x0403_4B50u32.to_le_bytes());
        let ver_needed: u16 = if e.is_zip64_size { 45 } else { 20 };
        let flags: u16 = if e.is_dir {
            FLAG_UTF8
        } else {
            FLAG_UTF8 | FLAG_DATA_DESCRIPTOR
        };
        lfh.extend_from_slice(&ver_needed.to_le_bytes());
        lfh.extend_from_slice(&flags.to_le_bytes());
        lfh.extend_from_slice(&0u16.to_le_bytes());
        lfh.extend_from_slice(&e.dos_time.to_le_bytes());
        lfh.extend_from_slice(&e.dos_date.to_le_bytes());
        lfh.extend_from_slice(&0u32.to_le_bytes());
        let hdr_size = if e.is_zip64_size { 0xFFFF_FFFFu32 } else { 0u32 };
        lfh.extend_from_slice(&hdr_size.to_le_bytes());
        lfh.extend_from_slice(&hdr_size.to_le_bytes());
        lfh.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        let extra_len: u16 = if e.is_zip64_size { 20 } else { 0 };
        lfh.extend_from_slice(&extra_len.to_le_bytes());
        lfh.extend_from_slice(name_bytes);
        if e.is_zip64_size {
            lfh.extend_from_slice(&0x0001u16.to_le_bytes());
            lfh.extend_from_slice(&16u16.to_le_bytes());
            lfh.extend_from_slice(&e.size.to_le_bytes());
            lfh.extend_from_slice(&e.size.to_le_bytes());
        }
        emit_slice(&mut w, &mut pos, start, end, &lfh).await?;

        if e.is_dir {
            continue;
        }

        let data_start = pos;
        let data_end = data_start + e.size;
        let dd_len = if e.is_zip64_size { 24u64 } else { 16u64 };
        let dd_start = data_end;
        let dd_end = dd_start + dd_len;

        let overlaps_data = data_end > start && data_start <= end;
        let overlaps_dd = dd_end > start && dd_start <= end;
        let need_crc = need_cd || overlaps_dd;

        if !need_crc {
            // 快速路径：Range 未触及 Data Descriptor 或 Central Directory，直接 seek 磁盘原文件读取精确区间
            if overlaps_data {
                let req_from = start.max(data_start) - data_start;
                let req_to = (end + 1).min(data_end) - data_start;
                let mut remain = req_to - req_from;
                if let Ok(mut f) = tokio::fs::File::open(&e.fs_path).await {
                    if req_from > 0 {
                        let _ = f.seek(std::io::SeekFrom::Start(req_from)).await;
                    }
                    while remain > 0 {
                        let want = (remain as usize).min(buf.len());
                        let n = f.read(&mut buf[..want]).await?;
                        if n == 0 {
                            break;
                        }
                        w.write_all(&buf[..n]).await?;
                        remain -= n as u64;
                    }
                }
                while remain > 0 {
                    let want = (remain as usize).min(buf.len());
                    buf[..want].fill(0);
                    w.write_all(&buf[..want]).await?;
                    remain -= want as u64;
                }
            }
            pos = dd_end;
            continue;
        }

        // 需要精确 CRC32（仅在 Range 触及尾部 Data Descriptor 或 Central Directory 时触发）
        let mut crc = 0xFFFF_FFFFu32;
        let mut remaining = e.size;
        if let Ok(mut f) = tokio::fs::File::open(&e.fs_path).await {
            while remaining > 0 {
                let want = (remaining as usize).min(buf.len());
                let n = f.read(&mut buf[..want]).await?;
                if n == 0 {
                    break;
                }
                crc = crc32_update(crc, &buf[..n]);
                emit_slice(&mut w, &mut pos, start, end, &buf[..n]).await?;
                remaining -= n as u64;
            }
        }
        while remaining > 0 {
            let want = (remaining as usize).min(buf.len());
            buf[..want].fill(0);
            crc = crc32_update(crc, &buf[..want]);
            emit_slice(&mut w, &mut pos, start, end, &buf[..want]).await?;
            remaining -= want as u64;
        }
        let final_crc = !crc;
        crcs[idx] = final_crc;

        let mut dd = Vec::with_capacity(24);
        dd.extend_from_slice(&0x0807_4B50u32.to_le_bytes());
        dd.extend_from_slice(&final_crc.to_le_bytes());
        if e.is_zip64_size {
            dd.extend_from_slice(&e.size.to_le_bytes());
            dd.extend_from_slice(&e.size.to_le_bytes());
        } else {
            dd.extend_from_slice(&(e.size as u32).to_le_bytes());
            dd.extend_from_slice(&(e.size as u32).to_le_bytes());
        }
        emit_slice(&mut w, &mut pos, start, end, &dd).await?;
    }

    if need_cd {
        for (e, &crc) in plan.entries.iter().zip(crcs.iter()) {
            let name_bytes = e.archive_name.as_bytes();
            let z64_fields = usize::from(e.need_cd_z64_uncomp)
                + usize::from(e.need_cd_z64_comp)
                + usize::from(e.need_cd_z64_off);
            let z64_data_len = (z64_fields * 8) as u16;
            let extra_len = if z64_fields > 0 { 4 + z64_data_len } else { 0 };

            let mut cd = Vec::with_capacity(64 + name_bytes.len() + extra_len as usize);
            cd.extend_from_slice(&0x0201_4B50u32.to_le_bytes());
            let made_by: u16 = if plan.need_zip64_eocd { (3 << 8) | 45 } else { (3 << 8) | 20 };
            let ver_needed: u16 = if z64_fields > 0 { 45 } else { 20 };
            let flags: u16 = if e.is_dir { FLAG_UTF8 } else { FLAG_UTF8 | FLAG_DATA_DESCRIPTOR };
            cd.extend_from_slice(&made_by.to_le_bytes());
            cd.extend_from_slice(&ver_needed.to_le_bytes());
            cd.extend_from_slice(&flags.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&e.dos_time.to_le_bytes());
            cd.extend_from_slice(&e.dos_date.to_le_bytes());
            cd.extend_from_slice(&crc.to_le_bytes());
            let comp32 = if e.need_cd_z64_comp { U32_MAX as u32 } else { e.size as u32 };
            let uncomp32 = if e.need_cd_z64_uncomp { U32_MAX as u32 } else { e.size as u32 };
            let off32 = if e.need_cd_z64_off { U32_MAX as u32 } else { e.local_offset as u32 };
            cd.extend_from_slice(&comp32.to_le_bytes());
            cd.extend_from_slice(&uncomp32.to_le_bytes());
            cd.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
            cd.extend_from_slice(&extra_len.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            let ext_attr: u32 = if e.is_dir { (0o040755 << 16) | 0x10 } else { 0o100644 << 16 };
            cd.extend_from_slice(&ext_attr.to_le_bytes());
            cd.extend_from_slice(&off32.to_le_bytes());
            cd.extend_from_slice(name_bytes);
            if z64_fields > 0 {
                cd.extend_from_slice(&0x0001u16.to_le_bytes());
                cd.extend_from_slice(&z64_data_len.to_le_bytes());
                if e.need_cd_z64_uncomp { cd.extend_from_slice(&e.size.to_le_bytes()); }
                if e.need_cd_z64_comp { cd.extend_from_slice(&e.size.to_le_bytes()); }
                if e.need_cd_z64_off { cd.extend_from_slice(&e.local_offset.to_le_bytes()); }
            }
            emit_slice(&mut w, &mut pos, start, end, &cd).await?;
        }

        let count = plan.entries.len() as u64;
        if plan.need_zip64_eocd {
            let z64_eocd_off = plan.cd_offset + plan.cd_size;
            let mut z64 = Vec::with_capacity(76);
            z64.extend_from_slice(&0x0606_4B50u32.to_le_bytes());
            z64.extend_from_slice(&44u64.to_le_bytes());
            z64.extend_from_slice(&((3u16 << 8) | 45).to_le_bytes());
            z64.extend_from_slice(&45u16.to_le_bytes());
            z64.extend_from_slice(&0u32.to_le_bytes());
            z64.extend_from_slice(&0u32.to_le_bytes());
            z64.extend_from_slice(&count.to_le_bytes());
            z64.extend_from_slice(&count.to_le_bytes());
            z64.extend_from_slice(&plan.cd_size.to_le_bytes());
            z64.extend_from_slice(&plan.cd_offset.to_le_bytes());
            z64.extend_from_slice(&0x0706_4B50u32.to_le_bytes());
            z64.extend_from_slice(&0u32.to_le_bytes());
            z64.extend_from_slice(&z64_eocd_off.to_le_bytes());
            z64.extend_from_slice(&1u32.to_le_bytes());
            emit_slice(&mut w, &mut pos, start, end, &z64).await?;
        }

        let mut eocd = Vec::with_capacity(22);
        eocd.extend_from_slice(&0x0605_4B50u32.to_le_bytes());
        eocd.extend_from_slice(&0u16.to_le_bytes());
        eocd.extend_from_slice(&0u16.to_le_bytes());
        let cnt16 = count.min(0xFFFF) as u16;
        eocd.extend_from_slice(&cnt16.to_le_bytes());
        eocd.extend_from_slice(&cnt16.to_le_bytes());
        let cd_sz32 = plan.cd_size.min(U32_MAX) as u32;
        let cd_off32 = plan.cd_offset.min(U32_MAX) as u32;
        eocd.extend_from_slice(&cd_sz32.to_le_bytes());
        eocd.extend_from_slice(&cd_off32.to_le_bytes());
        eocd.extend_from_slice(&0u16.to_le_bytes());
        emit_slice(&mut w, &mut pos, start, end, &eocd).await?;
    }

    w.flush().await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc32_standard_vector() {
        let crc = !crc32_update(0xFFFF_FFFF, b"123456789");
        assert_eq!(crc, 0xCBF4_3926);
    }

    #[tokio::test]
    async fn stream_zip_exact_size_and_headers() {
        let tmp = std::env::temp_dir().join(format!("korafs_zip_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(tmp.join("子目录/空目录")).unwrap();
        std::fs::write(tmp.join("hello.txt"), b"hello korafs zip stream").unwrap();
        std::fs::write(tmp.join("子目录/测试文档.txt"), vec![0x41u8; 70_000]).unwrap();

        let plan = ZipPlan::from_dir(&tmp, "我的合集", false).unwrap();
        let expected_size = plan.total_size;
        let mut out = Vec::new();
        write_store_zip(plan, &mut out).await.unwrap();

        assert_eq!(out.len() as u64, expected_size);
        assert_eq!(&out[0..4], &0x0403_4B50u32.to_le_bytes());
        assert_eq!(&out[out.len() - 22..out.len() - 18], &0x0605_4B50u32.to_le_bytes());
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn zip_plan_respects_include_hidden_and_skips_internal_dirs() {
        let tmp = std::env::temp_dir().join(format!("korafs_zip_hid_{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(tmp.join(".korafs_uploads")).unwrap();
        std::fs::write(tmp.join("visible.txt"), b"ok").unwrap();
        std::fs::write(tmp.join(".secret.txt"), b"hidden").unwrap();
        std::fs::write(tmp.join(".korafs_uploads/chunk.part"), b"tmp").unwrap();

        let plan_no_hid = ZipPlan::from_dir(&tmp, "box", false).unwrap();
        let names_no_hid: Vec<&str> = plan_no_hid.entries.iter().map(|e| e.archive_name.as_str()).collect();
        assert!(names_no_hid.contains(&"box/visible.txt"));
        assert!(!names_no_hid.iter().any(|n| n.contains(".secret.txt")));
        assert!(!names_no_hid.iter().any(|n| n.contains(".korafs_uploads")));

        let plan_hid = ZipPlan::from_dir(&tmp, "box", true).unwrap();
        let names_hid: Vec<&str> = plan_hid.entries.iter().map(|e| e.archive_name.as_str()).collect();
        assert!(names_hid.contains(&"box/visible.txt"));
        assert!(names_hid.contains(&"box/.secret.txt"));
        assert!(!names_hid.iter().any(|n| n.contains(".korafs_uploads")));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn stream_zip_multi_entries_dedups_and_matches_exact_size() {
        let tmp = std::env::temp_dir().join(format!("korafs_zip_multi_{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(tmp.join("sub")).unwrap();
        std::fs::create_dir_all(tmp.join("folder_a")).unwrap();
        let f1 = tmp.join("note.txt");
        let f2 = tmp.join("sub/note.txt");
        let d1 = tmp.join("folder_a");
        std::fs::write(&f1, b"first note").unwrap();
        std::fs::write(&f2, b"second note with same name").unwrap();
        std::fs::write(d1.join("inside.txt"), b"inside folder").unwrap();

        let plan = ZipPlan::from_entries(
            &[
                (f1, "note.txt".to_string()),
                (f2, "note.txt".to_string()),
                (d1, "folder_a".to_string()),
            ],
            false,
        )
        .unwrap();
        let names: Vec<String> = plan.entries.iter().map(|e| e.archive_name.clone()).collect();
        assert!(names.contains(&"note.txt".to_string()));
        assert!(names.contains(&"note (2).txt".to_string()));
        assert!(names.contains(&"folder_a/inside.txt".to_string()));

        let expected_size = plan.total_size;
        let mut out = Vec::new();
        write_store_zip(plan, &mut out).await.unwrap();
        assert_eq!(out.len() as u64, expected_size);
        assert_eq!(&out[0..4], &0x0403_4B50u32.to_le_bytes());
        assert_eq!(&out[out.len() - 22..out.len() - 18], &0x0605_4B50u32.to_le_bytes());
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
