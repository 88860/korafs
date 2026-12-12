use korafs_core::config::DownloadersConfig;
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use tokio::process::Command;

#[derive(Debug, Clone, Serialize)]
pub struct DownloaderRuntimeStatus {
    pub engine: String,
    pub enabled: bool,
    pub installed: bool,
    pub install_method: String,
    pub binary_path: Option<String>,
    pub running: bool,
    pub connected: bool,
    pub version: Option<String>,
    pub installed_version: Option<String>,
    pub latest_version: Option<String>,
    pub has_update: bool,
    pub save_path: String,
    pub auto_trackers: bool,
    pub loopback_only: bool,
    pub dual_stack: bool,
    pub note: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct DownloaderVersionInfo {
    pub engine: String,
    pub installed_version: Option<String>,
    pub latest_version: Option<String>,
    pub has_update: bool,
    pub release_url: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct UpdateEngineResult {
    pub engine: String,
    pub ok: bool,
    pub old_version: Option<String>,
    pub new_version: Option<String>,
    pub message: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct ProvisionResult {
    pub engine: String,
    pub ok: bool,
    pub installed: bool,
    pub started: bool,
    pub message: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct UninstallEngineResult {
    pub engine: String,
    pub ok: bool,
    pub message: String,
    pub removed_items: Vec<String>,
}

fn find_binary(candidates: &[&str]) -> Option<String> {
    for c in candidates {
        if c.starts_with('/') {
            if Path::new(c).exists() {
                return Some((*c).to_string());
            }
            continue;
        }
        if let Ok(out) = std::process::Command::new("which").arg(c).output()
            && out.status.success()
        {
            let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if !s.is_empty() {
                return Some(s);
            }
        }
    }
    None
}

fn local_bin_dir() -> PathBuf {
    let base = std::env::var("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("/tmp"));
    base.join(".local").join("bin")
}

fn engine_binary_names(engine: &str) -> &'static [&'static str] {
    match engine {
        "qb" => &["qbittorrent-nox", "x86_64-qbittorrent-nox", "aarch64-qbittorrent-nox", "qbittorrent-nox-static", "qbittorrent-enhanced-nox", "qbittorrent"],
        "aria2" => &["aria2c", "aria2c-static"],
        "transmission" => &["transmission-daemon", "transmission-gtk", "transmission-qt"],
        "xunlei" => &["xlp", "xlp-amd64", "xlp-arm64", "xunlei", "xunlei-pan-cli-launcher"],
        _ => &[],
    }
}

fn extra_search_dirs(engine: &str) -> Vec<PathBuf> {
    let mut dirs = vec![
        local_bin_dir(),
        PathBuf::from("/usr/local/sbin"),
        PathBuf::from("/usr/local/bin"),
        PathBuf::from("/usr/sbin"),
        PathBuf::from("/usr/bin"),
        PathBuf::from("/sbin"),
        PathBuf::from("/bin"),
        PathBuf::from("/snap/bin"),
        PathBuf::from("/opt/bin"),
        PathBuf::from("/var/lib/flatpak/exports/bin"),
    ];
    if let Ok(home) = std::env::var("HOME") {
        let h = PathBuf::from(&home);
        dirs.push(h.join("bin"));
        dirs.push(h.join(".local/bin"));
    }
    dirs.push(PathBuf::from("/root/.local/bin"));
    dirs.push(PathBuf::from("/root/bin"));
    match engine {
        "qb" => {
            dirs.push(PathBuf::from("/opt/qbittorrent"));
            dirs.push(PathBuf::from("/opt/qbittorrent-nox"));
            dirs.push(PathBuf::from("/root"));
            if let Ok(home) = std::env::var("HOME") {
                dirs.push(PathBuf::from(home));
            }
        }
        "aria2" => dirs.push(PathBuf::from("/opt/aria2")),
        "transmission" => dirs.push(PathBuf::from("/opt/transmission")),
        "xunlei" => {
            dirs.push(PathBuf::from("/opt/xunlei"));
            dirs.push(PathBuf::from("/opt/xlp"));
        }
        _ => {}
    }
    dirs
}

/// 从正在运行的进程 (/proc/<pid>/exe) 探测任意路径安装（静态二进制、1Panel/CasaOS、自定义目录等）
fn find_from_running_process(names: &[&str]) -> Option<String> {
    for name in names {
        if let Ok(out) = std::process::Command::new("pgrep").args(["-f", name]).output()
            && out.status.success()
        {
            for pid_str in String::from_utf8_lossy(&out.stdout).lines() {
                let pid = pid_str.trim();
                if pid.is_empty() || !pid.chars().all(|c| c.is_ascii_digit()) {
                    continue;
                }
                if let Ok(exe) = std::fs::read_link(format!("/proc/{}/exe", pid)) {
                    let exe_s = exe.to_string_lossy().trim_end_matches(" (deleted)").to_string();
                    let fname = Path::new(&exe_s)
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("")
                        .to_ascii_lowercase();
                    if names.iter().any(|cand| fname.contains(&cand.to_ascii_lowercase()))
                        && Path::new(&exe_s).is_file()
                    {
                        return Some(exe_s);
                    }
                }
            }
        }
    }
    None
}

/// 从 systemd 服务单元的 ExecStart= 探测自定义路径安装（即使服务当前已停止）
fn find_from_systemd_units(engine: &str, names: &[&str]) -> Option<String> {
    let kw = match engine {
        "qb" => "qbittorrent",
        "aria2" => "aria2",
        "transmission" => "transmission",
        "xunlei" => "xunlei",
        _ => return None,
    };
    let mut unit_dirs = vec![
        PathBuf::from("/etc/systemd/system"),
        PathBuf::from("/lib/systemd/system"),
        PathBuf::from("/usr/lib/systemd/system"),
    ];
    if let Ok(home) = std::env::var("HOME") {
        unit_dirs.push(PathBuf::from(home).join(".config/systemd/user"));
    }
    for dir in unit_dirs {
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        for ent in rd.flatten() {
            let fname = ent.file_name().to_string_lossy().to_ascii_lowercase();
            if !fname.ends_with(".service") || (!fname.contains(kw) && !(engine == "xunlei" && fname.contains("xlp"))) {
                continue;
            }
            let Ok(content) = std::fs::read_to_string(ent.path()) else { continue };
            for line in content.lines() {
                let trimmed = line.trim();
                if let Some(rest) = trimmed.strip_prefix("ExecStart=") {
                    let token = rest
                        .trim()
                        .trim_start_matches(['-', '@', '+', '!'])
                        .split_whitespace()
                        .next()
                        .unwrap_or("")
                        .trim_matches('"');
                    if token.starts_with('/') && Path::new(token).is_file() {
                        let base = Path::new(token)
                            .file_name()
                            .and_then(|n| n.to_str())
                            .unwrap_or("")
                            .to_ascii_lowercase();
                        if names.iter().any(|n| base.contains(&n.to_ascii_lowercase())) {
                            return Some(token.to_string());
                        }
                    }
                }
            }
        }
    }
    None
}

/// 全方式探测宿主机下载器可执行文件（PATH / 常见目录 / 静态构建 / Snap & Flatpak / 运行中进程 / systemd 单元）
pub fn detect_engine_binary(engine: &str) -> Option<String> {
    let names = engine_binary_names(engine);
    if names.is_empty() {
        return None;
    }
    // 1. 当前 PATH + 扩展系统/用户目录
    for name in names {
        if let Some(found) = find_binary(&[name]) {
            return Some(found);
        }
        for dir in extra_search_dirs(engine) {
            let cand = dir.join(name);
            if cand.is_file() {
                return Some(cand.to_string_lossy().into_owned());
            }
        }
    }
    // 2. 已运行的进程 (/proc/<pid>/exe)
    if let Some(found) = find_from_running_process(names) {
        return Some(found);
    }
    // 3. systemd 服务配置 (ExecStart=)
    if let Some(found) = find_from_systemd_units(engine, names) {
        return Some(found);
    }
    None
}

fn find_xunlei_binary() -> Option<String> {
    detect_engine_binary("xunlei")
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstallMethod {
    Apt(String),
    Dnf(String),
    Pacman(String),
    Apk(String),
    Snap(String),
    Flatpak(String),
    StaticBinary(PathBuf),
    ExternalService,
    NotInstalled,
}

impl InstallMethod {
    pub fn label(&self) -> &'static str {
        match self {
            InstallMethod::Apt(_) => "apt",
            InstallMethod::Dnf(_) => "dnf",
            InstallMethod::Pacman(_) => "pacman",
            InstallMethod::Apk(_) => "apk",
            InstallMethod::Snap(_) => "snap",
            InstallMethod::Flatpak(_) => "flatpak",
            InstallMethod::StaticBinary(_) => "static",
            InstallMethod::ExternalService => "external",
            InstallMethod::NotInstalled => "none",
        }
    }
}

/// 识别已探测二进制的实际安装方式（apt / dnf / pacman / apk / snap / flatpak / 静态独立二进制 / 外部服务）
pub fn detect_install_method(bin_path: Option<&str>, running_without_bin: bool) -> InstallMethod {
    let Some(raw) = bin_path else {
        return if running_without_bin {
            InstallMethod::ExternalService
        } else {
            InstallMethod::NotInstalled
        };
    };
    let canonical = std::fs::canonicalize(raw).unwrap_or_else(|_| PathBuf::from(raw));
    let canon_str = canonical.to_string_lossy();

    // 1. Snap
    if raw.starts_with("/snap/") || canon_str.starts_with("/snap/") {
        let snap_name = raw
            .strip_prefix("/snap/bin/")
            .and_then(|r| r.split('.').next())
            .or_else(|| canon_str.strip_prefix("/snap/").and_then(|r| r.split('/').next()))
            .unwrap_or("")
            .to_string();
        if !snap_name.is_empty() {
            return InstallMethod::Snap(snap_name);
        }
    }

    // 2. Flatpak
    if (raw.contains("flatpak/exports/bin/") || canon_str.contains("flatpak/"))
        && let Some(app_id) = Path::new(raw).file_name().and_then(|n| n.to_str())
    {
        return InstallMethod::Flatpak(app_id.to_string());
    }

    // 3. Debian / Ubuntu dpkg (apt)
    if find_binary(&["dpkg"]).is_some() {
        for cand in [raw, canon_str.as_ref()] {
            if let Ok(out) = std::process::Command::new("dpkg").args(["-S", cand]).output()
                && out.status.success()
            {
                let line = String::from_utf8_lossy(&out.stdout);
                if let Some(pkg) = line.lines().next().and_then(|l| l.split(':').next()) {
                    let pkg = pkg.trim();
                    if !pkg.is_empty() {
                        return InstallMethod::Apt(pkg.to_string());
                    }
                }
            }
        }
    }

    // 4. RHEL / Fedora / CentOS rpm (dnf)
    if find_binary(&["rpm"]).is_some() {
        for cand in [raw, canon_str.as_ref()] {
            if let Ok(out) = std::process::Command::new("rpm").args(["-qf", "--qf", "%{NAME}", cand]).output()
                && out.status.success()
            {
                let pkg = String::from_utf8_lossy(&out.stdout).trim().to_string();
                if !pkg.is_empty() && !pkg.contains("not owned") {
                    return InstallMethod::Dnf(pkg);
                }
            }
        }
    }

    // 5. Arch pacman
    if find_binary(&["pacman"]).is_some() {
        for cand in [raw, canon_str.as_ref()] {
            if let Ok(out) = std::process::Command::new("pacman").args(["-Qoq", cand]).output()
                && out.status.success()
            {
                let pkg = String::from_utf8_lossy(&out.stdout).trim().to_string();
                if !pkg.is_empty() {
                    return InstallMethod::Pacman(pkg);
                }
            }
        }
    }

    // 6. Alpine apk
    if find_binary(&["apk"]).is_some() {
        for cand in [raw, canon_str.as_ref()] {
            if let Ok(out) = std::process::Command::new("apk").args(["info", "--who-owns", "-q", cand]).output()
                && out.status.success()
            {
                let pkg = String::from_utf8_lossy(&out.stdout).trim().to_string();
                if !pkg.is_empty() {
                    return InstallMethod::Apk(pkg);
                }
            }
        }
    }

    // 7. 其余均为独立静态二进制 / 手动直装二进制
    InstallMethod::StaticBinary(PathBuf::from(raw))
}

/// 将临时文件原子/覆盖替换到目标路径（若无直接写权限则自动使用 sudo -n mv，绝不留备份文件）
async fn replace_binary_in_place(src: &Path, dst: &Path) -> Result<(), String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(src, std::fs::Permissions::from_mode(0o755));
    }
    if let Some(parent) = dst.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::remove_file(dst);
    if std::fs::copy(src, dst).is_ok() {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(dst, std::fs::Permissions::from_mode(0o755));
        }
        return Ok(());
    }
    let src_s = src.to_string_lossy().into_owned();
    let dst_s = dst.to_string_lossy().into_owned();
    run_pkg_cmd("install", &["-m", "755", &src_s, &dst_s]).await
}

fn extract_semver_str(text: &str) -> Option<String> {
    for token in text.split(|c: char| c.is_whitespace() || c == ',' || c == ';' || c == '(' || c == ')') {
        let cleaned = token.trim_start_matches(|c: char| !c.is_ascii_digit());
        let parts: Vec<&str> = cleaned.split('.').collect();
        if parts.len() >= 2
            && parts[0].chars().all(|c| c.is_ascii_digit())
            && !parts[0].is_empty()
            && parts[1].chars().all(|c| c.is_ascii_digit())
            && !parts[1].is_empty()
        {
            let patch = parts
                .get(2)
                .map(|p| p.chars().take_while(|c| c.is_ascii_digit()).collect::<String>())
                .filter(|p| !p.is_empty());
            return Some(match patch {
                Some(p) => format!("{}.{}.{}", parts[0], parts[1], p),
                None => format!("{}.{}", parts[0], parts[1]),
            });
        }
    }
    None
}

pub fn parse_semver_tuple(v: &str) -> (u64, u64, u64) {
    let clean = extract_semver_str(v).unwrap_or_default();
    let mut it = clean.split('.');
    let a = it.next().and_then(|x| x.parse().ok()).unwrap_or(0);
    let b = it.next().and_then(|x| x.parse().ok()).unwrap_or(0);
    let c = it.next().and_then(|x| x.parse().ok()).unwrap_or(0);
    (a, b, c)
}

pub async fn detect_binary_version(bin: &str) -> Option<String> {
    let out = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        Command::new(bin).arg("--version").output(),
    )
    .await
    .ok()?
    .ok()?;
    let combined = format!(
        "{}
{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    extract_semver_str(&combined)
}

pub(crate) fn state_root() -> PathBuf {
    let base = std::env::var("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("/tmp"));
    base.join(".config").join("korafs-downloaders")
}

fn extract_port(url: &str, default_port: u16) -> u16 {
    reqwest::Url::parse(url.trim())
        .ok()
        .and_then(|u| u.port_or_known_default())
        .unwrap_or(default_port)
}

fn is_loopback_url(url: &str) -> bool {
    let u = url.trim().to_ascii_lowercase();
    u.is_empty()
        || u.contains("://127.0.0.1")
        || u.contains("://localhost")
        || u.contains("://[::1]")
}

async fn tcp_reachable(host_port: &str) -> bool {
    tokio::time::timeout(
        std::time::Duration::from_millis(250),
        tokio::net::TcpStream::connect(host_port),
    )
    .await
    .map(|r| r.is_ok())
    .unwrap_or(false)
}

/// 精确探测本机端口是否真的运行着 qBittorrent WebUI（避免将占用 8080 的其他 Web 服务误判为 qBittorrent）
async fn is_qb_http_service(base_url: &str) -> bool {
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_millis(600))
        .build()
        .unwrap_or_default();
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
pub async fn inspect_statuses(
    cfg: &DownloadersConfig,
    root_dir: &str,
) -> Vec<DownloaderRuntimeStatus> {
    let root = root_dir.to_string();

    // 1. qBittorrent (并发探测，不触发耗时的包管理器归属查询)
    let qb_cfg = cfg.qbittorrent.clone();
    let qb_root = root.clone();
    let qb_fut = async move {
        let qb_bin = tokio::task::spawn_blocking(|| detect_engine_binary("qb")).await.ok().flatten();
        let qb_bin_ver = match qb_bin.as_deref() { Some(b) => detect_binary_version(b).await, None => None };
        let qb_save = if qb_cfg.save_path.trim().is_empty() { qb_root } else { qb_cfg.save_path.trim().to_string() };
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
        let qb_port = extract_port(&qb_cfg.url, 8081);
        let qb_running = if qb_conn {
            true
        } else {
            let qb_u = format!("http://127.0.0.1:{}", qb_port);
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
    };

    // 2. aria2
    let a2_cfg = cfg.aria2.clone();
    let a2_root = root.clone();
    let a2_fut = async move {
        let a2_bin = tokio::task::spawn_blocking(|| detect_engine_binary("aria2")).await.ok().flatten();
        let a2_bin_ver = match a2_bin.as_deref() { Some(b) => detect_binary_version(b).await, None => None };
        let a2_save = if a2_cfg.save_path.trim().is_empty() { a2_root } else { a2_cfg.save_path.trim().to_string() };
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
        let a2_port = extract_port(&a2_cfg.rpc_url, 6800);
        let a2_running = if a2_conn {
            true
        } else {
            let a2_addr = format!("127.0.0.1:{}", a2_port);
            let (p1, p2) = tokio::join!(
                tcp_reachable(&a2_addr),
                tcp_reachable("127.0.0.1:6800"),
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
    };

    // 3. Transmission
    let tr_cfg = cfg.transmission.clone();
    let tr_root = root.clone();
    let tr_fut = async move {
        let tr_bin = tokio::task::spawn_blocking(|| detect_engine_binary("transmission")).await.ok().flatten();
        let tr_bin_ver = match tr_bin.as_deref() { Some(b) => detect_binary_version(b).await, None => None };
        let tr_save = if tr_cfg.save_path.trim().is_empty() { tr_root } else { tr_cfg.save_path.trim().to_string() };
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
        let tr_port = extract_port(&tr_cfg.rpc_url, 9091);
        let tr_running = if tr_conn {
            true
        } else {
            let tr_addr = format!("127.0.0.1:{}", tr_port);
            let (p1, p2) = tokio::join!(
                tcp_reachable(&tr_addr),
                tcp_reachable("127.0.0.1:9091"),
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
    };

    // 4. 迅雷
    let xl_cfg = cfg.xunlei.clone();
    let xl_root = root;
    let xl_fut = async move {
        let xl_bin = tokio::task::spawn_blocking(find_xunlei_binary).await.ok().flatten();
        let xl_bin_ver = match xl_bin.as_deref() { Some(b) => detect_binary_version(b).await, None => None };
        let xl_save = if xl_cfg.save_path.trim().is_empty() { xl_root } else { xl_cfg.save_path.trim().to_string() };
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
        let xl_port = extract_port(&xl_cfg.url, 2345);
        let xl_running = if xl_conn {
            true
        } else {
            let xl_addr = format!("127.0.0.1:{}", xl_port);
            let (p1, p2) = tokio::join!(
                tcp_reachable(&xl_addr),
                tcp_reachable("127.0.0.1:2345"),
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
    };

    let (qb_st, a2_st, tr_st, xl_st) = tokio::join!(qb_fut, a2_fut, tr_fut, xl_fut);
    vec![qb_st, a2_st, tr_st, xl_st]
}

/// 勾选并应用下载器后自动生成本机回环 + 原生双栈 + 托管根目录配置，并在已安装时自动拉起守护进程
pub async fn auto_provision_enabled(
    cfg: &mut DownloadersConfig,
    root_dir: &str,
) -> Vec<ProvisionResult> {
    let mut results = Vec::new();
    let _ = std::fs::create_dir_all(root_dir);
    let base_dir = state_root();
    let _ = std::fs::create_dir_all(&base_dir);

    // 1. qBittorrent
    if cfg.qbittorrent.enabled {
        cfg.qbittorrent.auto_trackers = true;
        if cfg.qbittorrent.save_path.trim().is_empty() {
            cfg.qbittorrent.save_path = root_dir.to_string();
        }
        if cfg.qbittorrent.url.trim().is_empty() {
            cfg.qbittorrent.url = "http://127.0.0.1:8081".into();
        }
        if cfg.qbittorrent.url == "http://127.0.0.1:8081"
            && !is_qb_http_service("http://127.0.0.1:8081").await
            && is_qb_http_service("http://127.0.0.1:8080").await
        {
            cfg.qbittorrent.url = "http://127.0.0.1:8080".into();
        }
        let qb_port = extract_port(&cfg.qbittorrent.url, 8081);
        let qb_addr = format!("127.0.0.1:{}", qb_port);
        let qb_bin = detect_engine_binary("qb");
        let qb_port_up = is_qb_http_service(&format!("http://{}", qb_addr)).await
            || is_qb_http_service("http://127.0.0.1:8080").await
            || is_qb_http_service("http://127.0.0.1:8081").await;
        if qb_bin.is_none() && qb_port_up {
            results.push(ProvisionResult {
                engine: "qb".into(),
                ok: true,
                installed: true,
                started: true,
                message: "qBittorrent 已就绪".into(),
            });
        } else if let Some(bin) = qb_bin {
            let prof_dir = base_dir.join("qb");
            let conf_dir = prof_dir.join("qBittorrent").join("config");
            let _ = std::fs::create_dir_all(&conf_dir);
            let conf_file = conf_dir.join("qBittorrent.conf");
            if !conf_file.exists() {
                let conf = format!(
                    "[LegalNotice]\nAccepted=true\n\n\
                     [BitTorrent]\n\
                     Session\\DefaultSavePath={}\n\
                     Session\\DHTEnabled=true\n\
                     Session\\PeXEnabled=true\n\
                     Session\\LSDEnabled=true\n\
                     Session\\InterfaceAddress=\n\n\
                     [Preferences]\n\
                     Downloads\\SavePath={}\n\
                     WebUI\\Address=127.0.0.1\n\
                     WebUI\\Port={qb_port}\n\
                     WebUI\\LocalHostAuth=false\n\
                     WebUI\\CSRFProtection=false\n\
                     WebUI\\HostHeaderValidation=false\n",
                    cfg.qbittorrent.save_path, cfg.qbittorrent.save_path
                );
                let _ = std::fs::write(&conf_file, conf);
            }
            let already = is_qb_http_service(&format!("http://{}", qb_addr)).await;
            let started = if already {
                true
            } else {
                let spawned = Command::new(&bin)
                    .arg(format!("--profile={}", prof_dir.display()))
                    .arg(format!("--webui-port={}", qb_port))
                    .arg("-d")
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()
                    .is_ok();
                if spawned {
                    let qb_probe = crate::qb::QbEngine::new(cfg.qbittorrent.clone());
                    let mut ready = false;
                    for _ in 0..30 {
                        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                        if qb_probe.test_connection().await.is_ok() {
                            ready = true;
                            break;
                        }
                    }
                    ready
                } else {
                    false
                }
            };
            results.push(ProvisionResult {
                engine: "qb".into(),
                ok: started,
                installed: true,
                started,
                message: if started {
                    format!("qBittorrent 已就绪 (127.0.0.1:{})", qb_port)
                } else {
                    "qBittorrent 配置已生成，但启动失败".into()
                },
            });
        } else {
            results.push(ProvisionResult {
                engine: "qb".into(),
                ok: false,
                installed: false,
                started: false,
                message: "未检测到 qbittorrent-nox，请执行 apt install -y qbittorrent-nox 后重新应用".into(),
            });
        }
    }

    // 2. aria2
    if cfg.aria2.enabled {
        cfg.aria2.auto_trackers = true;
        if cfg.aria2.save_path.trim().is_empty() {
            cfg.aria2.save_path = root_dir.to_string();
        }
        if cfg.aria2.rpc_url.trim().is_empty() {
            cfg.aria2.rpc_url = "http://127.0.0.1:6800/jsonrpc".into();
        }
        let a2_port = extract_port(&cfg.aria2.rpc_url, 6800);
        let a2_addr = format!("127.0.0.1:{}", a2_port);
        if cfg.aria2.secret.trim().is_empty() && is_loopback_url(&cfg.aria2.rpc_url) && !tcp_reachable(&a2_addr).await {
            cfg.aria2.secret = generate_secret(16);
        }
        let a2_bin = detect_engine_binary("aria2");
        if let Some(bin) = a2_bin {
            let conf_file = base_dir.join("aria2.conf");
            let session_file = base_dir.join("aria2.session");
            if !session_file.exists() {
                let _ = std::fs::write(&session_file, "");
            }
            let conf = format!(
                "dir={}\n\
                 enable-rpc=true\n\
                 rpc-listen-all=false\n\
                 rpc-listen-port={a2_port}\n\
                 rpc-secret={}\n\
                 disable-ipv6=false\n\
                 enable-dht=true\n\
                 enable-dht6=true\n\
                 bt-enable-lpd=true\n\
                 enable-peer-exchange=true\n\
                 async-dns=true\n\
                 file-allocation=none\n\
                 continue=true\n\
                 max-concurrent-downloads=8\n\
                 max-connection-per-server=4\n\
                 split=4\n\
                 input-file={}\n\
                 save-session={}\n\
                 save-session-interval=30\n",
                cfg.aria2.save_path,
                cfg.aria2.secret,
                session_file.display(),
                session_file.display()
            );
            let _ = std::fs::write(&conf_file, conf);
            let already = tcp_reachable(&a2_addr).await;
            let started = if already {
                true
            } else {
                let spawned = Command::new(&bin)
                    .arg(format!("--conf-path={}", conf_file.display()))
                    .arg("-D")
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()
                    .is_ok();
                if spawned {
                    let a2_probe = crate::aria2::Aria2Engine::new(cfg.aria2.clone());
                    let mut ready = false;
                    for _ in 0..25 {
                        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                        if a2_probe.test_connection().await.is_ok() {
                            ready = true;
                            break;
                        }
                    }
                    ready
                } else {
                    false
                }
            };
            results.push(ProvisionResult {
                engine: "aria2".into(),
                ok: started,
                installed: true,
                started,
                message: if started {
                    "aria2 已就绪".into()
                } else {
                    "aria2 配置已生成，但启动失败".into()
                },
            });
        } else {
            results.push(ProvisionResult {
                engine: "aria2".into(),
                ok: false,
                installed: false,
                started: false,
                message: "未检测到 aria2c，请执行 apt install -y aria2 后重新应用".into(),
            });
        }
    }

    // 3. Transmission
    if cfg.transmission.enabled {
        cfg.transmission.auto_trackers = true;
        if cfg.transmission.save_path.trim().is_empty() {
            cfg.transmission.save_path = root_dir.to_string();
        }
        if cfg.transmission.rpc_url.trim().is_empty() {
            cfg.transmission.rpc_url = "http://127.0.0.1:9091/transmission/rpc".into();
        }
        let tr_bin = detect_engine_binary("transmission");
        if let Some(bin) = tr_bin {
            let tr_dir = base_dir.join("transmission");
            let _ = std::fs::create_dir_all(&tr_dir);
            let settings_file = tr_dir.join("settings.json");
            let settings = serde_json::json!({
                "download-dir": cfg.transmission.save_path,
                "incomplete-dir-enabled": false,
                "rpc-enabled": true,
                "rpc-bind-address": "127.0.0.1",
                "rpc-port": 9091,
                "rpc-url": "/transmission/",
                "rpc-authentication-required": !cfg.transmission.username.trim().is_empty(),
                "rpc-username": cfg.transmission.username.trim(),
                "rpc-password": cfg.transmission.password,
                "rpc-whitelist-enabled": false,
                "rpc-host-whitelist-enabled": false,
                "bind-address-ipv4": "0.0.0.0",
                "bind-address-ipv6": "::",
                "dht-enabled": true,
                "pex-enabled": true,
                "lpd-enabled": true,
                "utp-enabled": true
            });
            if !tcp_reachable("127.0.0.1:9091").await {
                let _ = std::fs::write(
                    &settings_file,
                    serde_json::to_string_pretty(&settings).unwrap_or_default(),
                );
            }
            let already = tcp_reachable("127.0.0.1:9091").await;
            let started = if already {
                true
            } else {
                let spawned = Command::new(&bin)
                    .arg("-g")
                    .arg(&tr_dir)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()
                    .is_ok();
                if spawned {
                    let tr_probe = crate::transmission::TransmissionClient::new(cfg.transmission.clone());
                    let mut ready = false;
                    for _ in 0..30 {
                        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                        if tr_probe.test_connection().await.is_ok() {
                            ready = true;
                            break;
                        }
                    }
                    ready
                } else {
                    false
                }
            };
            results.push(ProvisionResult {
                engine: "transmission".into(),
                ok: started,
                installed: true,
                started,
                message: if started {
                    "Transmission 已就绪".into()
                } else {
                    "Transmission 配置已生成，但启动失败".into()
                },
            });
        } else if tcp_reachable("127.0.0.1:9091").await {
            results.push(ProvisionResult {
                engine: "transmission".into(),
                ok: true,
                installed: true,
                started: true,
                message: "Transmission 已就绪".into(),
            });
        } else {
            results.push(ProvisionResult {
                engine: "transmission".into(),
                ok: false,
                installed: false,
                started: false,
                message: "未检测到 transmission-daemon，请执行 apt install -y transmission-daemon 后重新应用".into(),
            });
        }
    }

    // 4. Native Xunlei (无 Docker 本机直装)
    if cfg.xunlei.enabled {
        if cfg.xunlei.save_path.trim().is_empty() {
            cfg.xunlei.save_path = root_dir.to_string();
        }
        if cfg.xunlei.url.trim().is_empty() {
            cfg.xunlei.url = "http://127.0.0.1:2345".into();
        }
        let xl_port = extract_port(&cfg.xunlei.url, 2345);
        let xl_addr = format!("127.0.0.1:{}", xl_port);
        let xl_bin = find_xunlei_binary();
        if let Some(bin) = xl_bin {
            let xl_data = base_dir.join("xunlei");
            let _ = std::fs::create_dir_all(&xl_data);
            let _ = std::fs::create_dir_all(&cfg.xunlei.save_path);
            let already = tcp_reachable(&xl_addr).await;
            let xl_port_str = xl_port.to_string();
            let xl_data_str = xl_data.to_string_lossy().into_owned();
            let xl_log_path = xl_data.join("xlp.log");
            let mut started = already;
            let mut fail_detail = String::new();
            if !started {
                let is_root = std::process::Command::new("id")
                    .arg("-u")
                    .output()
                    .ok()
                    .map(|o| String::from_utf8_lossy(&o.stdout).trim() == "0")
                    .unwrap_or(false);
                let has_nopass_sudo = !is_root
                    && std::process::Command::new("sudo")
                        .args(["-n", "true"])
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .status()
                        .map(|s| s.success())
                        .unwrap_or(false);

                // 确保二进制具备可执行权限
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let _ = std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755));
                }

                // 预先初始化非群晖 Linux 所需的 DSM 兼容目录结构与设备身份（设备名设为 KoraFS）
                let dsm_ready = ensure_xunlei_dsm_env(is_root, has_nopass_sudo).await;

                let xl_args = [
                    "--dashboard_ip", "127.0.0.1",
                    "--dashboard_port", &xl_port_str,
                    "--dir_download", &cfg.xunlei.save_path,
                    "--dir_data", &xl_data_str,
                    "--chroot", "/",
                    "--prevent_update",
                ];

                // 若当前用户已对 DSM 兼容目录具备写权限则直接启动，避免 sudo 下文件属主错位；否则自动走免密 sudo
                let mut cmd = if is_root || dsm_ready {
                    let mut c = Command::new(&bin);
                    c.args(xl_args);
                    c
                } else if has_nopass_sudo {
                    let mut c = Command::new("sudo");
                    c.arg("-n").arg(&bin).args(xl_args);
                    c
                } else {
                    let mut c = Command::new(&bin);
                    c.args(xl_args);
                    c
                };

                let log_stdout = std::fs::File::create(&xl_log_path)
                    .map(Stdio::from)
                    .unwrap_or_else(|_| Stdio::null());
                let log_stderr = std::fs::OpenOptions::new()
                    .append(true)
                    .open(&xl_log_path)
                    .map(Stdio::from)
                    .unwrap_or_else(|_| Stdio::null());

                cmd.env("XL_DASHBOARD_IP", "127.0.0.1")
                    .env("XL_DASHBOARD_PORT", &xl_port_str)
                    .env("XL_DIR_DOWNLOAD", &cfg.xunlei.save_path)
                    .env("XL_DIR_DATA", &xl_data)
                    .env("XL_CHROOT", "/")
                    .env("XL_PREVENT_UPDATE", "true")
                    .env("XL_MODEL", "KoraFS")
                    .stdin(Stdio::null())
                    .stdout(log_stdout)
                    .stderr(log_stderr);

                match cmd.spawn() {
                    Ok(mut child) => {
                        // xlp -> launcher -> pan-cli 全链冷启动约需 8~14 秒，最长等待 20 秒并确认非 502
                        let probe_client = reqwest::Client::builder()
                            .timeout(std::time::Duration::from_millis(800))
                            .build()
                            .unwrap_or_default();
                        let probe_url = format!(
                            "http://127.0.0.1:{}/webman/3rdparty/pan-xunlei-com/index.cgi/device/now",
                            xl_port
                        );
                        let mut tcp_seen_ticks = 0u32;
                        for _ in 0..125 {
                            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                            if tcp_reachable(&xl_addr).await {
                                tcp_seen_ticks += 1;
                                let http_ready = probe_client
                                    .get(&probe_url)
                                    .send()
                                    .await
                                    .map(|r| r.status().as_u16() != 502 && r.status().as_u16() != 503)
                                    .unwrap_or(false);
                                if http_ready || tcp_seen_ticks >= 40 {
                                    started = true;
                                    break;
                                }
                            }
                            if let Ok(Some(exit_st)) = child.try_wait() {
                                fail_detail = read_xlp_error_summary(&xl_log_path, exit_st.code());
                                break;
                            }
                        }
                        if !started && fail_detail.is_empty() {
                            fail_detail = read_xlp_error_summary(&xl_log_path, None);
                        }
                    }
                    Err(e) => {
                        fail_detail = format!("无法拉起进程: {}", e);
                    }
                }
            }
            results.push(ProvisionResult {
                engine: "xunlei".into(),
                ok: started,
                installed: true,
                started,
                message: if started {
                    "迅雷已就绪".into()
                } else if fail_detail.contains("permission denied")
                    || fail_detail.contains("operation not permitted")
                {
                    format!(
                        "迅雷需要初始化 /usr/syno、/etc/synoinfo.conf 与 /var/packages 目录，请以 root 运行或配置免密 sudo（{}）",
                        fail_detail
                    )
                } else if !fail_detail.is_empty() {
                    format!("迅雷启动失败：{}", fail_detail)
                } else {
                    "迅雷启动超时（25 秒内未就绪），请查看 xlp.log".into()
                },
            });
        } else if tcp_reachable(&xl_addr).await {
            results.push(ProvisionResult {
                engine: "xunlei".into(),
                ok: true,
                installed: true,
                started: true,
                message: "迅雷已就绪".into(),
            });
        } else {
            results.push(ProvisionResult {
                engine: "xunlei".into(),
                ok: false,
                installed: false,
                started: false,
                message: "未检测到迅雷服务或可执行文件，安装启动失败".into(),
            });
        }
    }

    results
}

/// 查询指定包管理器的实际可安装候选版本
async fn query_pkg_candidate_for_method(method: &InstallMethod) -> Option<String> {
    match method {
        InstallMethod::Apt(pkg) => {
            let out = tokio::time::timeout(
                std::time::Duration::from_secs(4),
                Command::new("apt-cache").args(["policy", pkg]).output(),
            ).await.ok()?.ok()?;
            if out.status.success() {
                for line in String::from_utf8_lossy(&out.stdout).lines() {
                    let t = line.trim();
                    if let Some(rest) = t.strip_prefix("Candidate:").or_else(|| t.strip_prefix("候选版本：")) {
                        let val = rest.trim();
                        if !val.is_empty() && val != "(none)" && val != "(无)" {
                            let no_epoch = val.split_once(':').map(|(_, r)| r).unwrap_or(val);
                            if let Some(sv) = extract_semver_str(no_epoch) {
                                return Some(sv);
                            }
                        }
                    }
                }
            }
            None
        }
        InstallMethod::Dnf(pkg) => {
            let out = tokio::time::timeout(
                std::time::Duration::from_secs(6),
                Command::new("dnf").args(["-q", "list", "--available", pkg]).output(),
            ).await.ok()?.ok()?;
            if out.status.success() {
                for line in String::from_utf8_lossy(&out.stdout).lines() {
                    if line.starts_with(pkg.as_str())
                        && let Some(ver_col) = line.split_whitespace().nth(1)
                    {
                        let no_epoch = ver_col.split_once(':').map(|(_, r)| r).unwrap_or(ver_col);
                        if let Some(sv) = extract_semver_str(no_epoch) {
                            return Some(sv);
                        }
                    }
                }
            }
            None
        }
        InstallMethod::Pacman(pkg) => {
            let out = tokio::time::timeout(
                std::time::Duration::from_secs(5),
                Command::new("pacman").args(["-Si", pkg]).output(),
            ).await.ok()?.ok()?;
            if out.status.success() {
                for line in String::from_utf8_lossy(&out.stdout).lines() {
                    if line.trim_start().starts_with("Version")
                        && let Some((_, v)) = line.split_once(':')
                    {
                        let no_epoch = v.trim().split_once(':').map(|(_, r)| r).unwrap_or(v.trim());
                        if let Some(sv) = extract_semver_str(no_epoch) {
                            return Some(sv);
                        }
                    }
                }
            }
            None
        }
        InstallMethod::Snap(name) => {
            let out = tokio::time::timeout(
                std::time::Duration::from_secs(6),
                Command::new("snap").args(["info", name]).output(),
            ).await.ok()?.ok()?;
            if out.status.success() {
                for line in String::from_utf8_lossy(&out.stdout).lines() {
                    if line.contains("latest/stable:")
                        && let Some(sv) = extract_semver_str(line)
                    {
                        return Some(sv);
                    }
                }
            }
            None
        }
        _ => None,
    }
}

async fn query_github_latest_release(client: &reqwest::Client, repo: &str) -> (Option<String>, String) {
    let latest_page = format!("https://github.com/{}/releases/latest", repo);
    let mut html_url = latest_page.clone();
    let mut latest = None;

    // 优先通过 GitHub /releases/latest 302 重定向解析最新 tag（完全不受 api.github.com 60次/小时限流影响）
    let no_redir = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(6))
        .redirect(reqwest::redirect::Policy::none())
        .user_agent("KoraFS-Updater/1.0")
        .build()
        .ok();
    if let Some(nc) = no_redir
        && let Ok(resp) = nc.head(&latest_page).send().await
        && let Some(loc) = resp.headers().get(reqwest::header::LOCATION).and_then(|v| v.to_str().ok())
        && let Some((_, tag_part)) = loc.rsplit_once("/releases/tag/")
    {
        let tag = tag_part.split(['?', '#']).next().unwrap_or(tag_part).trim();
        if !tag.is_empty() {
            latest = extract_semver_str(tag).or_else(|| Some(tag.trim_start_matches('v').to_string()));
            html_url = loc.to_string();
            return (latest, html_url);
        }
    }

    // 兜底使用 GitHub REST API
    let api_url = format!("https://api.github.com/repos/{}/releases/latest", repo);
    if let Ok(resp) = client
        .get(&api_url)
        .header("Accept", "application/vnd.github+json")
        .send()
        .await
        && resp.status().is_success()
        && let Ok(v) = resp.json::<serde_json::Value>().await
    {
        if let Some(tag) = v["tag_name"].as_str() {
            latest = extract_semver_str(tag).or_else(|| Some(tag.trim_start_matches('v').to_string()));
        }
        if let Some(u) = v["html_url"].as_str() {
            html_url = u.to_string();
        }
    }
    (latest, html_url)
}

/// 并发检查 4 个下载器的实际可更新版本（按各自实际安装方式：apt/dnf/pacman/snap/flatpak 查对应软件源，静态直装版查对应静态发行源）
pub async fn fetch_latest_versions(
    cfg: &DownloadersConfig,
    root_dir: &str,
) -> Vec<DownloaderVersionInfo> {
    let statuses = inspect_statuses(cfg, root_dir).await;
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(6))
        .user_agent("KoraFS-Updater/1.0")
        .build()
        .unwrap_or_default();

    let repos = [
        ("qb", "userdocs/qbittorrent-nox-static"),
        ("aria2", "abcfy2/aria2-static-build"),
        ("transmission", "transmission/transmission"),
        ("xunlei", "cnk3x/xunlei"),
    ];

    let mut set = tokio::task::JoinSet::new();
    for (idx, (eng, repo)) in repos.into_iter().enumerate() {
        let c = client.clone();
        let st = statuses.iter().find(|s| s.engine == eng).cloned();
        set.spawn(async move {
            let installed = st.as_ref().and_then(|s| s.installed_version.clone());
            let bin_path = st.as_ref().and_then(|s| s.binary_path.as_deref());
            let running = st.as_ref().map(|s| s.running || s.connected).unwrap_or(false);
            let method = detect_install_method(bin_path, running);
            let default_url = format!("https://github.com/{}/releases/latest", repo);

            let (latest, html_url, can_auto_update) = match &method {
                InstallMethod::Apt(_)
                | InstallMethod::Dnf(_)
                | InstallMethod::Pacman(_)
                | InstallMethod::Snap(_) => {
                    let cand = query_pkg_candidate_for_method(&method).await;
                    (cand, default_url, true)
                }
                InstallMethod::Apk(_) | InstallMethod::Flatpak(_) => (None, default_url, false),
                InstallMethod::StaticBinary(_) => match eng {
                    "qb" | "aria2" | "xunlei" => {
                        let (lat, u) = query_github_latest_release(&c, repo).await;
                        (lat, u, true)
                    }
                    _ => (None, default_url, false),
                },
                InstallMethod::NotInstalled => {
                    let (lat, u) = query_github_latest_release(&c, repo).await;
                    (lat, u, false)
                }
                _ => (None, default_url, false),
            };

            let has_update = if can_auto_update {
                match (&installed, &latest) {
                    (Some(cur), Some(lat)) => parse_semver_tuple(lat) > parse_semver_tuple(cur),
                    _ => false,
                }
            } else {
                false
            };

            (idx, DownloaderVersionInfo {
                engine: eng.to_string(),
                installed_version: installed,
                latest_version: latest,
                has_update,
                release_url: html_url,
            })
        });
    }
    let mut collected = Vec::with_capacity(4);
    while let Some(Ok(item)) = set.join_next().await {
        collected.push(item);
    }
    collected.sort_by_key(|(idx, _)| *idx);
    collected.into_iter().map(|(_, v)| v).collect()
}

async fn run_pkg_cmd(cmd: &str, args: &[&str]) -> Result<(), String> {
    let is_root = std::process::Command::new("id").arg("-u").output().ok().map(|o| String::from_utf8_lossy(&o.stdout).trim() == "0").unwrap_or(false);
    let mut c = if is_root {
        let mut inner = Command::new(cmd);
        inner.args(args);
        inner
    } else {
        let mut inner = Command::new("sudo");
        inner.arg("-n").arg(cmd).args(args);
        inner
    };
    let out = tokio::time::timeout(
        std::time::Duration::from_secs(120),
        c.env("DEBIAN_FRONTEND", "noninteractive").output(),
    )
    .await
    .map_err(|_| "包管理器执行超时".to_string())?
    .map_err(|e| format!("无法执行包管理器: {}", e))?;
    if out.status.success() {
        Ok(())
    } else {
        let err = String::from_utf8_lossy(&out.stderr);
        Err(err.lines().rev().take(3).collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>().join(" "))
    }
}


/// 在非群晖 Linux 上自动准备 xlp 所需的 DSM 兼容目录与 /etc/synoinfo.conf（设备名设为 KoraFS）
/// 返回 true 表示当前用户已对关键目录具备直接写权限
async fn ensure_xunlei_dsm_env(is_root: bool, has_nopass_sudo: bool) -> bool {
    let syno_mod = Path::new("/usr/syno/synoman/webman/modules");
    let pkg_base = Path::new("/var/packages/pan-xunlei-com/target");
    let syno_conf = Path::new("/etc/synoinfo.conf");
    let dsm_dirs = [
        syno_mod,
        Path::new("/var/packages/pan-xunlei-com/target/bin"),
        Path::new("/var/packages/pan-xunlei-com/target/var"),
        Path::new("/var/packages/pan-xunlei-com/target/ui"),
    ];

    let default_synoinfo = concat!(
        "unique=\"synology_geminilake_920+\"\n",
        "model=\"DS920+\"\n",
        "upnpmodelname=\"KoraFS\"\n",
        "company_title=\"KoraFS\"\n",
    );

    let sync_synoinfo_name = |path: &Path| {
        if let Ok(cur) = std::fs::read_to_string(path)
            && !cur.contains("upnpmodelname=\"KoraFS\"")
        {
            let updated = if cur.contains("upnpmodelname=") {
                cur.lines()
                    .map(|l| {
                        if l.trim_start().starts_with("upnpmodelname=") {
                            "upnpmodelname=\"KoraFS\""
                        } else {
                            l
                        }
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
                    + "\n"
            } else {
                format!("{}\nupnpmodelname=\"KoraFS\"\n", cur.trim_end())
            };
            let _ = std::fs::write(path, updated);
        }
    };

    // 先检查是否已可由当前用户直接写入（例如已预先 chown 给 korafs）
    let mut writable = syno_mod.exists() && pkg_base.exists() && syno_conf.exists();
    if writable {
        let probe = pkg_base.join(".korafs_write_probe");
        if std::fs::write(&probe, b"ok").is_ok() {
            let _ = std::fs::remove_file(&probe);
            // 若 /etc/synoinfo.conf 可写且未设置 KoraFS 设备名，顺手同步设备名
            sync_synoinfo_name(syno_conf);
            return true;
        }
        writable = false;
    }

    if is_root {
        for d in dsm_dirs {
            let _ = std::fs::create_dir_all(d);
        }
        if !syno_conf.exists() {
            let _ = std::fs::write(syno_conf, default_synoinfo);
        } else {
            sync_synoinfo_name(syno_conf);
        }
        return true;
    }

    if has_nopass_sudo {
        let uid = std::process::Command::new("id")
            .arg("-u")
            .output()
            .ok()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .unwrap_or_default();
        let gid = std::process::Command::new("id")
            .arg("-g")
            .output()
            .ok()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .unwrap_or_default();
        let owner = format!("{}:{}", uid, gid);
        let script = format!(
            concat!(
                "mkdir -p /usr/syno/synoman/webman/modules /var/packages/pan-xunlei-com/target/bin ",
                "/var/packages/pan-xunlei-com/target/var /var/packages/pan-xunlei-com/target/ui && ",
                "if [ ! -f /etc/synoinfo.conf ]; then ",
                "printf 'unique=\"synology_geminilake_920+\"\\nmodel=\"DS920+\"\\nupnpmodelname=\"KoraFS\"\\ncompany_title=\"KoraFS\"\\n' > /etc/synoinfo.conf; ",
                "elif ! grep -q 'upnpmodelname=\"KoraFS\"' /etc/synoinfo.conf; then ",
                "if grep -q '^upnpmodelname=' /etc/synoinfo.conf; then ",
                "sed -i 's/^upnpmodelname=.*/upnpmodelname=\"KoraFS\"/' /etc/synoinfo.conf; ",
                "else echo 'upnpmodelname=\"KoraFS\"' >> /etc/synoinfo.conf; fi; ",
                "fi && chown -R {owner} /usr/syno /var/packages /etc/synoinfo.conf"
            ),
            owner = owner
        );
        let ok = Command::new("sudo")
            .args(["-n", "sh", "-c", &script])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .await
            .map(|s| s.success())
            .unwrap_or(false);
        return ok;
    }

    writable
}

fn read_xlp_error_summary(log_path: &Path, exit_code: Option<i32>) -> String {
    let raw = std::fs::read_to_string(log_path).unwrap_or_default();
    let lines: Vec<&str> = raw
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    if let Some(last) = lines.last() {
        let snippet: String = last.chars().take(160).collect();
        return snippet;
    }
    if let Some(code) = exit_code {
        return format!("进程退出码 {}", code);
    }
    String::new()
}

/// 停止指定下载器的本机守护进程（卸载/升级前调用，防止旧二进制句柄残留）
pub async fn stop_engine_daemon(engine: &str) {
    let (procs, unit): (&[&str], Option<&str>) = match engine {
        "qb" => (&["qbittorrent-nox"], Some("qbittorrent-nox")),
        "aria2" => (&["aria2c"], Some("aria2c")),
        "transmission" => (&["transmission-daemon"], Some("transmission-daemon")),
        "xunlei" => (&["xlp", "xunlei"], Some("xunlei")),
        _ => return,
    };
    if let Some(u) = unit
        && find_binary(&["systemctl"]).is_some()
    {
        let _ = run_pkg_cmd("systemctl", &["stop", u]).await;
    }
    // Linux /proc/<pid>/comm 最多 15 字符（transmission-daemon 会被截断为 transmission-da）
    for pname in procs {
        let comm: String = pname.chars().take(15).collect();
        let _ = Command::new("pkill")
            .args(["-TERM", "-x", &comm])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .await;
    }
    tokio::time::sleep(std::time::Duration::from_millis(350)).await;
    for pname in procs {
        let comm: String = pname.chars().take(15).collect();
        let _ = Command::new("pkill")
            .args(["-KILL", "-x", &comm])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .await;
        let _ = run_pkg_cmd("pkill", &["-KILL", "-x", &comm]).await;
    }
}

/// 清理包管理器下载缓存与孤立依赖，确保升级与卸载零残留
async fn clean_pkg_cache() {
    if find_binary(&["apt-get"]).is_some() {
        let _ = run_pkg_cmd("apt-get", &["autoremove", "--purge", "-y"]).await;
        let _ = run_pkg_cmd("apt-get", &["clean"]).await;
    } else if find_binary(&["dnf"]).is_some() {
        let _ = run_pkg_cmd("dnf", &["autoremove", "-y"]).await;
        let _ = run_pkg_cmd("dnf", &["clean", "all"]).await;
    }
}

async fn upgrade_static_qb(dst_bin: &Path) -> Result<String, String> {
    let arch_prefix = match std::env::consts::ARCH {
        "x86_64" => "x86_64",
        "aarch64" => "aarch64",
        "arm" => "armv7",
        other => return Err(format!("暂不支持该架构自动更新静态版 qBittorrent: {}", other)),
    };
    let asset = format!("{}-qbittorrent-nox", arch_prefix);
    let direct = format!("https://github.com/userdocs/qbittorrent-nox-static/releases/latest/download/{}", asset);
    let urls = [direct.clone(), format!("https://ghfast.top/{}", direct), format!("https://gh-proxy.com/{}", direct)];
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(120))
        .user_agent("KoraFS-Updater/1.0")
        .build()
        .map_err(|e| e.to_string())?;
    let mut data: Option<Vec<u8>> = None;
    let mut last_err = String::new();
    for u in &urls {
        match client.get(u).send().await {
            Ok(r) if r.status().is_success() => match r.bytes().await {
                Ok(b) if b.len() > 1_000_000 => {
                    data = Some(b.to_vec());
                    break;
                }
                Ok(_) => last_err = "下载的静态二进制不完整".into(),
                Err(e) => last_err = e.to_string(),
            },
            Ok(r) => last_err = format!("HTTP {}", r.status()),
            Err(e) => last_err = e.to_string(),
        }
    }
    let bytes = data.ok_or_else(|| format!("下载静态版 qBittorrent ({}) 失败: {}", asset, last_err))?;
    let tmp_file = state_root().join("qb-static-upgrade.tmp");
    let _ = std::fs::create_dir_all(state_root());
    std::fs::write(&tmp_file, &bytes).map_err(|e| e.to_string())?;
    stop_engine_daemon("qb").await;
    let res = replace_binary_in_place(&tmp_file, dst_bin).await;
    let _ = std::fs::remove_file(&tmp_file);
    res?;
    let ver = detect_binary_version(&dst_bin.to_string_lossy()).await;
    Ok(format!(
        "qBittorrent 已更新{}",
        ver.map(|v| format!("至 v{}", v)).unwrap_or_default()
    ))
}

async fn upgrade_static_aria2(dst_bin: &Path) -> Result<String, String> {
    let arch_kw = match std::env::consts::ARCH {
        "x86_64" => "x86_64-linux-musl",
        "aarch64" => "aarch64-linux-musl",
        "arm" => "armv7-linux-musleabihf",
        other => return Err(format!("暂不支持该架构自动安装静态版 aria2: {}", other)),
    };
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(90))
        .user_agent("KoraFS-Updater/1.0")
        .build()
        .map_err(|e| e.to_string())?;
    let direct = format!(
        "https://github.com/abcfy2/aria2-static-build/releases/latest/download/aria2-{}_static.zip",
        arch_kw
    );
    let mut urls: Vec<String> = vec![
        direct.clone(),
        format!("https://ghfast.top/{}", direct),
        format!("https://gh-proxy.com/{}", direct),
    ];
    let mut asset_url = direct;
    if let Ok(resp) = client
        .get("https://api.github.com/repos/abcfy2/aria2-static-build/releases/latest")
        .header("Accept", "application/vnd.github+json")
        .send()
        .await
        && resp.status().is_success()
        && let Ok(rel) = resp.json::<serde_json::Value>().await
        && let Some(u) = rel["assets"]
            .as_array()
            .and_then(|arr| {
                arr.iter().find(|a| {
                    let n = a["name"].as_str().unwrap_or("").to_ascii_lowercase();
                    n.contains(arch_kw) && (n.ends_with(".zip") || n.ends_with(".tar.gz") || n.ends_with(".tar.bz2"))
                })
            })
            .and_then(|a| a["browser_download_url"].as_str())
    {
        asset_url = u.to_string();
        if !urls.contains(&asset_url) {
            urls.insert(0, asset_url.clone());
            urls.insert(1, format!("https://ghfast.top/{}", asset_url));
        }
    }
    let mut data: Option<Vec<u8>> = None;
    let mut last_err = String::new();
    for u in &urls {
        match client.get(u).send().await {
            Ok(r) if r.status().is_success() => match r.bytes().await {
                Ok(b) if b.len() > 200_000 => {
                    data = Some(b.to_vec());
                    break;
                }
                Ok(_) => last_err = "下载的 aria2 静态包不完整".into(),
                Err(e) => last_err = e.to_string(),
            },
            Ok(r) => last_err = format!("HTTP {}", r.status()),
            Err(e) => last_err = e.to_string(),
        }
    }
    let bytes = data.ok_or_else(|| format!("下载静态版 aria2 失败: {}", last_err))?;
    let tmp_dir = state_root().join("aria2-static-tmp");
    let _ = std::fs::remove_dir_all(&tmp_dir);
    std::fs::create_dir_all(&tmp_dir).map_err(|e| e.to_string())?;
    let is_zip = asset_url.ends_with(".zip");
    let archive = tmp_dir.join(if is_zip { "aria2.zip" } else if asset_url.ends_with(".tar.bz2") { "aria2.tar.bz2" } else { "aria2.tar.gz" });
    let extract_res: Result<(), String> = async {
        std::fs::write(&archive, &bytes).map_err(|e| e.to_string())?;
        let extracted = if is_zip {
            let mut ok = false;
            if let Ok(out) = Command::new("unzip")
                .args(["-o", "-q", &archive.to_string_lossy(), "-d", &tmp_dir.to_string_lossy()])
                .output()
                .await
            {
                ok = out.status.success();
            }
            if !ok
                && let Ok(out) = Command::new("python3")
                    .args(["-m", "zipfile", "-e", &archive.to_string_lossy(), &tmp_dir.to_string_lossy()])
                    .output()
                    .await
            {
                ok = out.status.success();
            }
            if !ok
                && let Ok(out) = Command::new("tar")
                    .args(["-xf", &archive.to_string_lossy(), "-C", &tmp_dir.to_string_lossy()])
                    .output()
                    .await
            {
                ok = out.status.success();
            }
            ok
        } else {
            Command::new("tar")
                .args(["-xf", &archive.to_string_lossy(), "-C", &tmp_dir.to_string_lossy()])
                .output()
                .await
                .map(|o| o.status.success())
                .unwrap_or(false)
        };
        if !extracted {
            return Err("解压 aria2 静态包失败".into());
        }
        fn find_aria2c(dir: &Path) -> Option<PathBuf> {
            for ent in std::fs::read_dir(dir).ok()?.flatten() {
                let p = ent.path();
                if p.is_dir() {
                    if let Some(f) = find_aria2c(&p) { return Some(f); }
                } else if p.is_file() && ent.file_name() == "aria2c" {
                    return Some(p);
                }
            }
            None
        }
        let src_bin = find_aria2c(&tmp_dir).ok_or("压缩包中未找到 aria2c 可执行文件")?;
        stop_engine_daemon("aria2").await;
        replace_binary_in_place(&src_bin, dst_bin).await
    }.await;
    let _ = std::fs::remove_dir_all(&tmp_dir);
    extract_res?;
    let ver = detect_binary_version(&dst_bin.to_string_lossy()).await;
    Ok(format!(
        "aria2 已更新{}",
        ver.map(|v| format!("至 v{}", v)).unwrap_or_default()
    ))
}

/// 宿主机原生安装或按实际安装方式原地升级指定下载器（支持 apt/dnf/pacman/apk/snap/flatpak/静态二进制，零残留）
pub async fn install_or_upgrade_binary(engine: &str, upgrade: bool) -> Result<String, String> {
    if engine == "xunlei" {
        let arch = match std::env::consts::ARCH {
            "x86_64" => "amd64",
            "aarch64" => "arm64",
            other => return Err(format!("暂不支持该架构自动安装迅雷: {}", other)),
        };
        let client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(60))
            .user_agent("KoraFS-Updater/1.0")
            .build()
            .map_err(|e| e.to_string())?;
        let direct_latest = format!("https://github.com/cnk3x/xunlei/releases/latest/download/xlp-{}.tar.gz", arch);
        let mut candidate_urls: Vec<String> = vec![
            direct_latest.clone(),
            format!("https://ghfast.top/{}", direct_latest),
            format!("https://gh-proxy.com/{}", direct_latest),
        ];
        if let Ok(resp) = client
            .get("https://api.github.com/repos/cnk3x/xunlei/releases/latest")
            .header("Accept", "application/vnd.github+json")
            .send()
            .await
            && resp.status().is_success()
            && let Ok(rel) = resp.json::<serde_json::Value>().await
            && let Some(assets) = rel["assets"].as_array()
            && let Some(target_asset) = assets.iter().find(|a| {
                let n = a["name"].as_str().unwrap_or("");
                matches_xunlei_asset_name(n, arch)
            })
            && let Some(u) = target_asset["browser_download_url"].as_str()
        {
            let us = u.to_string();
            if !candidate_urls.contains(&us) {
                candidate_urls.insert(0, us.clone());
                candidate_urls.insert(1, format!("https://ghfast.top/{}", us));
            }
        }
        let fallback = format!("https://github.com/cnk3x/xunlei/releases/download/v3.20.2/xlp-{}.tar.gz", arch);
        if !candidate_urls.contains(&fallback) {
            candidate_urls.push(fallback.clone());
            candidate_urls.push(format!("https://ghfast.top/{}", fallback));
            candidate_urls.push(format!("https://gh-proxy.com/{}", fallback));
        }

        let mut downloaded: Option<Vec<u8>> = None;
        let mut last_err = String::new();
        for url in &candidate_urls {
            match client.get(url).send().await {
                Ok(r) if r.status().is_success() => match r.bytes().await {
                    Ok(b) if b.len() > 100_000 => {
                        downloaded = Some(b.to_vec());
                        break;
                    }
                    Ok(_) => last_err = "下载的安装包内容不完整".into(),
                    Err(e) => last_err = e.to_string(),
                },
                Ok(r) => last_err = format!("HTTP {}", r.status()),
                Err(e) => last_err = e.to_string(),
            }
        }
        let bytes = downloaded.ok_or_else(|| format!("下载迅雷 (xlp-{}) 失败: {}", arch, last_err))?;

        let existing_bin = find_xunlei_binary().map(PathBuf::from);
        let dst_bin = if upgrade {
            existing_bin.unwrap_or_else(|| local_bin_dir().join("xlp"))
        } else {
            local_bin_dir().join("xlp")
        };
        let tmp_dir = state_root().join("xlp-install-tmp");
        let _ = std::fs::remove_dir_all(&tmp_dir);
        std::fs::create_dir_all(&tmp_dir).map_err(|e| e.to_string())?;
        let archive_path = tmp_dir.join("xlp.tar.gz");

        let extract_result: Result<PathBuf, String> = async {
            std::fs::write(&archive_path, &bytes).map_err(|e| e.to_string())?;
            let out = Command::new("tar")
                .arg("-xzf")
                .arg(&archive_path)
                .arg("-C")
                .arg(&tmp_dir)
                .output()
                .await
                .map_err(|e| format!("解压迅雷包失败: {}", e))?;
            if !out.status.success() {
                return Err("解压迅雷安装包失败".into());
            }
            fn find_bin_recursive(dir: &Path, arch: &str) -> Option<PathBuf> {
                let arch_bin = format!("xlp-{}", arch);
                for entry in std::fs::read_dir(dir).ok()?.flatten() {
                    let path = entry.path();
                    if path.is_dir() {
                        if let Some(found) = find_bin_recursive(&path, arch) {
                            return Some(found);
                        }
                    } else if path.is_file() {
                        let fname = entry.file_name().to_string_lossy().into_owned();
                        if fname == "xlp" || fname == "xunlei" || fname == arch_bin {
                            return Some(path);
                        }
                    }
                }
                None
            }
            let src_bin = find_bin_recursive(&tmp_dir, arch).ok_or("压缩包中未找到 xlp 可执行文件")?;
            if upgrade {
                stop_engine_daemon("xunlei").await;
            }
            replace_binary_in_place(&src_bin, &dst_bin).await?;
            Ok(dst_bin)
        }
        .await;

        let _ = std::fs::remove_dir_all(&tmp_dir);
        let dst_bin = extract_result?;
        let ver = detect_binary_version(&dst_bin.to_string_lossy()).await;
        return Ok(format!(
            "迅雷 (xlp) 已{}{} 至 {}",
            if upgrade { "更新" } else { "安装" },
            ver.map(|v| format!(" v{}", v)).unwrap_or_default(),
            dst_bin.display()
        ));
    }

    // 升级时先识别当前实际安装方式，按原方式精准原地更新
    if upgrade {
        let existing = detect_engine_binary(engine);
        let method = detect_install_method(existing.as_deref(), false);
        match method {
            InstallMethod::Apt(pkg) => {
                stop_engine_daemon(engine).await;
                let _ = run_pkg_cmd("apt-get", &["update", "-qq"]).await;
                run_pkg_cmd("apt-get", &["install", "--only-upgrade", "-y", &pkg]).await?;
                clean_pkg_cache().await;
                return Ok(format!("{} 已更新", pkg));
            }
            InstallMethod::Dnf(pkg) => {
                stop_engine_daemon(engine).await;
                run_pkg_cmd("dnf", &["upgrade", "-y", &pkg]).await?;
                clean_pkg_cache().await;
                return Ok(format!("{} 已更新", pkg));
            }
            InstallMethod::Pacman(pkg) => {
                stop_engine_daemon(engine).await;
                run_pkg_cmd("pacman", &["-Sy", "--noconfirm", &pkg]).await?;
                return Ok(format!("{} 已通过 pacman 更新完成", pkg));
            }
            InstallMethod::Apk(pkg) => {
                stop_engine_daemon(engine).await;
                run_pkg_cmd("apk", &["upgrade", "--no-cache", &pkg]).await?;
                return Ok(format!("{} 已通过 apk 更新完成", pkg));
            }
            InstallMethod::Snap(snap_name) => {
                stop_engine_daemon(engine).await;
                run_pkg_cmd("snap", &["refresh", &snap_name]).await?;
                return Ok(format!("{} 已通过 snap 刷新至最新版本", snap_name));
            }
            InstallMethod::Flatpak(app_id) => {
                stop_engine_daemon(engine).await;
                run_pkg_cmd("flatpak", &["update", "-y", &app_id]).await?;
                return Ok(format!("{} 已通过 flatpak 更新完成", app_id));
            }
            InstallMethod::StaticBinary(dst_path) => {
                return match engine {
                    "qb" => upgrade_static_qb(&dst_path).await,
                    "aria2" => upgrade_static_aria2(&dst_path).await,
                    "transmission" => Err("当前 Transmission 为独立手动编译/静态二进制，请使用原编译方式更新".into()),
                    _ => Err("未知下载器".into()),
                };
            }
            InstallMethod::ExternalService => {
                return Err("当前下载器为外部/容器实例，请通过对应容器或宿主机环境更新".into());
            }
            InstallMethod::NotInstalled => {}
        }
    }

    // qBittorrent / aria2 优先免 root 拉取 GitHub 最新静态发行版（始终为最新版本且不依赖 sudo/apt）
    let mut static_err: Option<String> = None;
    if !upgrade {
        if engine == "qb" {
            let dst = local_bin_dir().join("qbittorrent-nox");
            match upgrade_static_qb(&dst).await {
                Ok(msg) => return Ok(msg.replace("已更新", "已安装")),
                Err(e) => static_err = Some(e),
            }
        } else if engine == "aria2" {
            let dst = local_bin_dir().join("aria2c");
            match upgrade_static_aria2(&dst).await {
                Ok(msg) => return Ok(msg.replace("已更新", "已安装")),
                Err(e) => static_err = Some(e),
            }
        }
    }

    let pkg = match engine {
        "qb" => "qbittorrent-nox",
        "aria2" => "aria2",
        "transmission" => "transmission-daemon",
        _ => return Err("未知下载器".into()),
    };

    let is_root = std::process::Command::new("id")
        .arg("-u")
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim() == "0")
        .unwrap_or(false);
    let has_nopass_sudo = !is_root
        && std::process::Command::new("sudo")
            .args(["-n", "true"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false);

    if !is_root && !has_nopass_sudo {
        if let Some(se) = static_err {
            return Err(format!("静态发行版下载失败（{}），且当前非 root 无法回退系统包管理器", se));
        }
        return Err(format!(
            "当前非 root 且未配置免密 sudo，无法调用系统包管理器；请在终端执行 sudo apt install -y {}",
            pkg
        ));
    }

    if find_binary(&["apt-get"]).is_some() {
        let _ = run_pkg_cmd("apt-get", &["update", "-qq"]).await;
        run_pkg_cmd("apt-get", &["install", "-y", pkg]).await?;
        clean_pkg_cache().await;
        Ok(format!("{} 已安装", pkg))
    } else if find_binary(&["dnf"]).is_some() {
        run_pkg_cmd("dnf", &["install", "-y", pkg]).await?;
        clean_pkg_cache().await;
        Ok(format!("{} 已安装", pkg))
    } else if find_binary(&["pacman"]).is_some() {
        run_pkg_cmd("pacman", &["-Sy", "--noconfirm", pkg]).await?;
        Ok(format!("{} 已安装", pkg))
    } else if find_binary(&["apk"]).is_some() {
        run_pkg_cmd("apk", &["add", "--no-cache", pkg]).await?;
        Ok(format!("{} 已安装", pkg))
    } else {
        Err(format!("未检测到支持的系统包管理器，请手动安装 {}", pkg))
    }
}

/// 保存下载器配置时自动安装未安装的已勾选引擎，并对安装或启动失败的引擎自动回退 enabled=false
pub async fn apply_and_provision_enabled(
    cfg: &mut DownloadersConfig,
    root_dir: &str,
) -> Vec<ProvisionResult> {
    let mut pre_failed: Vec<ProvisionResult> = Vec::new();
    let targets = [
        ("qb", cfg.qbittorrent.enabled, extract_port(&cfg.qbittorrent.url, 8081)),
        ("aria2", cfg.aria2.enabled, extract_port(&cfg.aria2.rpc_url, 6800)),
        ("transmission", cfg.transmission.enabled, extract_port(&cfg.transmission.rpc_url, 9091)),
        ("xunlei", cfg.xunlei.enabled, extract_port(&cfg.xunlei.url, 2345)),
    ];

    for (engine, enabled, port) in targets {
        if !enabled {
            continue;
        }
        let has_bin = detect_engine_binary(engine).is_some();
        let port_up = if engine == "qb" {
            is_qb_http_service(&format!("http://127.0.0.1:{}", port)).await
                || is_qb_http_service("http://127.0.0.1:8080").await
                || is_qb_http_service("http://127.0.0.1:8081").await
        } else {
            tcp_reachable(&format!("127.0.0.1:{}", port)).await
        };
        if !has_bin
            && !port_up
            && let Err(err) = install_or_upgrade_binary(engine, false).await
        {
            match engine {
                "qb" => cfg.qbittorrent.enabled = false,
                "aria2" => cfg.aria2.enabled = false,
                "transmission" => cfg.transmission.enabled = false,
                "xunlei" => cfg.xunlei.enabled = false,
                _ => {}
            }
            pre_failed.push(ProvisionResult {
                engine: engine.into(),
                ok: false,
                installed: false,
                started: false,
                message: err,
            });
        }
    }

    let mut results = auto_provision_enabled(cfg, root_dir).await;
    // 启动/配置失败的引擎同样自动取消勾选，避免“安装失败但勾还在”
    for r in &results {
        if !r.ok {
            match r.engine.as_str() {
                "qb" => cfg.qbittorrent.enabled = false,
                "aria2" => cfg.aria2.enabled = false,
                "transmission" => cfg.transmission.enabled = false,
                "xunlei" => cfg.xunlei.enabled = false,
                _ => {}
            }
        }
    }
    results.extend(pre_failed);
    results
}

pub async fn install_and_enable_engine(
    cfg: &mut DownloadersConfig,
    root_dir: &str,
    engine: &str,
) -> ProvisionResult {
    let already_installed = match engine {
        "qb" => {
            let p = extract_port(&cfg.qbittorrent.url, 8081);
            detect_engine_binary("qb").is_some()
                || is_qb_http_service(&format!("http://127.0.0.1:{}", p)).await
                || is_qb_http_service("http://127.0.0.1:8080").await
                || is_qb_http_service("http://127.0.0.1:8081").await
        }
        "aria2" => {
            let p = extract_port(&cfg.aria2.rpc_url, 6800);
            detect_engine_binary("aria2").is_some()
                || tcp_reachable(&format!("127.0.0.1:{}", p)).await
                || tcp_reachable("127.0.0.1:6800").await
        }
        "transmission" => {
            let p = extract_port(&cfg.transmission.rpc_url, 9091);
            detect_engine_binary("transmission").is_some()
                || tcp_reachable(&format!("127.0.0.1:{}", p)).await
                || tcp_reachable("127.0.0.1:9091").await
        }
        "xunlei" => {
            let p = extract_port(&cfg.xunlei.url, 2345);
            find_xunlei_binary().is_some()
                || tcp_reachable(&format!("127.0.0.1:{}", p)).await
                || tcp_reachable("127.0.0.1:2345").await
        }
        _ => false,
    };

    let mut install_note = String::new();
    if !already_installed {
        match install_or_upgrade_binary(engine, false).await {
            Ok(msg) => install_note = format!("{}；", msg),
            Err(e) => {
                install_note = format!("自动安装未完成（{}），尝试连接本机已有服务；", e);
            }
        }
    }

    match engine {
        "qb" => cfg.qbittorrent.enabled = true,
        "aria2" => cfg.aria2.enabled = true,
        "transmission" => cfg.transmission.enabled = true,
        "xunlei" => cfg.xunlei.enabled = true,
        _ => {
            return ProvisionResult {
                engine: engine.to_string(),
                ok: false,
                installed: false,
                started: false,
                message: "未知下载器引擎".into(),
            };
        }
    }

    let mut res_list = auto_provision_enabled(cfg, root_dir).await;
    if let Some(mut r) = res_list.drain(..).find(|x| x.engine == engine) {
        if !install_note.is_empty() {
            r.message = format!("{}{}", install_note, r.message);
        }
        r
    } else {
        ProvisionResult {
            engine: engine.to_string(),
            ok: false,
            installed: already_installed,
            started: false,
            message: format!("{}未能完成自动配置", install_note),
        }
    }
}

/// 直接更新指定下载器到最新版本（原地升级、无旧备份残留）
pub async fn update_engine(
    cfg: &mut DownloadersConfig,
    root_dir: &str,
    engine: &str,
) -> UpdateEngineResult {
    let before = inspect_statuses(cfg, root_dir)
        .await
        .into_iter()
        .find(|s| s.engine == engine)
        .and_then(|s| s.installed_version);

    let is_upgrade = before.is_some();
    match install_or_upgrade_binary(engine, is_upgrade).await {
        Ok(msg) => {
            let _ = auto_provision_enabled(cfg, root_dir).await;
            let after = inspect_statuses(cfg, root_dir)
                .await
                .into_iter()
                .find(|s| s.engine == engine)
                .and_then(|s| s.installed_version);
            let upgraded = match (&before, &after) {
                (Some(b), Some(a)) => parse_semver_tuple(a) > parse_semver_tuple(b),
                (None, Some(_)) => true,
                _ => true,
            };
            if upgraded {
                UpdateEngineResult {
                    engine: engine.to_string(),
                    ok: true,
                    old_version: before,
                    new_version: after,
                    message: msg,
                }
            } else {
                let ver_s = after.clone().or_else(|| before.clone()).unwrap_or_default();
                UpdateEngineResult {
                    engine: engine.to_string(),
                    ok: false,
                    old_version: before,
                    new_version: after,
                    message: format!("当前软件源已是最新版本 (v{})，暂无更高版本可升级", ver_s),
                }
            }
        }
        Err(e) => UpdateEngineResult {
            engine: engine.to_string(),
            ok: false,
            old_version: before.clone(),
            new_version: before,
            message: format!("{}: {}", if is_upgrade { "更新失败" } else { "安装失败" }, e),
        },
    }
}

fn remove_path_if_exists(path: &Path, removed: &mut Vec<String>) {
    if !path.exists() && path.symlink_metadata().is_err() {
        return;
    }
    let ok = if path.is_dir() {
        std::fs::remove_dir_all(path).is_ok()
    } else {
        std::fs::remove_file(path).is_ok()
    };
    if ok {
        removed.push(path.display().to_string());
    }
}

/// 彻底卸载单个下载器：停止进程、清除二进制/系统包、删除配置/会话/日志/缓存（绝不删除用户存储目录中的文件）
pub async fn uninstall_engine_host_only(engine: &str) -> UninstallEngineResult {
    let mut removed = Vec::new();
    let base_dir = state_root();
    stop_engine_daemon(engine).await;

    let mut pkg_err: Option<String> = None;

    match engine {
        "qb" => {
            remove_path_if_exists(&base_dir.join("qb"), &mut removed);
            if detect_engine_binary("qb").is_some() {
                if find_binary(&["apt-get"]).is_some() {
                    if let Err(e) = run_pkg_cmd("apt-get", &["purge", "-y", "qbittorrent-nox"]).await {
                        pkg_err = Some(e);
                    } else {
                        removed.push("package:qbittorrent-nox".into());
                    }
                    clean_pkg_cache().await;
                } else if find_binary(&["dnf"]).is_some() {
                    if let Err(e) = run_pkg_cmd("dnf", &["remove", "-y", "qbittorrent-nox"]).await {
                        pkg_err = Some(e);
                    } else {
                        removed.push("package:qbittorrent-nox".into());
                    }
                    clean_pkg_cache().await;
                } else if find_binary(&["apk"]).is_some() {
                    if let Err(e) = run_pkg_cmd("apk", &["del", "--purge", "qbittorrent-nox"]).await {
                        pkg_err = Some(e);
                    } else {
                        removed.push("package:qbittorrent-nox".into());
                    }
                }
                remove_path_if_exists(Path::new("/usr/local/bin/qbittorrent-nox"), &mut removed);
            }
        }
        "aria2" => {
            for f in ["aria2.conf", "aria2.session", "aria2.log", "aria2.pid"] {
                remove_path_if_exists(&base_dir.join(f), &mut removed);
            }
            if detect_engine_binary("aria2").is_some() {
                if find_binary(&["apt-get"]).is_some() {
                    if let Err(e) = run_pkg_cmd("apt-get", &["purge", "-y", "aria2"]).await {
                        pkg_err = Some(e);
                    } else {
                        removed.push("package:aria2".into());
                    }
                    clean_pkg_cache().await;
                } else if find_binary(&["dnf"]).is_some() {
                    if let Err(e) = run_pkg_cmd("dnf", &["remove", "-y", "aria2"]).await {
                        pkg_err = Some(e);
                    } else {
                        removed.push("package:aria2".into());
                    }
                    clean_pkg_cache().await;
                } else if find_binary(&["apk"]).is_some() {
                    if let Err(e) = run_pkg_cmd("apk", &["del", "--purge", "aria2"]).await {
                        pkg_err = Some(e);
                    } else {
                        removed.push("package:aria2".into());
                    }
                }
                remove_path_if_exists(Path::new("/usr/local/bin/aria2c"), &mut removed);
            }
        }
        "transmission" => {
            remove_path_if_exists(&base_dir.join("transmission"), &mut removed);
            if detect_engine_binary("transmission").is_some() {
                if find_binary(&["apt-get"]).is_some() {
                    if let Err(e) = run_pkg_cmd("apt-get", &["purge", "-y", "transmission-daemon"]).await {
                        pkg_err = Some(e);
                    } else {
                        removed.push("package:transmission-daemon".into());
                    }
                    clean_pkg_cache().await;
                } else if find_binary(&["dnf"]).is_some() {
                    if let Err(e) = run_pkg_cmd("dnf", &["remove", "-y", "transmission-daemon"]).await {
                        pkg_err = Some(e);
                    } else {
                        removed.push("package:transmission-daemon".into());
                    }
                    clean_pkg_cache().await;
                } else if find_binary(&["apk"]).is_some() {
                    if let Err(e) = run_pkg_cmd("apk", &["del", "--purge", "transmission-daemon"]).await {
                        pkg_err = Some(e);
                    } else {
                        removed.push("package:transmission-daemon".into());
                    }
                }
                remove_path_if_exists(Path::new("/usr/local/bin/transmission-daemon"), &mut removed);
            }
        }
        "xunlei" => {
            remove_path_if_exists(&base_dir.join("xunlei"), &mut removed);
            remove_path_if_exists(&base_dir.join("xlp-install-tmp"), &mut removed);
            remove_path_if_exists(&local_bin_dir().join("xlp"), &mut removed);
            remove_path_if_exists(&local_bin_dir().join("xunlei"), &mut removed);
            remove_path_if_exists(Path::new("/usr/local/bin/xlp"), &mut removed);
            remove_path_if_exists(Path::new("/opt/xunlei"), &mut removed);
            // 若以 root/sudo 安装在系统目录，也尝试彻底清除
            if Path::new("/usr/local/bin/xlp").exists() {
                let _ = run_pkg_cmd("rm", &["-f", "/usr/local/bin/xlp"]).await;
                if !Path::new("/usr/local/bin/xlp").exists() {
                    removed.push("/usr/local/bin/xlp".into());
                }
            }
            if Path::new("/opt/xunlei").exists() {
                let _ = run_pkg_cmd("rm", &["-rf", "/opt/xunlei"]).await;
                if !Path::new("/opt/xunlei").exists() {
                    removed.push("/opt/xunlei".into());
                }
            }
        }
        _ => {
            return UninstallEngineResult {
                engine: engine.to_string(),
                ok: false,
                message: "未知下载器引擎".into(),
                removed_items: removed,
            };
        }
    }

    // 若状态目录已空则顺带移除，不留空文件夹
    if let Ok(mut rd) = std::fs::read_dir(&base_dir)
        && rd.next().is_none()
    {
        let _ = std::fs::remove_dir(&base_dir);
    }

    if let Some(err) = pkg_err {
        UninstallEngineResult {
            engine: engine.to_string(),
            ok: false,
            message: format!("已清理本机配置与会话文件，但系统包卸载需要 root/sudo 权限: {}", err),
            removed_items: removed,
        }
    } else {
        UninstallEngineResult {
            engine: engine.to_string(),
            ok: true,
            message: format!("{} 已卸载", engine),
            removed_items: removed,
        }
    }
}

/// 彻底卸载单个下载器并同步清空其在 config.yaml 中的配置项
pub async fn uninstall_engine(
    cfg: &mut DownloadersConfig,
    engine: &str,
) -> UninstallEngineResult {
    let res = uninstall_engine_host_only(engine).await;
    match engine {
        "qb" => {
            cfg.qbittorrent.enabled = false;
            cfg.qbittorrent.url.clear();
            cfg.qbittorrent.username.clear();
            cfg.qbittorrent.password.clear();
            cfg.qbittorrent.save_path.clear();
        }
        "aria2" => {
            cfg.aria2.enabled = false;
            cfg.aria2.rpc_url.clear();
            cfg.aria2.secret.clear();
            cfg.aria2.save_path.clear();
        }
        "transmission" => {
            cfg.transmission.enabled = false;
            cfg.transmission.rpc_url.clear();
            cfg.transmission.username.clear();
            cfg.transmission.password.clear();
            cfg.transmission.save_path.clear();
        }
        "xunlei" => {
            cfg.xunlei.enabled = false;
            cfg.xunlei.url.clear();
            cfg.xunlei.username.clear();
            cfg.xunlei.password.clear();
            cfg.xunlei.account.clear();
            cfg.xunlei.save_path.clear();
        }
        _ => {}
    }
    res
}

/// 供项目 CLI 卸载参数调用：彻底卸载全部 4 个下载器及整个状态目录
pub async fn uninstall_all_engines_cli() -> Vec<UninstallEngineResult> {
    let mut results = Vec::with_capacity(4);
    for engine in ["qb", "aria2", "transmission", "xunlei"] {
        results.push(uninstall_engine_host_only(engine).await);
    }
    let base_dir = state_root();
    if base_dir.exists() {
        let _ = std::fs::remove_dir_all(&base_dir);
    }
    results
}

pub fn matches_xunlei_asset_name(name: &str, arch: &str) -> bool {
    let n = name.to_ascii_lowercase();
    n.contains(arch)
        && (n.contains("xlp") || n.contains("xunlei"))
        && (n.ends_with(".tar.gz") || n.ends_with(".tgz") || n.ends_with(".gz"))
        && !n.contains("darwin")
        && !n.contains("windows")
        && !n.contains("sha256")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_matches_xunlei_release_assets() {
        assert!(matches_xunlei_asset_name("xlp-amd64.tar.gz", "amd64"));
        assert!(matches_xunlei_asset_name("xlp-arm64.tar.gz", "arm64"));
        assert!(!matches_xunlei_asset_name("xlp-amd64.tar.gz", "arm64"));
        assert!(!matches_xunlei_asset_name("xlp-amd64.tar.gz.sha256", "amd64"));
        assert!(!matches_xunlei_asset_name("xlp-darwin-amd64.tar.gz", "amd64"));
    }

    #[test]
    fn test_detect_install_method_variants() {
        assert_eq!(detect_install_method(None, false), InstallMethod::NotInstalled);
        assert_eq!(detect_install_method(None, true), InstallMethod::ExternalService);
        assert_eq!(
            detect_install_method(Some("/snap/bin/qbittorrent-nox"), false),
            InstallMethod::Snap("qbittorrent-nox".into())
        );
        assert_eq!(
            detect_install_method(Some("/var/lib/flatpak/exports/bin/org.qbittorrent.qBittorrent"), false),
            InstallMethod::Flatpak("org.qbittorrent.qBittorrent".into())
        );
        let tmp = std::env::temp_dir().join("korafs_fake_static_qb");
        let _ = std::fs::write(&tmp, b"#!/bin/sh
");
        let m = detect_install_method(Some(&tmp.to_string_lossy()), false);
        let _ = std::fs::remove_file(&tmp);
        assert_eq!(m, InstallMethod::StaticBinary(tmp));
    }

    #[test]
    fn test_extract_semver_and_compare() {
        assert_eq!(extract_semver_str("qBittorrent v5.0.3"), Some("5.0.3".into()));
        assert_eq!(extract_semver_str("aria2 version 1.37.0"), Some("1.37.0".into()));
        assert!(parse_semver_tuple("5.0.3") > parse_semver_tuple("4.6.7"));
    }
}
