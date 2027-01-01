use crate::common::url_encode_component;
use crate::model::InspectFile;
use korafs_core::error::AppError;
use std::path::{Path, PathBuf};

pub(crate) struct ParsedTorrent {
    pub(crate) info_hash: String,
    pub(crate) magnet: String,
    pub(crate) title: String,
    pub(crate) total_size: u64,
    pub(crate) files: Vec<InspectFile>,
    pub(crate) external_urls: Vec<String>,
}

enum BVal<'a> {
    Int(i64),
    Bytes(&'a [u8]),
    List(Vec<BVal<'a>>),
    Dict(Vec<(&'a [u8], BVal<'a>, usize, usize)>),
}

const MAX_BENCODE_DEPTH: usize = 64;
const MAX_BENCODE_NODES: usize = 200_000;
const MAX_TORRENT_FILES: usize = 50_000;

/// 扫描目录下不超过 `max_bytes` 的 `.torrent` 种子文件，供元数据匹配与孤儿清理复用。
pub(crate) fn scan_torrent_files(dir: &Path, max_bytes: u64) -> Vec<(PathBuf, Vec<u8>)> {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in rd.flatten() {
        let path = entry.path();
        if !path.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("torrent")) {
            continue;
        }
        let Ok(meta) = entry.metadata() else { continue };
        if !meta.is_file() || meta.len() == 0 || meta.len() > max_bytes {
            continue;
        }
        if let Ok(bytes) = std::fs::read(&path) {
            out.push((path, bytes));
        }
    }
    out
}

fn parse_bencode<'a>(data: &'a [u8], pos: &mut usize) -> Option<BVal<'a>> {
    let mut nodes = 0usize;
    parse_bencode_depth(data, pos, 0, &mut nodes)
}

fn parse_bencode_depth<'a>(
    data: &'a [u8],
    pos: &mut usize,
    depth: usize,
    nodes: &mut usize,
) -> Option<BVal<'a>> {
    if depth > MAX_BENCODE_DEPTH || *pos >= data.len() {
        return None;
    }
    *nodes += 1;
    if *nodes > MAX_BENCODE_NODES {
        return None;
    }
    match data[*pos] {
        b'i' => {
            *pos += 1;
            let end = data[*pos..].iter().position(|&b| b == b'e')? + *pos;
            let s = std::str::from_utf8(&data[*pos..end]).ok()?;
            let n = s.parse::<i64>().ok()?;
            *pos = end + 1;
            Some(BVal::Int(n))
        }
        b'l' => {
            *pos += 1;
            let mut list = Vec::new();
            while *pos < data.len() && data[*pos] != b'e' {
                list.push(parse_bencode_depth(data, pos, depth + 1, nodes)?);
            }
            if *pos >= data.len() {
                return None;
            }
            *pos += 1;
            Some(BVal::List(list))
        }
        b'd' => {
            *pos += 1;
            let mut entries = Vec::new();
            while *pos < data.len() && data[*pos] != b'e' {
                let key = match parse_bencode_depth(data, pos, depth + 1, nodes)? {
                    BVal::Bytes(b) => b,
                    _ => return None,
                };
                let v_start = *pos;
                let val = parse_bencode_depth(data, pos, depth + 1, nodes)?;
                let v_end = *pos;
                entries.push((key, val, v_start, v_end));
            }
            if *pos >= data.len() {
                return None;
            }
            *pos += 1;
            Some(BVal::Dict(entries))
        }
        b'0'..=b'9' => {
            let colon = data[*pos..].iter().position(|&b| b == b':')? + *pos;
            let len: usize = std::str::from_utf8(&data[*pos..colon]).ok()?.parse().ok()?;
            *pos = colon + 1;
            let end = (*pos).checked_add(len)?;
            if end > data.len() {
                return None;
            }
            let slice = &data[*pos..end];
            *pos = end;
            Some(BVal::Bytes(slice))
        }
        _ => None,
    }
}

pub(crate) fn extract_torrent_info(bytes: &[u8], fallback_name: &str) -> Option<(String, String)> {
    let parsed = parse_torrent_metadata(bytes, fallback_name).ok()?;
    if parsed.info_hash.len() < 32 {
        return None;
    }
    Some((parsed.info_hash, parsed.title))
}

pub(crate) fn parse_torrent_metadata(
    bytes: &[u8],
    fallback_name: &str,
) -> Result<ParsedTorrent, AppError> {
    let mut pos = 0;
    let root = parse_bencode(bytes, &mut pos)
        .ok_or_else(|| AppError::BadRequest("无效的 .torrent 种子文件".into()))?;
    let BVal::Dict(root_entries) = root else {
        return Err(AppError::BadRequest("无效的 .torrent 种子结构".into()));
    };
    let mut external_urls = Vec::new();
    let mut info_slot = None;
    for (k, v, vs, ve) in root_entries {
        match (k, v) {
            (b"info", iv) => info_slot = Some((iv, vs, ve)),
            (b"announce", BVal::Bytes(b)) | (b"url-list", BVal::Bytes(b)) => {
                let s = String::from_utf8_lossy(b).trim().to_string();
                if !s.is_empty() {
                    external_urls.push(s);
                }
            }
            (b"url-list", BVal::List(items)) => {
                for item in items {
                    if let BVal::Bytes(b) = item {
                        let s = String::from_utf8_lossy(b).trim().to_string();
                        if !s.is_empty() {
                            external_urls.push(s);
                        }
                    }
                }
            }
            (b"announce-list", BVal::List(tiers)) => {
                for tier in tiers {
                    if let BVal::List(items) = tier {
                        for item in items {
                            if let BVal::Bytes(b) = item {
                                let s = String::from_utf8_lossy(b).trim().to_string();
                                if !s.is_empty() {
                                    external_urls.push(s);
                                }
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }
    let (info_val, info_start, info_end) = info_slot
        .ok_or_else(|| AppError::BadRequest("种子文件缺少 info 字段".into()))?;

    let info_hash = sha1_hex(&bytes[info_start..info_end]);
    let BVal::Dict(info_entries) = info_val else {
        return Err(AppError::BadRequest("种子 info 字段格式无效".into()));
    };

    let mut title = fallback_name.trim_end_matches(".torrent").to_string();
    let mut has_utf8_name = false;
    let mut single_len = 0u64;
    let mut files = Vec::new();

    for (k, v, _, _) in info_entries {
        match (k, v) {
            (b"name.utf-8", BVal::Bytes(b)) => {
                let s = String::from_utf8_lossy(b).trim().to_string();
                if !s.is_empty() {
                    title = s;
                    has_utf8_name = true;
                }
            }
            (b"name", BVal::Bytes(b)) if !has_utf8_name => {
                let s = String::from_utf8_lossy(b).trim().to_string();
                if !s.is_empty() {
                    title = s;
                }
            }
            (b"length", BVal::Int(n)) if n >= 0 => {
                single_len = n as u64;
            }
            (b"files", BVal::List(flist)) => {
                if flist.len() > MAX_TORRENT_FILES {
                    return Err(AppError::BadRequest("种子文件数量超出上限（50000）".into()));
                }
                for (i, f) in flist.into_iter().enumerate() {
                    if let BVal::Dict(fdict) = f {
                        let mut flen = 0u64;
                        let mut path_parts = Vec::new();
                        let mut utf8_parts = Vec::new();
                        for (fk, fv, _, _) in fdict {
                            match (fk, fv) {
                                (b"length", BVal::Int(n)) if n >= 0 => flen = n as u64,
                                (b"path.utf-8", BVal::List(plist)) => {
                                    for p in plist {
                                        if let BVal::Bytes(pb) = p {
                                            utf8_parts.push(String::from_utf8_lossy(pb).into_owned());
                                        }
                                    }
                                }
                                (b"path", BVal::List(plist)) => {
                                    for p in plist {
                                        if let BVal::Bytes(pb) = p {
                                            path_parts.push(String::from_utf8_lossy(pb).into_owned());
                                        }
                                    }
                                }
                                _ => {}
                            }
                        }
                        let parts = if !utf8_parts.is_empty() {
                            utf8_parts
                        } else {
                            path_parts
                        };
                        let fname = if parts.is_empty() {
                            format!("file_{i}")
                        } else {
                            parts.join("/")
                        };
                        files.push(InspectFile::new(i, fname, flen));
                    }
                }
            }
            _ => {}
        }
    }

    let total_size = if !files.is_empty() {
        files.iter().fold(0u64, |acc, f| acc.saturating_add(f.size))
    } else {
        files.push(InspectFile::new(0, title.clone(), single_len));
        single_len
    };

    let magnet = format!(
        "magnet:?xt=urn:btih:{}&dn={}",
        info_hash,
        url_encode_component(&title)
    );
    Ok(ParsedTorrent {
        info_hash,
        magnet,
        title,
        total_size,
        files,
        external_urls,
    })
}

fn sha1_hex(input: &[u8]) -> String {
    let mut h0: u32 = 0x67452301;
    let mut h1: u32 = 0xEFCDAB89;
    let mut h2: u32 = 0x98BADCFE;
    let mut h3: u32 = 0x10325476;
    let mut h4: u32 = 0xC3D2E1F0;

    let compress = |chunk: &[u8; 64], h0: &mut u32, h1: &mut u32, h2: &mut u32, h3: &mut u32, h4: &mut u32| {
        let mut w = [0u32; 80];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let (mut a, mut b, mut c, mut d, mut e) = (*h0, *h1, *h2, *h3, *h4);
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A827999u32),
                20..=39 => (b ^ c ^ d, 0x6ED9EBA1u32),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1BBCDCu32),
                _ => (b ^ c ^ d, 0xCA62C1D6u32),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        *h0 = h0.wrapping_add(a);
        *h1 = h1.wrapping_add(b);
        *h2 = h2.wrapping_add(c);
        *h3 = h3.wrapping_add(d);
        *h4 = h4.wrapping_add(e);
    };

    let full_chunks = input.len() / 64;
    for idx in 0..full_chunks {
        let block: &[u8; 64] = input[idx * 64..(idx + 1) * 64].try_into().unwrap();
        compress(block, &mut h0, &mut h1, &mut h2, &mut h3, &mut h4);
    }
    let rem = &input[full_chunks * 64..];
    let mut tail = [0u8; 128];
    tail[..rem.len()].copy_from_slice(rem);
    tail[rem.len()] = 0x80;
    let total_tail = if rem.len() < 56 { 64 } else { 128 };
    let bit_len = (input.len() as u64).wrapping_mul(8);
    tail[total_tail - 8..total_tail].copy_from_slice(&bit_len.to_be_bytes());
    let first: &[u8; 64] = tail[..64].try_into().unwrap();
    compress(first, &mut h0, &mut h1, &mut h2, &mut h3, &mut h4);
    if total_tail == 128 {
        let second: &[u8; 64] = tail[64..128].try_into().unwrap();
        compress(second, &mut h0, &mut h1, &mut h2, &mut h3, &mut h4);
    }
    format!("{h0:08x}{h1:08x}{h2:08x}{h3:08x}{h4:08x}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_torrent_with_utf8_name_and_path_override() {
        let info = b"d6:lengthi1234e4:name6:legacy10:name.utf-89:utf8-namee";
        let mut raw = Vec::new();
        raw.extend_from_slice(b"d4:info");
        raw.extend_from_slice(info);
        raw.push(b'e');

        let parsed = parse_torrent_metadata(&raw, "fallback.torrent").unwrap();
        assert_eq!(parsed.title, "utf8-name");
        assert_eq!(parsed.total_size, 1234);
        assert_eq!(parsed.info_hash.len(), 40);
        assert!(parsed.magnet.contains(&parsed.info_hash));
        assert_eq!(parsed.files.len(), 1);
    }
}
