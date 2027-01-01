use base64::Engine as _;
use std::path::Path;
use std::sync::OnceLock;
use std::time::{Duration, UNIX_EPOCH};

/// 判断目标 URL 是否指向本机回环地址（用于绕过环境变量 HTTP_PROXY 与状态探测）。
pub(crate) fn is_loopback_url(url: &str) -> bool {
    korafs_core::net::is_loopback_http_url(url)
}

/// 统一构造下载器 HTTP 客户端：回环地址强制 `.no_proxy()`，并设置连接超时与 TCP keepalive/nodelay。
pub(crate) fn build_engine_client(
    base_url: &str,
    timeout_secs: u64,
    connect_timeout_secs: u64,
    cookie_store: bool,
) -> reqwest::Client {
    let mut builder = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(connect_timeout_secs))
        .timeout(Duration::from_secs(timeout_secs))
        .tcp_nodelay(true)
        .pool_idle_timeout(Duration::from_secs(60))
        .user_agent(korafs_core::build_info::USER_AGENT);
    if cookie_store {
        builder = builder.cookie_store(true);
    }
    if is_loopback_url(base_url) {
        builder = builder.no_proxy();
    }
    builder.build().unwrap_or_default()
}

/// 复用无 Cookie 引擎（aria2 / Transmission）的进程级共享 HTTP 客户端，消除重复连接池分配。
pub(crate) fn shared_stateless_client(base_url: &str) -> reqwest::Client {
    static LOOPBACK: OnceLock<reqwest::Client> = OnceLock::new();
    static REMOTE: OnceLock<reqwest::Client> = OnceLock::new();
    if is_loopback_url(base_url) {
        LOOPBACK.get_or_init(|| build_engine_client(base_url, 30, 3, false)).clone()
    } else {
        REMOTE.get_or_init(|| build_engine_client("https://remote.invalid", 30, 4, false)).clone()
    }
}

/// 规范化引擎标识符为静态字符串引用。
pub(crate) fn canonical_engine(raw: &str) -> Option<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "qb" | "qbittorrent" => Some("qb"),
        "aria2" => Some("aria2"),
        "transmission" | "tr" => Some("transmission"),
        "xunlei" | "xl" => Some("xunlei"),
        _ => None,
    }
}

/// 统一解析任务目标目录：请求目录非空优先，否则回退引擎默认目录，均为空时返回 `None`。
pub(crate) fn resolve_optional_dir(req_dir: Option<&str>, fallback: &str) -> Option<String> {
    let dir = req_dir
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| fallback.trim());
    if dir.is_empty() { None } else { Some(dir.to_string()) }
}

/// URL 组件百分比编码（RFC 3986 unreserved 集）。
pub(crate) fn url_encode_component(raw: &str) -> String {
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

/// 读取文件毫秒级修改时间，失败返回 0。
pub(crate) fn file_mtime_ms(path: &Path) -> u64 {
    std::fs::metadata(path)
        .ok()
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// 返回去空白后的自定义保存目录，若为空则回退至 `fallback`。
pub(crate) fn resolve_effective_dir<'a>(configured: &'a str, fallback: &'a str) -> &'a str {
    let trimmed = configured.trim();
    if trimmed.is_empty() { fallback } else { trimmed }
}

/// 判断 URI 是否为磁力链接或 `.torrent` 种子链接（忽略大小写、查询串与首尾空白，零堆分配）。
pub(crate) fn is_bt_uri(uri: &str) -> bool {
    let s = uri.trim();
    if s.get(..7).is_some_and(|p| p.eq_ignore_ascii_case("magnet:")) {
        return true;
    }
    let base = s.split(['?', '#']).next().unwrap_or(s);
    base.get(base.len().saturating_sub(8)..)
        .is_some_and(|e| e.eq_ignore_ascii_case(".torrent"))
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

    #[test]
    fn is_bt_uri_matches_magnet_and_torrent_case_insensitively() {
        assert!(is_bt_uri("magnet:?xt=urn:btih:0123456789abcdef"));
        assert!(is_bt_uri("  MAGNET:?xt=urn:btih:0123456789abcdef  "));
        assert!(is_bt_uri("https://example.com/file.TORRENT"));
        assert!(!is_bt_uri("https://example.com/file.mp4"));
        assert!(!is_bt_uri("测试中文短"));
    }
}
