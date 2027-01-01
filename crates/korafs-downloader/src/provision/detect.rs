use std::path::{Path, PathBuf};
use tokio::process::Command;

pub(super) fn find_binary(candidates: &[&str]) -> Option<String> {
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

fn ensure_private_dir(dir: &Path) -> PathBuf {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
        if let Ok(meta) = std::fs::symlink_metadata(dir) {
            let euid = libc_geteuid_fallback();
            if !meta.file_type().is_symlink() && meta.is_dir() && (euid.is_none() || Some(meta.uid()) == euid) {
                let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
                return dir.to_path_buf();
            }
        } else {
            let mut b = std::fs::DirBuilder::new();
            b.recursive(true).mode(0o700);
            let _ = b.create(dir);
            return dir.to_path_buf();
        }
    }
    #[cfg(not(unix))]
    {
        let _ = std::fs::create_dir_all(dir);
    }
    dir.to_path_buf()
}

#[cfg(unix)]
fn libc_geteuid_fallback() -> Option<u32> {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| {
            s.lines()
                .find_map(|l| l.strip_prefix("Uid:"))
                .and_then(|v| v.split_whitespace().nth(1))
                .and_then(|euid| euid.parse::<u32>().ok())
        })
}

fn resolved_user_home() -> PathBuf {
    if let Some(home) = std::env::var_os("HOME").filter(|s| !s.is_empty()) {
        return PathBuf::from(home);
    }
    if let Some(xdg) = std::env::var_os("XDG_RUNTIME_DIR").filter(|s| !s.is_empty()) {
        return PathBuf::from(xdg).join("korafs-home");
    }
    #[cfg(unix)]
    let uid = libc_geteuid_fallback().unwrap_or(0);
    #[cfg(not(unix))]
    let uid = 0u32;
    let fallback = std::env::current_dir()
        .unwrap_or_else(|_| PathBuf::from("."))
        .join(format!(".korafs-home-{uid}"));
    ensure_private_dir(&fallback)
}

pub(super) fn local_bin_dir() -> PathBuf {
    resolved_user_home().join(".local").join("bin")
}

pub(super) fn engine_binary_names(engine: &str) -> &'static [&'static str] {
    match engine {
        "qb" => &["qbittorrent-nox", "x86_64-qbittorrent-nox", "aarch64-qbittorrent-nox", "qbittorrent-nox-static", "qbittorrent-enhanced-nox", "qbittorrent"],
        "aria2" => &["aria2c", "aria2c-static"],
        "transmission" => &["transmission-daemon", "transmission-gtk", "transmission-qt"],
        "xunlei" => &["xlp", "xlp-amd64", "xlp-arm64", "xunlei", "xunlei-pan-cli-launcher"],
        _ => &[],
    }
}

pub(super) fn extra_search_dirs(engine: &str) -> Vec<PathBuf> {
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
                if let Ok(exe) = std::fs::read_link(format!("/proc/{pid}/exe")) {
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

/// 全方式探测宿主机下载器可执行文件（优先 KoraFS 托管的 ~/.local/bin 静态二进制，再回退 PATH / 常见目录 / 运行中进程 / systemd）
pub fn detect_engine_binary(engine: &str) -> Option<String> {
    let names = engine_binary_names(engine);
    if names.is_empty() {
        return None;
    }
    // 1. 优先检查 KoraFS 托管的用户态静态二进制目录 (~/.local/bin)
    let managed_dir = local_bin_dir();
    for name in names {
        let cand = managed_dir.join(name);
        if cand.is_file() {
            return Some(cand.to_string_lossy().into_owned());
        }
    }
    // 2. 当前 PATH + 扩展系统/用户目录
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
    // 3. 已运行的进程 (/proc/<pid>/exe)
    if let Some(found) = find_from_running_process(names) {
        return Some(found);
    }
    // 4. systemd 服务配置 (ExecStart=)
    if let Some(found) = find_from_systemd_units(engine, names) {
        return Some(found);
    }
    None
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstallMethod {
    StaticBinary(PathBuf),
    ExternalService,
    NotInstalled,
}

/// 识别下载器安装状态（全部统一为官方仓库静态二进制直装，或外部服务）
pub(crate) fn detect_install_method(bin_path: Option<&str>, running_without_bin: bool) -> InstallMethod {
    match bin_path {
        Some(raw) => InstallMethod::StaticBinary(PathBuf::from(raw)),
        None if running_without_bin => InstallMethod::ExternalService,
        None => InstallMethod::NotInstalled,
    }
}

/// 将临时二进制文件原子替换至用户态目标路径（免 root、零备份残留）
pub(super) async fn replace_binary_in_place(src: &Path, dst: &Path) -> Result<(), String> {
    let src_buf = src.to_path_buf();
    let dst_buf = dst.to_path_buf();
    tokio::task::spawn_blocking(move || {
        let parent = dst_buf
            .parent()
            .ok_or_else(|| format!("无法确定目标目录: {}", dst_buf.display()))?;
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("无法创建二进制目录 {}: {}", parent.display(), e))?;
        let tmp = parent.join(format!(".korafs-bin-{}.tmp", uuid::Uuid::new_v4().simple()));
        if let Err(e) = std::fs::copy(&src_buf, &tmp) {
            let _ = std::fs::remove_file(&tmp);
            return Err(format!("无法写入临时可执行文件 {}: {}", tmp.display(), e));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if let Err(e) = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755)) {
                let _ = std::fs::remove_file(&tmp);
                return Err(format!("无法设置可执行权限 {}: {}", tmp.display(), e));
            }
        }
        if let Err(e) = std::fs::rename(&tmp, &dst_buf) {
            let _ = std::fs::remove_file(&tmp);
            return Err(format!("无法原子替换可执行文件 {}: {}", dst_buf.display(), e));
        }
        Ok(())
    })
    .await
    .map_err(|e| format!("替换二进制任务异常: {e}"))?
}

pub(super) fn extract_semver_str(text: &str) -> Option<String> {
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

pub(crate) fn parse_semver_tuple(v: &str) -> (u64, u64, u64) {
    let clean = extract_semver_str(v).unwrap_or_default();
    let mut it = clean.split('.');
    let a = it.next().and_then(|x| x.parse().ok()).unwrap_or(0);
    let b = it.next().and_then(|x| x.parse().ok()).unwrap_or(0);
    let c = it.next().and_then(|x| x.parse().ok()).unwrap_or(0);
    (a, b, c)
}

pub(crate) async fn detect_binary_version(bin: &str) -> Option<String> {
    let mut cmd = Command::new(bin);
    cmd.kill_on_drop(true);
    // qBittorrent 执行 --version 时也会初始化默认配置与 FileLogger，使用独立 create_new 避免与 lifecycle 竞态
    let bin_low = std::path::Path::new(bin)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if bin_low.contains("qbittorrent") {
        let prof_dir = state_root().join("qb");
        let conf_dir = prof_dir.join("qBittorrent").join("config");
        let conf_file = conf_dir.join("qBittorrent.conf");
        if !conf_file.exists() {
            let _ = tokio::task::spawn_blocking(move || {
                use std::io::Write;
                let _ = ensure_private_dir(&conf_dir);
                let mut opts = std::fs::OpenOptions::new();
                opts.write(true).create_new(true);
                #[cfg(unix)]
                {
                    use std::os::unix::fs::OpenOptionsExt;
                    opts.mode(0o600);
                }
                if let Ok(mut f) = opts.open(&conf_file) {
                    let _ = f.write_all(
                        b"[Meta]\nMigrationVersion=8\n\n[LegalNotice]\nAccepted=true\n\n[Application]\nFileLogger\\Enabled=false\nFileLogger\\Backup=false\n",
                    );
                }
            })
            .await;
        }
        cmd.arg(format!("--profile={}", prof_dir.display()));
    }
    let out = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        cmd.arg("--version").output(),
    )
    .await
    .ok()?
    .ok()?;
    let combined = format!(
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    extract_semver_str(&combined)
}

pub(crate) fn state_root() -> PathBuf {
    let dir = resolved_user_home().join(".config").join("korafs-downloaders");
    ensure_private_dir(&dir)
}

pub(super) fn write_private_file(path: &Path, content: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts.open(path)?;
    f.write_all(content)?;
    f.sync_all()?;
    Ok(())
}

