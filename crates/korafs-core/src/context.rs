use crate::config::Config;
use crate::sandbox::MountTable;
use dashmap::DashMap;
use sqlx::SqlitePool;
use std::path::PathBuf;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::RwLock;
use tokio_util::sync::CancellationToken;

const MAX_AUTH_CACHE_ENTRIES: usize = 512;

#[derive(Clone)]
pub struct CachedAuthUser {
    pub username: String,
    pub password_fingerprint: String,
    pub session_version: i64,
    pub role: String,
    pub root_dir: String,
    pub readonly: bool,
    pub allow_hidden: bool,
    pub cached_at: Instant,
}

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
    pub auth_cache: Arc<DashMap<i64, CachedAuthUser>>,
    pub auth_cache_epoch: Arc<AtomicU64>,
    pub last_media_stream_at: Arc<AtomicI64>,
    pub fs_events: tokio::sync::broadcast::Sender<String>,
    pub shutdown_token: CancellationToken,
}

/// 由 HTTP/HTTPS 监听层注入的不可伪造传输元信息
#[derive(Clone, Copy, Debug)]
pub struct RequestPeerInfo {
    pub peer_ip: std::net::IpAddr,
    pub is_direct_tls: bool,
}

fn unix_now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

impl CoreState {
    pub fn get_cached_auth_user(&self, user_id: i64, ttl: Duration) -> Option<CachedAuthUser> {
        let hit = self.auth_cache.get(&user_id)?;
        if hit.cached_at.elapsed() < ttl {
            return Some(hit.clone());
        }
        drop(hit);
        self.auth_cache.remove(&user_id);
        None
    }

    pub fn auth_cache_epoch(&self) -> u64 {
        self.auth_cache_epoch.load(Ordering::Acquire)
    }

    pub fn put_cached_auth_user(&self, user_id: i64, entry: CachedAuthUser, expected_epoch: u64) {
        if self.auth_cache_epoch.load(Ordering::Acquire) != expected_epoch {
            return;
        }
        if self.auth_cache.len() >= MAX_AUTH_CACHE_ENTRIES && !self.auth_cache.contains_key(&user_id) {
            self.auth_cache.clear();
        }
        self.auth_cache.insert(user_id, entry);
    }

    pub fn invalidate_auth_cache(&self, user_id: i64) {
        self.auth_cache_epoch.fetch_add(1, Ordering::AcqRel);
        self.auth_cache.remove(&user_id);
    }

    pub fn mark_media_stream_active(&self) {
        self.last_media_stream_at.store(unix_now_secs(), Ordering::Relaxed);
    }

    pub fn is_media_stream_recent(&self, window_secs: i64) -> bool {
        let last = self.last_media_stream_at.load(Ordering::Relaxed);
        last > 0 && unix_now_secs().saturating_sub(last) < window_secs
    }

    /// 广播文件系统变更通知，供前端 FileBrowser 通过 SSE 实时刷新
    pub fn emit_fs_change(&self, abs_path: &std::path::Path) {
        let mut canon_abs: Option<PathBuf> = None;
        for m in self.mounts.list_mounts() {
            let matched_rel = abs_path.strip_prefix(&m.path).ok().or_else(|| {
                let m_canon = self.mounts.canonical_path(&m.name)?;
                if let Ok(r) = abs_path.strip_prefix(&m_canon) {
                    return Some(r);
                }
                if canon_abs.is_none() {
                    canon_abs = abs_path.canonicalize().ok();
                }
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
        let forwarded = extract_forwarded_client_ip(headers, trusted_proxies);
        return forwarded.unwrap_or_else(|| norm_peer.to_string());
    }
    "local".to_string()
}

fn parse_valid_ip(raw: &str) -> Option<std::net::IpAddr> {
    let trimmed = raw.trim().trim_matches('"');
    let without_brackets = trimmed
        .strip_prefix('[')
        .and_then(|s| s.split(']').next())
        .unwrap_or(trimmed);
    let ip: std::net::IpAddr = without_brackets.parse().ok()?;
    Some(match ip {
        std::net::IpAddr::V6(v6) => v6.to_ipv4_mapped().map(std::net::IpAddr::V4).unwrap_or(ip),
        other => other,
    })
}

fn extract_forwarded_client_ip(
    headers: &axum::http::HeaderMap,
    trusted_proxies: &[String],
) -> Option<String> {
    // 1. 优先从右向左解析 X-Forwarded-For，取首个非受信任代理的合法 IP（屏蔽左侧伪造与未覆写 X-Real-IP 的反代绕过）
    if let Some(xff) = headers.get("x-forwarded-for").and_then(|v| v.to_str().ok()) {
        let mut last_valid = None;
        for part in xff.rsplit(',') {
            if let Some(ip) = parse_valid_ip(part) {
                last_valid = Some(ip);
                if !crate::net::is_trusted_proxy_ip(ip, trusted_proxies) {
                    return Some(ip.to_string());
                }
            }
        }
        // 仅当 XFF 全为受信任代理且确实经由 Cloudflare（存在 CF-Ray）时采信 CF 专用头
        if !trusted_proxies.is_empty() && headers.contains_key("cf-ray") {
            for key in ["cf-connecting-ip", "true-client-ip"] {
                if let Some(ip) = headers
                    .get(key)
                    .and_then(|v| v.to_str().ok())
                    .and_then(|s| s.split(',').next())
                    .and_then(parse_valid_ip)
                {
                    return Some(ip.to_string());
                }
            }
        }
        if let Some(ip) = last_valid {
            return Some(ip.to_string());
        }
    }

    // 2. 无 X-Forwarded-For 时再回退 X-Real-IP / CF 专用头（仅限已验证的受信任代理来源）
    if let Some(ip) = headers
        .get("x-real-ip")
        .and_then(|v| v.to_str().ok())
        .and_then(parse_valid_ip)
    {
        return Some(ip.to_string());
    }
    if !trusted_proxies.is_empty() && headers.contains_key("cf-ray") {
        for key in ["cf-connecting-ip", "true-client-ip"] {
            if let Some(ip) = headers
                .get(key)
                .and_then(|v| v.to_str().ok())
                .and_then(|s| s.split(',').next())
                .and_then(parse_valid_ip)
            {
                return Some(ip.to_string());
            }
        }
    }
    None
}

/// 带硬上限与过期清理的限流记账工具（防海量伪造 IP 触发 DashMap O(N²) / OOM）
pub fn record_bounded_rate_limit(
    map: &DashMap<String, (u32, i64)>,
    key: &str,
    now: i64,
    window_secs: i64,
    max_entries: usize,
) -> (u32, i64) {
    if map.len() >= max_entries && !map.contains_key(key) {
        map.retain(|_, (_, since)| now - *since < window_secs);
        if map.len() >= max_entries {
            let drop_n = (max_entries / 8).max(1);
            let mut oldest: Vec<(String, i64)> = map
                .iter()
                .map(|e| (e.key().clone(), e.value().1))
                .collect();
            oldest.sort_unstable_by_key(|(_, since)| *since);
            for (k, _) in oldest.into_iter().take(drop_n) {
                map.remove(&k);
            }
        }
    }
    let mut entry = map.entry(key.to_string()).or_insert((0, now));
    if now - entry.1 >= window_secs {
        *entry = (1, now);
    } else {
        entry.0 = entry.0.saturating_add(1);
    }
    *entry
}

pub fn extract_request_host_with_peer(
    headers: &axum::http::HeaderMap,
    peer: Option<&RequestPeerInfo>,
    trusted_proxies: &[String],
) -> String {
    let trust_fwd = peer
        .map(|p| crate::net::is_trusted_proxy_ip(p.peer_ip, trusted_proxies))
        .unwrap_or(false);
    if trust_fwd
        && let Some(h) = headers
            .get("x-forwarded-host")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.split(',').next())
            .map(str::trim)
            .filter(|h| !h.is_empty())
            .or_else(|| parse_forwarded_param(headers, "host"))
    {
        return h.to_string();
    }
    headers
        .get(axum::http::header::HOST)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(',').next())
        .map(str::trim)
        .filter(|h| !h.is_empty())
        .unwrap_or("")
        .to_string()
}

/// 去除 Host 头中的端口部分（兼容 IPv6 方括号字面量）
pub fn strip_host_port(host: &str) -> &str {
    let trimmed = host.trim();
    if let Some(rest) = trimmed.strip_prefix('[')
        && let Some((inner, _)) = rest.split_once(']')
    {
        return inner;
    }
    trimmed.split(':').next().unwrap_or(trimmed)
}

pub fn detect_access_via_with_peer(
    headers: &axum::http::HeaderMap,
    peer: Option<&RequestPeerInfo>,
    trusted_proxies: &[String],
) -> &'static str {
    if peer.is_some_and(|p| p.is_direct_tls) {
        return "direct_tls";
    }
    let trust_fwd = peer
        .map(|p| crate::net::is_trusted_proxy_ip(p.peer_ip, trusted_proxies))
        .unwrap_or(false);
    if trust_fwd {
        if headers.contains_key("cf-ray")
            || headers.contains_key("cf-connecting-ip")
            || headers.contains_key("cf-visitor")
        {
            return "cloudflare";
        }
        if headers.contains_key("x-forwarded-proto")
            || headers.contains_key("forwarded")
            || headers.contains_key("x-real-ip")
            || headers.contains_key("x-forwarded-for")
        {
            return "reverse_proxy";
        }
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

fn is_https_request(headers: &axum::http::HeaderMap) -> bool {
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
    headers
        .get("front-end-https")
        .or_else(|| headers.get("x-forwarded-ssl"))
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("on"))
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

/// 仅供服务端回调（如 OnlyOffice Document Server）使用的基准 URL：
/// 忽略可伪造的 Origin / Referer，且仅当连接来源属于 trusted_proxies 时信任 X-Forwarded-* / Forwarded
pub fn resolve_server_base_url(
    headers: &axum::http::HeaderMap,
    peer: Option<&RequestPeerInfo>,
    trusted_proxies: &[String],
    fallback_listen: &str,
) -> String {
    let trust_fwd = peer
        .map(|p| crate::net::is_trusted_proxy_ip(p.peer_ip, trusted_proxies))
        .unwrap_or(false);
    let host = if trust_fwd {
        headers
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
            })
    } else {
        headers
            .get(axum::http::header::HOST)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.split(',').next())
            .and_then(sanitize_host_authority)
    };
    if let Some(h) = host {
        let proto = if is_https_request_with_peer(headers, peer, trusted_proxies) {
            "https"
        } else {
            "http"
        };
        if trust_fwd
            && !host_has_port(&h)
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
        let trusted_peer = RequestPeerInfo {
            peer_ip: "127.0.0.1".parse().unwrap(),
            is_direct_tls: false,
        };
        let mut h = HeaderMap::new();
        h.insert("host", HeaderValue::from_static("127.0.0.1:8090"));
        h.insert("x-forwarded-host", HeaderValue::from_static("nas.example.com"));
        h.insert("x-forwarded-proto", HeaderValue::from_static("https"));
        assert_eq!(resolve_server_base_url(&h, Some(&trusted_peer), &[], "127.0.0.1:8090"), "https://nas.example.com");

        let mut h2 = HeaderMap::new();
        h2.insert("forwarded", HeaderValue::from_static("for=1.2.3.4;proto=https;host=drive.example.org"));
        assert_eq!(resolve_server_base_url(&h2, Some(&trusted_peer), &[], "127.0.0.1:8090"), "https://drive.example.org");

        let mut h3 = HeaderMap::new();
        h3.insert("host", HeaderValue::from_static("nas.example.com"));
        h3.insert("referer", HeaderValue::from_static("https://nas.example.com/#/settings"));
        assert_eq!(resolve_server_base_url(&h3, Some(&trusted_peer), &[], "127.0.0.1:8090"), "http://nas.example.com");

        let mut h4 = HeaderMap::new();
        h4.insert("x-forwarded-host", HeaderValue::from_static("[2001:db8::1]"));
        h4.insert("x-forwarded-proto", HeaderValue::from_static("https"));
        h4.insert("x-forwarded-port", HeaderValue::from_static("8443"));
        assert_eq!(resolve_server_base_url(&h4, Some(&trusted_peer), &[], "127.0.0.1:8090"), "https://[2001:db8::1]:8443");

        let mut spoof = HeaderMap::new();
        spoof.insert("origin", HeaderValue::from_static("http://169.254.169.254"));
        spoof.insert("x-forwarded-host", HeaderValue::from_static("evil.internal"));
        spoof.insert("host", HeaderValue::from_static("drive.example.com"));
        let untrusted = RequestPeerInfo {
            peer_ip: "203.0.113.9".parse().unwrap(),
            is_direct_tls: false,
        };
        assert_eq!(
            resolve_server_base_url(&spoof, Some(&untrusted), &[], "127.0.0.1:8090"),
            "http://drive.example.com"
        );
    }

    #[test]
    fn xff_takes_precedence_over_unstripped_x_real_ip() {
        let mut h = HeaderMap::new();
        h.insert("x-real-ip", HeaderValue::from_static("198.51.100.250"));
        h.insert("x-forwarded-for", HeaderValue::from_static("203.0.113.7, 127.0.0.1"));
        let peer = Some("127.0.0.1".parse().unwrap());
        assert_eq!(extract_client_ip_with_peer(&h, peer, &[]), "203.0.113.7");
        assert_eq!(extract_client_ip_with_peer(&h, None, &[]), "local");
    }
}
