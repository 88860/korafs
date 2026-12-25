use base64::Engine as _;

/// 返回去空白后的自定义保存目录，若为空则回退至 `fallback`。
pub(crate) fn resolve_effective_dir<'a>(configured: &'a str, fallback: &'a str) -> &'a str {
    let trimmed = configured.trim();
    if trimmed.is_empty() { fallback } else { trimmed }
}

/// 按剩余字节权重将任务总下载速度分摊到单个文件。
pub(crate) fn allocate_file_dl_speed(
    task_speed: u64,
    total_remaining: u128,
    file_remaining: u128,
) -> u64 {
    if task_speed > 0 && total_remaining > 0 && file_remaining > 0 {
        ((u128::from(task_speed) * file_remaining) / total_remaining) as u64
    } else {
        0
    }
}

/// 宽松解码 Base64（忽略空白与填充符，兼容 URL-safe 字符及迅雷链接非标准尾位）。
pub(crate) fn decode_base64_lenient(input: &str) -> Option<Vec<u8>> {
    let mut normalized = String::with_capacity(input.len());
    for b in input.bytes() {
        match b {
            b' ' | b'\r' | b'\n' | b'\t' | b'=' => continue,
            b'-' => normalized.push('+'),
            b'_' => normalized.push('/'),
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'+' | b'/' => {
                normalized.push(char::from(b));
            }
            _ => return None,
        }
    }
    if let Ok(bytes) = base64::engine::general_purpose::STANDARD_NO_PAD.decode(&normalized) {
        return Some(bytes);
    }
    let mut buf = 0u32;
    let mut bits = 0u8;
    let mut out = Vec::with_capacity(normalized.len() * 3 / 4);
    for b in normalized.bytes() {
        let val = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        };
        buf = (buf << 6) | u32::from(val);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((buf >> bits) & 0xff) as u8);
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_effective_dir_prefers_non_empty_trimmed_value() {
        assert_eq!(resolve_effective_dir("  /downloads  ", "/data"), "/downloads");
        assert_eq!(resolve_effective_dir("   ", "/data"), "/data");
        assert_eq!(resolve_effective_dir("", "/data"), "/data");
    }

    #[test]
    fn allocate_file_dl_speed_scales_proportionally() {
        assert_eq!(allocate_file_dl_speed(1000, 100, 25), 250);
        assert_eq!(allocate_file_dl_speed(1000, 0, 25), 0);
        assert_eq!(allocate_file_dl_speed(0, 100, 25), 0);
        assert_eq!(allocate_file_dl_speed(1000, 100, 0), 0);
    }

    #[test]
    fn decode_base64_lenient_handles_whitespace_urlsafe_and_rejects_invalid() {
        assert_eq!(
            decode_base64_lenient("QUFodHRwOi8v\nZXhhbXBsZS5jb20vWg=="),
            Some(b"AAhttp://example.com/Z".to_vec())
        );
        assert_eq!(decode_base64_lenient("a-b_"), decode_base64_lenient("a+b/"));
        assert!(decode_base64_lenient("invalid!@#").is_none());
    }
}
