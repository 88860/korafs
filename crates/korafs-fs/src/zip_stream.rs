use chrono::{DateTime, Datelike, Local, Timelike};
use std::path::{Path, PathBuf};
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};

const U32_MAX: u64 = 0xFFFF_FFFF;
const FLAG_UTF8: u16 = 0x0800;
const FLAG_DATA_DESCRIPTOR: u16 = 0x0008;

const CRC32_SLICE8: [[u32; 256]; 8] = const {
    let mut t = [[0u32; 256]; 8];
    let mut i = 0;
    while i < 256 {
        let mut c = i as u32;
        let mut k = 0;
        while k < 8 {
            c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
            k += 1;
        }
        t[0][i] = c;
        i += 1;
    }
    let mut s = 1;
    while s < 8 {
        let mut j = 0;
        while j < 256 {
            let prev = t[s - 1][j];
            t[s][j] = (prev >> 8) ^ t[0][(prev & 0xFF) as usize];
            j += 1;
        }
        s += 1;
    }
    t
};

fn crc32_update(mut crc: u32, mut data: &[u8]) -> u32 {
    while data.len() >= 8 {
        let lo = u32::from_le_bytes([data[0], data[1], data[2], data[3]]) ^ crc;
        let hi = u32::from_le_bytes([data[4], data[5], data[6], data[7]]);
        crc = CRC32_SLICE8[7][(lo & 0xFF) as usize]
            ^ CRC32_SLICE8[6][((lo >> 8) & 0xFF) as usize]
            ^ CRC32_SLICE8[5][((lo >> 16) & 0xFF) as usize]
            ^ CRC32_SLICE8[4][((lo >> 24) & 0xFF) as usize]
            ^ CRC32_SLICE8[3][(hi & 0xFF) as usize]
            ^ CRC32_SLICE8[2][((hi >> 8) & 0xFF) as usize]
            ^ CRC32_SLICE8[1][((hi >> 16) & 0xFF) as usize]
            ^ CRC32_SLICE8[0][((hi >> 24) & 0xFF) as usize];
        data = &data[8..];
    }
    for &b in data {
        crc = CRC32_SLICE8[0][((crc ^ u32::from(b)) & 0xFF) as usize] ^ (crc >> 8);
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
pub(crate) struct ZipEntryPlan {
    pub(crate) fs_path: PathBuf,
    pub(crate) archive_name: String,
    pub(crate) is_dir: bool,
    pub(crate) size: u64,
    pub(crate) dos_time: u16,
    pub(crate) dos_date: u16,
    pub(crate) local_offset: u64,
    pub(crate) is_zip64_size: bool,
    pub(crate) need_cd_z64_uncomp: bool,
    pub(crate) need_cd_z64_comp: bool,
    pub(crate) need_cd_z64_off: bool,
}

pub(crate) struct ZipPlan {
    pub(crate) entries: Vec<ZipEntryPlan>,
    pub(crate) cd_offset: u64,
    pub(crate) cd_size: u64,
    pub(crate) need_zip64_eocd: bool,
    pub(crate) total_size: u64,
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
            let name = ent.file_name().to_string_lossy().into_owned();
            if korafs_core::sandbox::is_forbidden_segment(&name) {
                continue;
            }
            if !include_hidden && name.starts_with('.') {
                continue;
            }
            let path = ent.path();
            let Ok(meta) = std::fs::symlink_metadata(&path) else {
                continue;
            };
            if meta.file_type().is_symlink() {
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

fn build_lfh(e: &ZipEntryPlan) -> Vec<u8> {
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
    lfh.extend_from_slice(&0u16.to_le_bytes()); // method 0 = Store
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
    lfh
}

fn build_dd(e: &ZipEntryPlan, crc: u32) -> Vec<u8> {
    let mut dd = Vec::with_capacity(24);
    dd.extend_from_slice(&0x0807_4B50u32.to_le_bytes());
    dd.extend_from_slice(&crc.to_le_bytes());
    if e.is_zip64_size {
        dd.extend_from_slice(&e.size.to_le_bytes());
        dd.extend_from_slice(&e.size.to_le_bytes());
    } else {
        dd.extend_from_slice(&(e.size as u32).to_le_bytes());
        dd.extend_from_slice(&(e.size as u32).to_le_bytes());
    }
    dd
}

fn build_cd(e: &ZipEntryPlan, crc: u32, plan_zip64: bool) -> Vec<u8> {
    let name_bytes = e.archive_name.as_bytes();
    let z64_fields = usize::from(e.need_cd_z64_uncomp)
        + usize::from(e.need_cd_z64_comp)
        + usize::from(e.need_cd_z64_off);
    let z64_data_len = (z64_fields * 8) as u16;
    let extra_len = if z64_fields > 0 { 4 + z64_data_len } else { 0 };
    let mut cd = Vec::with_capacity(64 + name_bytes.len() + extra_len as usize);
    cd.extend_from_slice(&0x0201_4B50u32.to_le_bytes());
    let made_by: u16 = if plan_zip64 { (3 << 8) | 45 } else { (3 << 8) | 20 };
    let ver_needed: u16 = if z64_fields > 0 { 45 } else { 20 };
    let flags: u16 = if e.is_dir {
        FLAG_UTF8
    } else {
        FLAG_UTF8 | FLAG_DATA_DESCRIPTOR
    };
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
    cd
}

fn build_eocd_tail(plan: &ZipPlan) -> Vec<u8> {
    let count = plan.entries.len() as u64;
    let mut out = Vec::with_capacity(if plan.need_zip64_eocd { 98 } else { 22 });
    if plan.need_zip64_eocd {
        let z64_eocd_off = plan.cd_offset + plan.cd_size;
        out.extend_from_slice(&0x0606_4B50u32.to_le_bytes());
        out.extend_from_slice(&44u64.to_le_bytes());
        out.extend_from_slice(&((3u16 << 8) | 45).to_le_bytes());
        out.extend_from_slice(&45u16.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&count.to_le_bytes());
        out.extend_from_slice(&count.to_le_bytes());
        out.extend_from_slice(&plan.cd_size.to_le_bytes());
        out.extend_from_slice(&plan.cd_offset.to_le_bytes());
        out.extend_from_slice(&0x0706_4B50u32.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&z64_eocd_off.to_le_bytes());
        out.extend_from_slice(&1u32.to_le_bytes());
    }
    out.extend_from_slice(&0x0605_4B50u32.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    let cnt16 = count.min(0xFFFF) as u16;
    out.extend_from_slice(&cnt16.to_le_bytes());
    out.extend_from_slice(&cnt16.to_le_bytes());
    let cd_sz32 = plan.cd_size.min(U32_MAX) as u32;
    let cd_off32 = plan.cd_offset.min(U32_MAX) as u32;
    out.extend_from_slice(&cd_sz32.to_le_bytes());
    out.extend_from_slice(&cd_off32.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out
}

async fn write_store_zip<W: tokio::io::AsyncWrite + Unpin>(
    plan: ZipPlan,
    w: W,
) -> std::io::Result<()> {
    let mut w = tokio::io::BufWriter::with_capacity(256 * 1024, w);
    let mut crcs = Vec::with_capacity(plan.entries.len());
    let mut buf = vec![0u8; 256 * 1024];

    for e in &plan.entries {
        w.write_all(&build_lfh(e)).await?;
        if e.is_dir {
            crcs.push(0);
            continue;
        }
        let mut f = tokio::fs::File::open(&e.fs_path).await?;
        let mut crc = 0xFFFF_FFFFu32;
        let mut remaining = e.size;
        while remaining > 0 {
            let want = (remaining as usize).min(buf.len());
            let n = f.read(&mut buf[..want]).await?;
            if n == 0 {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::UnexpectedEof,
                    "source file truncated during zip stream",
                ));
            }
            crc = crc32_update(crc, &buf[..n]);
            w.write_all(&buf[..n]).await?;
            remaining -= n as u64;
        }
        let final_crc = !crc;
        crcs.push(final_crc);
        w.write_all(&build_dd(e, final_crc)).await?;
    }

    for (e, &crc) in plan.entries.iter().zip(crcs.iter()) {
        w.write_all(&build_cd(e, crc, plan.need_zip64_eocd)).await?;
    }
    w.write_all(&build_eocd_tail(&plan)).await?;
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
    let to = (end.saturating_add(1).min(seg_end) - seg_start) as usize;
    if from < to {
        w.write_all(&data[from..to]).await?;
    }
    Ok(())
}

/// 支持 HTTP Range (206 Partial Content) 的零拷贝流式 STORE-ZIP 输出
pub(crate) async fn write_store_zip_range<W: tokio::io::AsyncWrite + Unpin>(
    plan: ZipPlan,
    start: u64,
    end: u64,
    w: W,
) -> std::io::Result<()> {
    if start == 0 && end.saturating_add(1) >= plan.total_size {
        return write_store_zip(plan, w).await;
    }

    let mut w = tokio::io::BufWriter::with_capacity(256 * 1024, w);
    let need_cd = end >= plan.cd_offset;
    let mut crcs = vec![0u32; plan.entries.len()];
    let mut buf = vec![0u8; 256 * 1024];
    let start_idx = if need_cd {
        0
    } else {
        plan.entries
            .partition_point(|e| e.local_offset <= start)
            .saturating_sub(1)
    };
    let mut pos = plan.entries.get(start_idx).map(|e| e.local_offset).unwrap_or(0);

    for (idx, e) in plan.entries.iter().enumerate().skip(start_idx) {
        if pos > end && !need_cd {
            break;
        }
        emit_slice(&mut w, &mut pos, start, end, &build_lfh(e)).await?;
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
            if overlaps_data {
                let req_from = start.max(data_start) - data_start;
                let req_to = end.saturating_add(1).min(data_end) - data_start;
                let mut remain = req_to - req_from;
                let mut f = tokio::fs::File::open(&e.fs_path).await?;
                if req_from > 0 {
                    f.seek(std::io::SeekFrom::Start(req_from)).await?;
                }
                while remain > 0 {
                    let want = (remain as usize).min(buf.len());
                    let n = f.read(&mut buf[..want]).await?;
                    if n == 0 {
                        return Err(std::io::Error::new(
                            std::io::ErrorKind::UnexpectedEof,
                            "source file truncated during zip range stream",
                        ));
                    }
                    w.write_all(&buf[..n]).await?;
                    remain -= n as u64;
                }
            }
            pos = dd_end;
            continue;
        }

        let mut f = tokio::fs::File::open(&e.fs_path).await?;
        let mut crc = 0xFFFF_FFFFu32;
        let mut remaining = e.size;
        while remaining > 0 {
            let want = (remaining as usize).min(buf.len());
            let n = f.read(&mut buf[..want]).await?;
            if n == 0 {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::UnexpectedEof,
                    "source file truncated during zip crc scan",
                ));
            }
            crc = crc32_update(crc, &buf[..n]);
            emit_slice(&mut w, &mut pos, start, end, &buf[..n]).await?;
            remaining -= n as u64;
        }
        let final_crc = !crc;
        crcs[idx] = final_crc;
        emit_slice(&mut w, &mut pos, start, end, &build_dd(e, final_crc)).await?;
    }

    if need_cd {
        for (e, &crc) in plan.entries.iter().zip(crcs.iter()) {
            emit_slice(&mut w, &mut pos, start, end, &build_cd(e, crc, plan.need_zip64_eocd)).await?;
        }
        emit_slice(&mut w, &mut pos, start, end, &build_eocd_tail(&plan)).await?;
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
