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
}

pub fn extract_client_ip(headers: &axum::http::HeaderMap) -> String {
    headers
        .get("x-real-ip")
        .or_else(|| headers.get("x-forwarded-for"))
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.split(',').next())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("local")
        .to_string()
}

pub fn resolve_dynamic_base_url(headers: &axum::http::HeaderMap, fallback_listen: &str) -> String {
    if let Some(origin) = headers
        .get(axum::http::header::ORIGIN)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|o| o.starts_with("http://") || o.starts_with("https://"))
    {
        return origin.trim_end_matches('/').to_string();
    }
    let host = headers
        .get("x-forwarded-host")
        .or_else(|| headers.get(axum::http::header::HOST))
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(',').next())
        .map(str::trim)
        .filter(|h| !h.is_empty());
    if let Some(h) = host {
        let proto = headers
            .get("x-forwarded-proto")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.split(',').next())
            .map(str::trim)
            .filter(|p| *p == "https" || *p == "http")
            .unwrap_or("http");
        return format!("{}://{}", proto, h);
    }
    let port = fallback_listen
        .rsplit_once(':')
        .and_then(|(_, p)| p.parse::<u16>().ok())
        .unwrap_or(8080);
    format!("http://127.0.0.1:{}", port)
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
