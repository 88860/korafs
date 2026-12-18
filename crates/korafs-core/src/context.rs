use crate::config::Config;
use crate::sandbox::MountTable;
use dashmap::DashMap;
use sqlx::SqlitePool;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::RwLock;
use tokio_util::sync::CancellationToken;

/// 所有业务 Crate 共享的轻量核心上下文（通过 Axum FromRef 注入，彻底消除跨 Crate 耦合）
#[derive(Clone)]
pub struct CoreState {
    pub config: Arc<Config>,
    pub config_path: PathBuf,
    pub live_config: Arc<RwLock<Config>>,
    pub db: SqlitePool,
    pub mounts: Arc<MountTable>,
    pub dl_dedup: Arc<DashMap<(String, String), i64>>,
    pub task_tokens: Arc<DashMap<String, CancellationToken>>,
    pub login_limiter: Arc<DashMap<String, (u32, i64)>>,
    pub link_limiter: Arc<DashMap<String, (u32, i64)>>,
    pub fs_events: tokio::sync::broadcast::Sender<String>,
}

/// 由 HTTP/HTTPS 监听层注入的不可伪造传输元信息
#[derive(Clone, Copy, Debug)]
pub struct RequestPeerInfo {
    pub peer_ip: std::net::IpAddr,
    pub is_direct_tls: bool,
}

impl CoreState {
    /// 广播文件系统变更通知，供前端 FileBrowser 通过 SSE 实时刷新
    pub fn emit_fs_change(&self, abs_path: &std::path::Path) {
        let canon_abs = abs_path.canonicalize().ok();
        for m in self.mounts.list_mounts() {
            let matched_rel = abs_path.strip_prefix(&m.path).ok().or_else(|| {
                let m_canon = m.path.canonicalize().ok()?;
                let target = canon_abs.as_deref().unwrap_or(abs_path);
                target.strip_prefix(&m_canon).ok()
            });
            if let Some(rel) = matched_rel {
                let dir_rel = if abs_path.is_dir() {
                    rel.to_string_lossy().replace('\\', "/")
                } else {
                    rel.parent()
                        .map(|p| p.to_string_lossy().replace('\\', "/"))
                        .unwrap_or_default()
                };
                let clean = dir_rel.trim_matches('/');
                let _ = self.fs_events.send(format!("{}:{}", m.name, clean));
                return;
            }
        }
        let _ = self.fs_events.send("*".to_string());
    }
}

/// 按信任边界提取真实客户端 IP：仅当 TCP 对端属于受信任反代时才采信代理头，否则直接返回 TCP 对端 IP（杜绝伪造头绕过限流与直连锁死）
pub fn extract_client_ip_with_peer(
    headers: &axum::http::HeaderMap,
    peer_ip: Option<std::net::IpAddr>,
    trusted_proxies: &[String],
) -> String {
    if let Some(peer) = peer_ip {
        let norm_peer = match peer {
            std::net::IpAddr::V6(v6) => v6.to_ipv4_mapped().map(std::net::IpAddr::V4).unwrap_or(peer),
            other => other,
        };
        if !crate::net::is_trusted_proxy_ip(norm_peer, trusted_proxies) {
            return norm_peer.to_string();
        }
        let forwarded = extract_forwarded_client_ip(headers);
        return forwarded.unwrap_or_else(|| norm_peer.to_string());
    }
    extract_forwarded_client_ip(headers).unwrap_or_else(|| "local".to_string())
}

fn extract_forwarded_client_ip(headers: &axum::http::HeaderMap) -> Option<String> {
    headers
        .get("cf-connecting-ip")
        .or_else(|| headers.get("true-client-ip"))
        .or_else(|| headers.get("x-real-ip"))
        .or_else(|| headers.get("x-forwarded-for"))
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.split(',').next())
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.len() <= 64)
        .map(str::to_string)
}

pub fn extract_request_host(headers: &axum::http::HeaderMap) -> String {
    headers
        .get("x-forwarded-host")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(',').next())
        .map(str::trim)
        .filter(|h| !h.is_empty())
        .or_else(|| parse_forwarded_param(headers, "host"))
        .or_else(|| {
            headers
                .get(axum::http::header::HOST)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.split(',').next())
                .map(str::trim)
                .filter(|h| !h.is_empty())
        })
        .unwrap_or("")
        .to_string()
}

pub fn detect_access_via(headers: &axum::http::HeaderMap) -> &'static str {
    if headers.contains_key("cf-ray")
        || headers.contains_key("cf-connecting-ip")
        || headers.contains_key("cf-visitor")
    {
        return "cloudflare";
    }
    if headers
        .get("x-korafs-direct-tls")
        .and_then(|v| v.to_str().ok())
        .map(|v| v == "1")
        .unwrap_or(false)
    {
        return "direct_tls";
    }
    if headers.contains_key("x-forwarded-proto")
        || headers.contains_key("forwarded")
        || headers.contains_key("x-real-ip")
        || headers.contains_key("x-forwarded-for")
    {
        return "reverse_proxy";
    }
    "direct_http"
}

fn parse_forwarded_param<'a>(headers: &'a axum::http::HeaderMap, key: &str) -> Option<&'a str> {
    let raw = headers.get("forwarded")?.to_str().ok()?;
    let first = raw.split(',').next()?;
    for part in first.split(';') {
        let Some((k, v)) = part.trim().split_once('=') else {
            continue;
        };
        if k.trim().eq_ignore_ascii_case(key) {
            let clean = v.trim().trim_matches('"');
            if !clean.is_empty() {
                return Some(clean);
            }
        }
    }
    None
}

/// 严格判断当前请求是否经由 HTTPS 抵达（结合原生 TLS 传输标记与受信任反代头）
pub fn is_https_request_with_peer(
    headers: &axum::http::HeaderMap,
    peer: Option<&RequestPeerInfo>,
    trusted_proxies: &[String],
) -> bool {
    if let Some(p) = peer {
        if p.is_direct_tls {
            return true;
        }
        if !crate::net::is_trusted_proxy_ip(p.peer_ip, trusted_proxies) {
            return false;
        }
    }
    is_https_request(headers)
}

pub fn is_https_request(headers: &axum::http::HeaderMap) -> bool {
    if headers
        .get("x-korafs-direct-tls")
        .and_then(|v| v.to_str().ok())
        .map(|v| v == "1")
        .unwrap_or(false)
    {
        return true;
    }
    if let Some(proto) = headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(',').next())
        .map(str::trim)
        .filter(|p| !p.is_empty())
    {
        return proto.eq_ignore_ascii_case("https");
    }
    if let Some(proto) = parse_forwarded_param(headers, "proto") {
        return proto.eq_ignore_ascii_case("https");
    }
    if let Some(cf) = headers.get("cf-visitor").and_then(|v| v.to_str().ok())
        && cf.contains("\"https\"")
    {
        return true;
    }
    if headers
        .get("front-end-https")
        .or_else(|| headers.get("x-forwarded-ssl"))
        .and_then(|v| v.to_str().ok())
        .map(|v| v.trim().eq_ignore_ascii_case("on"))
        .unwrap_or(false)
    {
        return true;
    }
    if headers
        .get(axum::http::header::ORIGIN)
        .and_then(|v| v.to_str().ok())
        .map(|v| v.trim().starts_with("https://"))
        .unwrap_or(false)
    {
        return true;
    }
    if headers
        .get(axum::http::header::REFERER)
        .and_then(|v| v.to_str().ok())
        .map(|v| v.trim().starts_with("https://"))
        .unwrap_or(false)
    {
        return true;
    }
    false
}

/// 校验并规范化 Host/Authority（拦截控制字符、空白、路径与 userinfo，自动为裸 IPv6 加方括号）
pub fn sanitize_host_authority(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > 255
        || trimmed.chars().any(|c| c.is_control() || c.is_whitespace() || matches!(c, '/' | '\\' | '?' | '#' | '@'))
    {
        return None;
    }
    if let Ok(v6) = trimmed.parse::<std::net::Ipv6Addr>() {
        return Some(format!("[{v6}]"));
    }
    if let Some(rest) = trimmed.strip_prefix('[') {
        let (inner, after) = rest.split_once(']')?;
        if inner.parse::<std::net::Ipv6Addr>().is_err() {
            return None;
        }
        if after.is_empty() {
            return Some(format!("[{inner}]"));
        }
        let port = after.strip_prefix(':')?.parse::<u16>().ok()?;
        return Some(format!("[{inner}]:{port}"));
    }
    if let Some((h, p)) = trimmed.rsplit_once(':') {
        if h.is_empty() || h.contains(':') {
            return None;
        }
        let port = p.parse::<u16>().ok()?;
        return Some(format!("{h}:{port}"));
    }
    Some(trimmed.to_string())
}

fn host_has_port(host: &str) -> bool {
    if let Some(rest) = host.strip_prefix('[') {
        rest.split_once(']').map(|(_, after)| after.starts_with(':')).unwrap_or(false)
    } else {
        host.matches(':').count() == 1
    }
}

fn sanitize_origin(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_end_matches('/');
    let (scheme, rest) = if let Some(r) = trimmed.strip_prefix("https://") {
        ("https", r)
    } else {
        ("http", trimmed.strip_prefix("http://")?)
    };
    let authority = sanitize_host_authority(rest)?;
    Some(format!("{scheme}://{authority}"))
}

pub fn resolve_dynamic_base_url(headers: &axum::http::HeaderMap, fallback_listen: &str) -> String {
    if let Some(origin) = headers
        .get(axum::http::header::ORIGIN)
        .and_then(|v| v.to_str().ok())
        .and_then(sanitize_origin)
    {
        return origin;
    }
    let host = headers
        .get("x-forwarded-host")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(',').next())
        .and_then(sanitize_host_authority)
        .or_else(|| parse_forwarded_param(headers, "host").and_then(sanitize_host_authority))
        .or_else(|| {
            headers
                .get(axum::http::header::HOST)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.split(',').next())
                .and_then(sanitize_host_authority)
        });
    if let Some(h) = host {
        let proto = if is_https_request(headers) { "https" } else { "http" };
        if !host_has_port(&h)
            && let Some(port) = headers
                .get("x-forwarded-port")
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.split(',').next())
                .map(str::trim)
                .and_then(|p| p.parse::<u16>().ok())
        {
            let is_default = (proto == "https" && port == 443) || (proto == "http" && port == 80);
            if !is_default {
                return format!("{proto}://{h}:{port}");
            }
        }
        return format!("{proto}://{h}");
    }
    let port = fallback_listen
        .rsplit_once(':')
        .and_then(|(_, p)| p.parse::<u16>().ok())
        .unwrap_or(8090);
    format!("http://127.0.0.1:{port}")
}

pub fn check_disk_space(path: &std::path::Path) -> Option<(u64, u64, u64)> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let target = if path.exists() {
        path.to_path_buf()
    } else {
        path.ancestors().find(|p| p.exists())?.to_path_buf()
    };
    let c_path = CString::new(target.as_os_str().as_bytes()).ok()?;
    unsafe {
        let mut stat: libc::statvfs = std::mem::zeroed();
        if libc::statvfs(c_path.as_ptr(), &mut stat) != 0 {
            return None;
        }
        let frsize = if stat.f_frsize > 0 { stat.f_frsize as u64 } else { stat.f_bsize as u64 };
        let total = (stat.f_blocks as u64).saturating_mul(frsize);
        let avail = (stat.f_bavail as u64).saturating_mul(frsize);
        let free = (stat.f_bfree as u64).saturating_mul(frsize);
        let used = total.saturating_sub(free);
        Some((total, used, avail))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::{HeaderMap, HeaderValue};

    #[test]
    fn resolves_reverse_proxy_headers_across_nginx_caddy_cf_and_ipv6() {
        let mut h = HeaderMap::new();
        h.insert("host", HeaderValue::from_static("127.0.0.1:8090"));
        h.insert("x-forwarded-host", HeaderValue::from_static("nas.example.com"));
        h.insert("x-forwarded-proto", HeaderValue::from_static("https"));
        assert_eq!(resolve_dynamic_base_url(&h, "127.0.0.1:8090"), "https://nas.example.com");

        let mut h2 = HeaderMap::new();
        h2.insert("forwarded", HeaderValue::from_static("for=1.2.3.4;proto=https;host=drive.example.org"));
        assert_eq!(resolve_dynamic_base_url(&h2, "127.0.0.1:8090"), "https://drive.example.org");

        let mut h3 = HeaderMap::new();
        h3.insert("host", HeaderValue::from_static("nas.example.com"));
        h3.insert("referer", HeaderValue::from_static("https://nas.example.com/#/settings"));
        assert_eq!(resolve_dynamic_base_url(&h3, "127.0.0.1:8090"), "https://nas.example.com");

        let mut h4 = HeaderMap::new();
        h4.insert("x-forwarded-host", HeaderValue::from_static("[2001:db8::1]"));
        h4.insert("x-forwarded-proto", HeaderValue::from_static("https"));
        h4.insert("x-forwarded-port", HeaderValue::from_static("8443"));
        assert_eq!(resolve_dynamic_base_url(&h4, "127.0.0.1:8090"), "https://[2001:db8::1]:8443");
    }
}
