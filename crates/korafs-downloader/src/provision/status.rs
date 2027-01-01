use super::detect::{detect_binary_version, detect_engine_binary, extract_semver_str};
use super::DownloaderRuntimeStatus;
use crate::common::is_loopback_url;
use korafs_core::config::DownloadersConfig;
use std::path::{Path, PathBuf};

pub(super) fn extract_port(url: &str, default_port: u16) -> u16 {
    reqwest::Url::parse(url.trim())
        .ok()
        .and_then(|u| u.port_or_known_default())
        .unwrap_or(default_port)
}

pub(super) async fn tcp_reachable(host_port: &str) -> bool {
    tokio::time::timeout(
        std::time::Duration::from_millis(250),
        tokio::net::TcpStream::connect(host_port),
    )
    .await
    .map(|r| r.is_ok())
    .unwrap_or(false)
}

/// 精确探测本机端口是否真的运行着 qBittorrent WebUI（避免将占用 8080 的其他 Web 服务误判为 qBittorrent）
pub(super) async fn is_qb_http_service(base_url: &str) -> bool {
    let client = super::http_probe_client();
    let url = format!("{}/api/v2/app/webapiVersion", base_url.trim_end_matches('/'));
    match client.get(&url).send().await {
        Ok(resp) => {
            let st = resp.status().as_u16();
            if st == 200 {
                let txt = resp.text().await.unwrap_or_default();
                extract_semver_str(&txt).is_some()
            } else if st == 403 {
                // qBittorrent 未登录访问 /api/v2/app/webapiVersion 时返回 403 纯文本 Forbidden
                let ct = resp
                    .headers()
                    .get("content-type")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .to_ascii_lowercase();
                !ct.contains("application/json")
            } else {
                false
            }
        }
        Err(_) => false,
    }
}

pub fn generate_secret(len: usize) -> String {
    const CHARSET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz23456789";
    let mut buf = vec![0u8; len];
    let ok = std::fs::File::open("/dev/urandom")
        .and_then(|mut f| std::io::Read::read_exact(&mut f, &mut buf))
        .is_ok();
    if !ok {
        let mut seed = chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0) as u64
            ^ (std::process::id() as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        for b in &mut buf {
            seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            *b = (seed >> 32) as u8;
        }
    }
    buf.into_iter()
        .map(|b| CHARSET[(b as usize) % CHARSET.len()] as char)
        .collect()
}

/// 巡检下载器的安装、运行、连接与双栈/回环配置状态。
async fn inspect_engine_status(
    engine: &'static str,
    cfg: &DownloadersConfig,
    root_dir: &str,
) -> DownloaderRuntimeStatus {
    let (enabled, url, save_path, auto_trackers, default_port, note) = match engine {
        "qb" => (cfg.qbittorrent.enabled, cfg.qbittorrent.url.as_str(), cfg.qbittorrent.save_path.as_str(), cfg.qbittorrent.auto_trackers, 8080, "BT / 磁力 / 种子"),
        "aria2" => (cfg.aria2.enabled, cfg.aria2.rpc_url.as_str(), cfg.aria2.save_path.as_str(), cfg.aria2.auto_trackers, 6060, "HTTP / FTP / 磁力"),
        "transmission" => (cfg.transmission.enabled, cfg.transmission.rpc_url.as_str(), cfg.transmission.save_path.as_str(), cfg.transmission.auto_trackers, 9090, "BT / PT"),
        _ => (cfg.xunlei.enabled, cfg.xunlei.url.as_str(), cfg.xunlei.save_path.as_str(), false, 7070, "迅雷 / ed2k / 磁力"),
    };
    let bin = tokio::task::spawn_blocking(move || detect_engine_binary(engine))
        .await
        .ok()
        .flatten();
    let bin_ver = match bin.as_deref() {
        Some(b) => detect_binary_version(b).await,
        None => None,
    };
    let save = crate::common::resolve_effective_dir(save_path, root_dir).to_string();
    let (connected, ver) = if enabled && !url.trim().is_empty() {
        let timeout = std::time::Duration::from_secs(2);
        let res = match engine {
            "qb" => tokio::time::timeout(timeout, crate::qb::QbEngine::new(cfg.qbittorrent.clone()).test_connection()).await,
            "aria2" => tokio::time::timeout(timeout, crate::aria2::Aria2Engine::new(cfg.aria2.clone()).test_connection()).await,
            "transmission" => tokio::time::timeout(timeout, crate::transmission::TransmissionClient::new(cfg.transmission.clone()).test_connection()).await,
            _ => tokio::time::timeout(timeout, crate::xunlei::XunleiClient::new(cfg.xunlei.clone()).test_connection()).await,
        };
        match res {
            Ok(Ok(v)) => (true, Some(v)),
            _ => (false, None),
        }
    } else {
        (false, None)
    };
    let port = extract_port(url, default_port);
    let is_local = url.trim().is_empty() || is_loopback_url(url);
    let running = if connected {
        true
    } else if !is_local {
        false
    } else if engine == "qb" {
        let cur_u = format!("http://127.0.0.1:{port}");
        let (p_cur, p_8080, p_8081) = tokio::join!(
            is_qb_http_service(&cur_u),
            is_qb_http_service("http://127.0.0.1:8080"),
            is_qb_http_service("http://127.0.0.1:8081"),
        );
        p_cur || p_8080 || p_8081
    } else {
        let addr = format!("127.0.0.1:{port}");
        let default_addr = format!("127.0.0.1:{default_port}");
        let (p1, p2) = tokio::join!(tcp_reachable(&addr), tcp_reachable(&default_addr));
        p1 || p2
    };
    DownloaderRuntimeStatus {
        engine: engine.into(),
        enabled,
        installed: bin.is_some() || running || connected,
        install_method: String::new(),
        binary_path: bin,
        running,
        connected,
        installed_version: ver.as_deref().and_then(extract_semver_str).or(bin_ver.clone()),
        latest_version: None,
        has_update: false,
        version: ver.or(bin_ver),
        save_path: save,
        auto_trackers,
        loopback_only: is_loopback_url(url),
        dual_stack: true,
        note: note.into(),
    }
}

pub async fn inspect_single_status(
    engine: &str,
    cfg: &DownloadersConfig,
    root_dir: &str,
) -> Option<DownloaderRuntimeStatus> {
    let eng = crate::common::canonical_engine(engine)?;
    Some(inspect_engine_status(eng, cfg, root_dir).await)
}

pub async fn inspect_statuses(
    cfg: &DownloadersConfig,
    root_dir: &str,
) -> Vec<DownloaderRuntimeStatus> {
    let (qb_st, a2_st, tr_st, xl_st) = tokio::join!(
        inspect_engine_status("qb", cfg, root_dir),
        inspect_engine_status("aria2", cfg, root_dir),
        inspect_engine_status("transmission", cfg, root_dir),
        inspect_engine_status("xunlei", cfg, root_dir),
    );
    vec![qb_st, a2_st, tr_st, xl_st]
}

/// 校验目录是否存在且当前运行用户具备真实写权限（避免 /data 等 root 属主目录导致下载器 Permission denied）
pub fn is_dir_writable(dir: &Path) -> bool {
    if dir.as_os_str().is_empty() {
        return false;
    }
    if std::fs::create_dir_all(dir).is_err() {
        return false;
    }
    let probe = dir.join(format!(".korafs_wtest_{}", uuid::Uuid::new_v4().simple()));
    if std::fs::write(&probe, b"ok").is_ok() {
        let _ = std::fs::remove_file(&probe);
        true
    } else {
        false
    }
}

/// 解析可写的下载目录：若当前配置为空或无写权限（如 /data），自动回退到可写的存储根目录或用户目录
pub fn resolve_writable_save_path(current: &str, root_dir: &str) -> String {
    let cur = current.trim();
    if !cur.is_empty() {
        let p = Path::new(cur);
        if is_dir_writable(p) {
            return std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf()).to_string_lossy().into_owned();
        }
    }
    let root = root_dir.trim();
    if !root.is_empty() {
        let rp = Path::new(root);
        if is_dir_writable(rp) {
            return std::fs::canonicalize(rp).unwrap_or_else(|_| rp.to_path_buf()).to_string_lossy().into_owned();
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        let dl = PathBuf::from(home).join("Downloads");
        if is_dir_writable(&dl) {
            return dl.to_string_lossy().into_owned();
        }
    }
    let fallback = std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")).join("data").join("files");
    let _ = std::fs::create_dir_all(&fallback);
    fallback.to_string_lossy().into_owned()
}

