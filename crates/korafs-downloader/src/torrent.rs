use crate::model::InspectFile;
use korafs_core::error::AppError;

pub(crate) struct ParsedTorrent {
    pub(crate) info_hash: String,
    pub(crate) magnet: String,
    pub(crate) title: String,
    pub(crate) total_size: u64,
    pub(crate) files: Vec<InspectFile>,
}

enum BVal<'a> {
    Int(i64),
    Bytes(&'a [u8]),
    List(Vec<BVal<'a>>),
    Dict(Vec<(&'a [u8], BVal<'a>, usize, usize)>),
}

const MAX_BENCODE_DEPTH: usize = 64;

fn url_encode_component(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for b in raw.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            use std::fmt::Write;
            let _ = write!(&mut out, "%{b:02X}");
        }
    }
    out
}

fn parse_bencode<'a>(data: &'a [u8], pos: &mut usize) -> Option<BVal<'a>> {
    parse_bencode_depth(data, pos, 0)
}

fn parse_bencode_depth<'a>(data: &'a [u8], pos: &mut usize, depth: usize) -> Option<BVal<'a>> {
    if depth > MAX_BENCODE_DEPTH || *pos >= data.len() {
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
                list.push(parse_bencode_depth(data, pos, depth + 1)?);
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
                let key = match parse_bencode_depth(data, pos, depth + 1)? {
                    BVal::Bytes(b) => b,
                    _ => return None,
                };
                let v_start = *pos;
                let val = parse_bencode_depth(data, pos, depth + 1)?;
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
    let (_, info_val, info_start, info_end) = root_entries
        .into_iter()
        .find(|(k, _, _, _)| *k == b"info")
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
                        files.push(InspectFile {
                            index: i,
                            name: fname,
                            size: flen,
                            category: "other".into(),
                            is_ad: false,
                            recommended: true,
                        });
                    }
                }
            }
            _ => {}
        }
    }

    let total_size = if !files.is_empty() {
        files.iter().fold(0u64, |acc, f| acc.saturating_add(f.size))
    } else {
        files.push(InspectFile {
            index: 0,
            name: title.clone(),
            size: single_len,
            category: "other".into(),
            is_ad: false,
            recommended: true,
        });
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
    })
}

fn sha1_hex(input: &[u8]) -> String {
    let mut h0: u32 = 0x67452301;
    let mut h1: u32 = 0xEFCDAB89;
    let mut h2: u32 = 0x98BADCFE;
    let mut h3: u32 = 0x10325476;
    let mut h4: u32 = 0xC3D2E1F0;

    let bit_len = (input.len() as u64) * 8;
    let mut msg = input.to_vec();
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in msg.as_chunks::<64>().0 {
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
        let (mut a, mut b, mut c, mut d, mut e) = (h0, h1, h2, h3, h4);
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
        h0 = h0.wrapping_add(a);
        h1 = h1.wrapping_add(b);
        h2 = h2.wrapping_add(c);
        h3 = h3.wrapping_add(d);
        h4 = h4.wrapping_add(e);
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
