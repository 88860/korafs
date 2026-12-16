use super::detect::{
    detect_binary_version, detect_engine_binary, extract_semver_str, find_xunlei_binary,
};
use super::DownloaderRuntimeStatus;
use korafs_core::config::DownloadersConfig;
use std::path::{Path, PathBuf};

pub(super) fn extract_port(url: &str, default_port: u16) -> u16 {
    reqwest::Url::parse(url.trim())
        .ok()
        .and_then(|u| u.port_or_known_default())
        .unwrap_or(default_port)
}

pub(super) fn is_loopback_url(url: &str) -> bool {
    let u = url.trim().to_ascii_lowercase();
    u.is_empty()
        || u.contains("://127.0.0.1")
        || u.contains("://localhost")
        || u.contains("://[::1]")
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

/// 巡检 4 个下载器的安装、运行、连接与双栈/回环配置状态
async fn inspect_qb_status(cfg: &DownloadersConfig, root_dir: &str) -> DownloaderRuntimeStatus {
    let qb_cfg = cfg.qbittorrent.clone();
    let qb_bin = tokio::task::spawn_blocking(|| detect_engine_binary("qb")).await.ok().flatten();
    let qb_bin_ver = match qb_bin.as_deref() { Some(b) => detect_binary_version(b).await, None => None };
    let qb_save = if qb_cfg.save_path.trim().is_empty() { root_dir.to_string() } else { qb_cfg.save_path.trim().to_string() };
    let (qb_conn, qb_ver) = if qb_cfg.enabled && !qb_cfg.url.trim().is_empty() {
        match tokio::time::timeout(
            std::time::Duration::from_secs(2),
            crate::qb::QbEngine::new(qb_cfg.clone()).test_connection(),
        ).await {
            Ok(Ok(v)) => (true, Some(v)),
            _ => (false, None),
        }
    } else {
        (false, None)
    };
    let qb_port = extract_port(&qb_cfg.url, 8080);
    let qb_running = if qb_conn {
        true
    } else {
        let qb_u = format!("http://127.0.0.1:{qb_port}");
        let (p_cur, p_8080, p_8081) = tokio::join!(
            is_qb_http_service(&qb_u),
            is_qb_http_service("http://127.0.0.1:8080"),
            is_qb_http_service("http://127.0.0.1:8081"),
        );
        p_cur || p_8080 || p_8081
    };
    DownloaderRuntimeStatus {
        engine: "qb".into(),
        enabled: qb_cfg.enabled,
        installed: qb_bin.is_some() || qb_running || qb_conn,
        install_method: String::new(),
        binary_path: qb_bin,
        running: qb_running,
        connected: qb_conn,
        installed_version: qb_ver.as_deref().and_then(extract_semver_str).or(qb_bin_ver.clone()),
        latest_version: None,
        has_update: false,
        version: qb_ver.or(qb_bin_ver),
        save_path: qb_save,
        auto_trackers: qb_cfg.auto_trackers,
        loopback_only: is_loopback_url(&qb_cfg.url),
        dual_stack: true,
        note: "BT / 磁力 / 种子".into(),
    }
}

async fn inspect_aria2_status(cfg: &DownloadersConfig, root_dir: &str) -> DownloaderRuntimeStatus {
    let a2_cfg = cfg.aria2.clone();
    let a2_bin = tokio::task::spawn_blocking(|| detect_engine_binary("aria2")).await.ok().flatten();
    let a2_bin_ver = match a2_bin.as_deref() { Some(b) => detect_binary_version(b).await, None => None };
    let a2_save = if a2_cfg.save_path.trim().is_empty() { root_dir.to_string() } else { a2_cfg.save_path.trim().to_string() };
    let (a2_conn, a2_ver) = if a2_cfg.enabled && !a2_cfg.rpc_url.trim().is_empty() {
        match tokio::time::timeout(
            std::time::Duration::from_secs(2),
            crate::aria2::Aria2Engine::new(a2_cfg.clone()).test_connection(),
        ).await {
            Ok(Ok(v)) => (true, Some(v)),
            _ => (false, None),
        }
    } else {
        (false, None)
    };
    let a2_port = extract_port(&a2_cfg.rpc_url, 6060);
    let a2_running = if a2_conn {
        true
    } else {
        let a2_addr = format!("127.0.0.1:{a2_port}");
        let (p1, p2) = tokio::join!(
            tcp_reachable(&a2_addr),
            tcp_reachable("127.0.0.1:6060"),
        );
        p1 || p2
    };
    DownloaderRuntimeStatus {
        engine: "aria2".into(),
        enabled: a2_cfg.enabled,
        installed: a2_bin.is_some() || a2_running || a2_conn,
        install_method: String::new(),
        binary_path: a2_bin,
        running: a2_running,
        connected: a2_conn,
        installed_version: a2_ver.as_deref().and_then(extract_semver_str).or(a2_bin_ver.clone()),
        latest_version: None,
        has_update: false,
        version: a2_ver.or(a2_bin_ver),
        save_path: a2_save,
        auto_trackers: a2_cfg.auto_trackers,
        loopback_only: is_loopback_url(&a2_cfg.rpc_url),
        dual_stack: true,
        note: "HTTP / FTP / 磁力".into(),
    }
}

async fn inspect_transmission_status(cfg: &DownloadersConfig, root_dir: &str) -> DownloaderRuntimeStatus {
    let tr_cfg = cfg.transmission.clone();
    let tr_bin = tokio::task::spawn_blocking(|| detect_engine_binary("transmission")).await.ok().flatten();
    let tr_bin_ver = match tr_bin.as_deref() { Some(b) => detect_binary_version(b).await, None => None };
    let tr_save = if tr_cfg.save_path.trim().is_empty() { root_dir.to_string() } else { tr_cfg.save_path.trim().to_string() };
    let (tr_conn, tr_ver) = if tr_cfg.enabled && !tr_cfg.rpc_url.trim().is_empty() {
        match tokio::time::timeout(
            std::time::Duration::from_secs(2),
            crate::transmission::TransmissionClient::new(tr_cfg.clone()).test_connection(),
        ).await {
            Ok(Ok(v)) => (true, Some(v)),
            _ => (false, None),
        }
    } else {
        (false, None)
    };
    let tr_port = extract_port(&tr_cfg.rpc_url, 9090);
    let tr_running = if tr_conn {
        true
    } else {
        let tr_addr = format!("127.0.0.1:{tr_port}");
        let (p1, p2) = tokio::join!(
            tcp_reachable(&tr_addr),
            tcp_reachable("127.0.0.1:9090"),
        );
        p1 || p2
    };
    DownloaderRuntimeStatus {
        engine: "transmission".into(),
        enabled: tr_cfg.enabled,
        installed: tr_bin.is_some() || tr_running || tr_conn,
        install_method: String::new(),
        binary_path: tr_bin,
        running: tr_running,
        connected: tr_conn,
        installed_version: tr_ver.as_deref().and_then(extract_semver_str).or(tr_bin_ver.clone()),
        latest_version: None,
        has_update: false,
        version: tr_ver.or(tr_bin_ver),
        save_path: tr_save,
        auto_trackers: tr_cfg.auto_trackers,
        loopback_only: is_loopback_url(&tr_cfg.rpc_url),
        dual_stack: true,
        note: "BT / PT".into(),
    }
}

async fn inspect_xunlei_status(cfg: &DownloadersConfig, root_dir: &str) -> DownloaderRuntimeStatus {
    let xl_cfg = cfg.xunlei.clone();
    let xl_bin = tokio::task::spawn_blocking(find_xunlei_binary).await.ok().flatten();
    let xl_bin_ver = match xl_bin.as_deref() { Some(b) => detect_binary_version(b).await, None => None };
    let xl_save = if xl_cfg.save_path.trim().is_empty() { root_dir.to_string() } else { xl_cfg.save_path.trim().to_string() };
    let (xl_conn, xl_ver) = if xl_cfg.enabled && !xl_cfg.url.trim().is_empty() {
        match tokio::time::timeout(
            std::time::Duration::from_secs(2),
            crate::xunlei::XunleiClient::new(xl_cfg.clone()).test_connection(),
        ).await {
            Ok(Ok(v)) => (true, Some(v)),
            _ => (false, None),
        }
    } else {
        (false, None)
    };
    let xl_port = extract_port(&xl_cfg.url, 7070);
    let xl_running = if xl_conn {
        true
    } else {
        let xl_addr = format!("127.0.0.1:{xl_port}");
        let (p1, p2) = tokio::join!(
            tcp_reachable(&xl_addr),
            tcp_reachable("127.0.0.1:7070"),
        );
        p1 || p2
    };
    DownloaderRuntimeStatus {
        engine: "xunlei".into(),
        enabled: xl_cfg.enabled,
        installed: xl_bin.is_some() || xl_running || xl_conn,
        install_method: String::new(),
        binary_path: xl_bin,
        running: xl_running,
        connected: xl_conn,
        installed_version: xl_ver.as_deref().and_then(extract_semver_str).or(xl_bin_ver.clone()),
        latest_version: None,
        has_update: false,
        version: xl_ver.or(xl_bin_ver),
        save_path: xl_save,
        auto_trackers: false,
        loopback_only: is_loopback_url(&xl_cfg.url),
        dual_stack: true,
        note: "迅雷 / ed2k / 磁力".into(),
    }
}

pub async fn inspect_single_status(
    engine: &str,
    cfg: &DownloadersConfig,
    root_dir: &str,
) -> Option<DownloaderRuntimeStatus> {
    match engine.trim().to_ascii_lowercase().as_str() {
        "qb" | "qbittorrent" => Some(inspect_qb_status(cfg, root_dir).await),
        "aria2" => Some(inspect_aria2_status(cfg, root_dir).await),
        "transmission" | "tr" => Some(inspect_transmission_status(cfg, root_dir).await),
        "xunlei" | "xl" => Some(inspect_xunlei_status(cfg, root_dir).await),
        _ => None,
    }
}

pub async fn inspect_statuses(
    cfg: &DownloadersConfig,
    root_dir: &str,
) -> Vec<DownloaderRuntimeStatus> {
    let (qb_st, a2_st, tr_st, xl_st) = tokio::join!(
        inspect_qb_status(cfg, root_dir),
        inspect_aria2_status(cfg, root_dir),
        inspect_transmission_status(cfg, root_dir),
        inspect_xunlei_status(cfg, root_dir),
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
    let probe = dir.join(format!(".korafs_wtest_{}", std::process::id()));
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

