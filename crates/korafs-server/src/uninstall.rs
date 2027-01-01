use crate::cli::Cli;
use korafs_core::config::Config;
use std::io::Write;
use std::path::{Path, PathBuf};

/// 彻底卸载 KoraFS（支持仅卸载项目或连同全部下载器一起卸载，绝不删除用户存储目录内的业务文件）
pub(crate) async fn run_uninstall(cli: &Cli) -> Result<(), Box<dyn std::error::Error>> {
    let include_downloaders = cli.uninstall_all || cli.with_downloaders;
    let mode_desc = if include_downloaders {
        "彻底卸载 KoraFS 项目 + 全部 4 个下载器（qBittorrent / aria2 / Transmission / 迅雷）"
    } else {
        "仅卸载 KoraFS 项目本身（保留已安装的下载器）"
    };

    println!("============================================================");
    println!("  KoraFS 零残留卸载向导");
    println!("  卸载模式 : {mode_desc}");
    println!("  配置文件 : {}", cli.config);
    println!("  安全承诺 : 绝不删除托管存储目录中的任何用户文件");
    println!("============================================================");

    if !cli.yes {
        print!("确认继续卸载？输入 y 确认，其他键取消 [y/N]: ");
        let _ = std::io::stdout().flush();
        let mut line = String::new();
        std::io::stdin().read_line(&mut line)?;
        let ans = line.trim().to_ascii_lowercase();
        if ans != "y" && ans != "yes" {
            println!("已取消卸载。");
            return Ok(());
        }
    }

    let mut removed: Vec<String> = Vec::new();
    let mut cfg_path = PathBuf::from(&cli.config);

    // 先收集所有可能的运行账号 HOME / 安装目录（必须在删除 korafs.service 与 userdel 之前提取）
    let exe_path = std::env::current_exe().ok();
    let install_dir = exe_path
        .as_deref()
        .and_then(|p| p.parent())
        .map(PathBuf::from)
        .or_else(|| {
            cfg_path
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .map(PathBuf::from)
        });
    let mut service_homes: Vec<PathBuf> = Vec::new();
    let mut push_home = |p: PathBuf| {
        if !p.as_os_str().is_empty() && !service_homes.iter().any(|x| x == &p) {
            service_homes.push(p);
        }
    };
    let mut service_user: Option<String> = None;
    if let Ok(unit_text) = std::fs::read_to_string("/etc/systemd/system/korafs.service") {
        let (unit_user, unit_paths) = parse_systemd_unit_homes(&unit_text);
        service_user = unit_user.clone();
        for p in unit_paths {
            push_home(p);
        }
        if let Some(u) = unit_user
            && let Some(h) = lookup_passwd_home(&u)
        {
            push_home(h);
        }
    }
    if let Some(h) = lookup_passwd_home("korafs") {
        push_home(h);
    }
    if let Some(ref dir) = install_dir {
        push_home(dir.clone());
    }
    if let Some(cfg_dir) = cfg_path.parent().filter(|p| !p.as_os_str().is_empty()) {
        push_home(cfg_dir.to_path_buf());
    }
    if Path::new("/opt/korafs").is_dir() {
        push_home(PathBuf::from("/opt/korafs"));
    }
    if !cfg_path.exists() {
        for cand_dir in service_homes.iter() {
            let cand = cand_dir.join("config.yaml");
            if cand.is_file() {
                cfg_path = cand;
                break;
            }
        }
    }
    let parsed_cfg: Option<Config> = Config::load_raw(&cfg_path);

    // 1. 停止并移除 systemd 服务（系统级主服务与存储属主守护、用户级服务）
    let mut units_changed = false;
    for unit in ["korafs-owner.service", "korafs.service"] {
        let unit_path = Path::new("/etc/systemd/system").join(unit);
        if !unit_path.exists() {
            continue;
        }
        units_changed = true;
        let _ = tokio::process::Command::new("systemctl")
            .args(["disable", "--now", unit])
            .status()
            .await;
        if std::fs::remove_file(&unit_path).is_err() {
            let _ = tokio::process::Command::new("sudo")
                .args(["-n", "rm", "-f"])
                .arg(&unit_path)
                .status()
                .await;
        }
        if !unit_path.exists() {
            removed.push(unit_path.display().to_string());
        }
    }
    if units_changed {
        let _ = tokio::process::Command::new("systemctl")
            .arg("daemon-reload")
            .status()
            .await;
    }
    if let Ok(home) = std::env::var("HOME") {
        let user_unit = PathBuf::from(&home).join(".config/systemd/user/korafs.service");
        if user_unit.exists() {
            let _ = tokio::process::Command::new("systemctl")
                .args(["--user", "disable", "--now", "korafs"])
                .status()
                .await;
            if std::fs::remove_file(&user_unit).is_ok() {
                removed.push(user_unit.display().to_string());
            }
            let _ = tokio::process::Command::new("systemctl")
                .args(["--user", "daemon-reload"])
                .status()
                .await;
        }
    }

    // 2. 按需连同全部下载器一起彻底卸载
    if include_downloaders {
        println!("[1/4] 正在彻底卸载全部下载器（进程、二进制、配置与缓存）...");
        let dl_results =
            korafs_downloader::provision::uninstall_all_engines_cli_with_homes(&service_homes)
                .await;
        for r in dl_results {
            println!("  - {}: {}", r.engine, r.message);
            removed.extend(r.removed_items);
        }
    } else {
        println!("[1/4] 已跳过下载器卸载（保留本机已安装的下载器）。");
    }

    // 3. 清理 KoraFS 数据库、缩略图缓存、HLS 转码缓存、托管目录内隐藏临时目录与配置文件
    println!("[2/4] 正在清理 KoraFS 运行数据、缓存与配置文件...");
    let rm_any = |p: &Path, log: &mut Vec<String>| {
        let Ok(meta) = p.symlink_metadata() else {
            return;
        };
        let ok = if meta.is_dir() {
            std::fs::remove_dir_all(p).is_ok()
        } else {
            std::fs::remove_file(p).is_ok()
        };
        if ok {
            log.push(p.display().to_string());
        }
    };

    let resolve_rel = |raw: &Path| -> PathBuf {
        let p = raw.to_path_buf();
        if p.is_absolute() {
            return p;
        }
        if let Some(cfg_dir) = cfg_path.parent().filter(|d| !d.as_os_str().is_empty()) {
            let candidate = cfg_dir.join(&p);
            if candidate.exists() {
                return candidate;
            }
        }
        if let Some(ref dir) = install_dir {
            let candidate = dir.join(&p);
            if candidate.exists() {
                return candidate;
            }
        }
        p
    };

    if let Some(ref cfg) = parsed_cfg {
        // SQLite 主库及 WAL/SHM（相对路径优先按配置文件/安装目录解析，避免在 /root 执行卸载时漏删）
        let db_p = resolve_rel(Path::new(&cfg.server.db_path));
        rm_any(&db_p, &mut removed);
        rm_any(Path::new(&format!("{}-wal", db_p.display())), &mut removed);
        rm_any(Path::new(&format!("{}-shm", db_p.display())), &mut removed);

        let is_safe_aux_dir = |target: &Path, mounts: &[korafs_core::config::MountConfig]| -> bool {
            let canon = target.canonicalize().unwrap_or_else(|_| target.to_path_buf());
            const PROTECTED: &[&str] = &[
                "/", "/etc", "/usr", "/bin", "/sbin", "/lib", "/lib64", "/var", "/home", "/opt",
                "/proc", "/sys", "/dev", "/boot", "/root", "/run", "/tmp", "/dev/shm", "/srv",
            ];
            if PROTECTED.iter().any(|p| canon == Path::new(p)) {
                return false;
            }
            for m in mounts {
                let mp = resolve_rel(&m.path);
                let mc = mp.canonicalize().unwrap_or(mp);
                if canon == mc || mc.starts_with(&canon) {
                    return false;
                }
            }
            true
        };

        // 缩略图与 HLS 临时转码目录（严格校验不在受保护根目录且不覆盖任何用户挂载）
        let thumbs_p = resolve_rel(&cfg.media.thumbs_dir);
        if is_safe_aux_dir(&thumbs_p, &cfg.mounts) {
            rm_any(&thumbs_p, &mut removed);
        }
        let hls_p = resolve_rel(&cfg.media.hls_tmp_dir);
        if is_safe_aux_dir(&hls_p, &cfg.mounts) {
            rm_any(&hls_p, &mut removed);
        }
        rm_any(Path::new("/tmp/korafs_hls"), &mut removed);

        // 仅清理挂载目录内的 KoraFS 隐藏临时目录（绝不触碰用户文件）
        for m in &cfg.mounts {
            let m_path = resolve_rel(&m.path);
            rm_any(&m_path.join(".korafs_uploads"), &mut removed);
            rm_any(&m_path.join(".korafs-meta"), &mut removed);
            if let Ok(rd) = std::fs::read_dir(&m_path) {
                for ent in rd.flatten() {
                    let fname = ent.file_name().to_string_lossy().into_owned();
                    if fname.starts_with(".korafs_tmp_") || fname.starts_with(".korafs_trash_") {
                        rm_any(&ent.path(), &mut removed);
                    }
                }
            }
        }

        // 清理 UI 自定义资源与受管数据目录内导入的 TLS 证书文件
        if let Some(db_parent) = db_p.parent() {
            let managed_tls = db_parent.join("tls");
            if is_safe_aux_dir(&managed_tls, &cfg.mounts)
                && db_parent.file_name().and_then(|n| n.to_str()) == Some("data")
            {
                rm_any(&managed_tls, &mut removed);
            }
            for ext in ["jpg", "png", "webp", "svg", "gif", "ico"] {
                rm_any(&db_parent.join(format!("custom_bg.{ext}")), &mut removed);
                rm_any(&db_parent.join(format!("site_icon.{ext}")), &mut removed);
            }
            let empty_files = db_parent.join("files");
            if empty_files.is_dir()
                && let Ok(mut rd) = std::fs::read_dir(&empty_files)
                && rd.next().is_none()
            {
                rm_any(&empty_files, &mut removed);
            }
            if let Ok(mut rd) = std::fs::read_dir(db_parent)
                && rd.next().is_none()
            {
                rm_any(db_parent, &mut removed);
            }
        }
    }

    // 清理 KoraFS 创建的 Nginx 站点配置（不卸载宿主机可能共用的 nginx 软件包）
    let mut nginx_changed = false;
    for p_str in [
        "/etc/nginx/sites-enabled/korafs",
        "/etc/nginx/sites-enabled/korafs.conf",
        "/etc/nginx/sites-available/korafs",
        "/etc/nginx/sites-available/korafs.conf",
        "/etc/nginx/conf.d/korafs.conf",
    ] {
        let p = Path::new(p_str);
        if p.exists() || p.symlink_metadata().is_ok() {
            rm_any(p, &mut removed);
            nginx_changed = true;
        }
    }
    if nginx_changed {
        let _ = tokio::process::Command::new("systemctl")
            .args(["reload", "nginx"])
            .status()
            .await;
    }

    // 仅在同时卸载下载器时清理 KoraFS 创建的 DSM 兼容环境（先验证 synoinfo.conf 归属 KoraFS）
    if include_downloaders {
        let syno_conf = Path::new("/etc/synoinfo.conf");
        let is_korafs_syno = std::fs::read_to_string(syno_conf)
            .map(|t| t.contains(r#"company_title="KoraFS""#))
            .unwrap_or(false);
        if is_korafs_syno {
            rm_any(syno_conf, &mut removed);
            rm_any(Path::new("/usr/syno"), &mut removed);
            rm_any(Path::new("/var/packages/pan-xunlei-com"), &mut removed);
        }
    }

    // 删除配置文件本身
    rm_any(&cfg_path, &mut removed);

    // 4. 删除 KoraFS 安装包静态文件与主程序二进制（Linux 允许卸载运行中的可执行文件，零残留）
    println!("[3/4] 正在移除 KoraFS 主程序与安装目录残留...");
    if let Some(ref exe) = exe_path {
        rm_any(exe, &mut removed);
    }
    rm_any(Path::new("/usr/local/bin/korafs"), &mut removed);
    rm_any(Path::new("/usr/local/libexec/korafs"), &mut removed);
    if let Some(ref dir) = install_dir {
        let looks_like_install = dir.join("deploy").is_dir()
            || dir.join("config.example.yaml").is_file()
            || dir == Path::new("/opt/korafs");
        if looks_like_install {
            for item in [
                "deploy",
                "config.example.yaml",
                "README.md",
                "README_EN.md",
                "LICENSE",
                "DEPLOY_HANDOFF.md",
                "ARCHITECTURE.md",
                "BOUNDARIES.md",
            ] {
                rm_any(&dir.join(item), &mut removed);
            }
            let data_dir = dir.join("data");
            rm_any(&data_dir.join("korafs.db"), &mut removed);
            rm_any(&data_dir.join("korafs.db-wal"), &mut removed);
            rm_any(&data_dir.join("korafs.db-shm"), &mut removed);
            rm_any(&data_dir.join("thumbs"), &mut removed);
            rm_any(&data_dir.join("tls"), &mut removed);
            for ext in ["jpg", "png", "webp", "svg", "gif", "ico"] {
                rm_any(&data_dir.join(format!("custom_bg.{ext}")), &mut removed);
                rm_any(&data_dir.join(format!("site_icon.{ext}")), &mut removed);
            }
            for empty_candidate in [
                data_dir,
                dir.join(".local/bin"),
                dir.join(".local"),
                dir.join(".config"),
                dir.join(".cache"),
            ] {
                if empty_candidate.is_dir()
                    && let Ok(mut rd) = std::fs::read_dir(&empty_candidate)
                    && rd.next().is_none()
                {
                    rm_any(&empty_candidate, &mut removed);
                }
            }
            if let Ok(mut rd) = std::fs::read_dir(dir)
                && rd.next().is_none()
            {
                rm_any(dir, &mut removed);
            }
        }
    }

    // 若当前以 root 运行且存在独立非 root 服务账号，清理系统用户与用户组
    #[cfg(unix)]
    if unsafe { libc::geteuid() } == 0 {
        let target_user = service_user
            .as_deref()
            .filter(|u| !u.is_empty() && *u != "root")
            .unwrap_or("korafs");
        let user_exists = tokio::process::Command::new("id")
            .arg(target_user)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .await
            .map(|s| s.success())
            .unwrap_or(false);
        if user_exists {
            if tokio::process::Command::new("userdel")
                .arg(target_user)
                .status()
                .await
                .map(|s| s.success())
                .unwrap_or(false)
            {
                removed.push(format!("system user: {target_user}"));
            }
            let _ = tokio::process::Command::new("groupdel")
                .arg(target_user)
                .status()
                .await;
        }
    }

    println!("[4/4] 卸载完成！共清理 {} 项：", removed.len());
    for item in &removed {
        println!("  ✓ {item}");
    }
    println!("所有用户存储目录中的业务文件均已完整保留。");
    Ok(())
}

pub(crate) fn parse_systemd_unit_homes(unit_text: &str) -> (Option<String>, Vec<PathBuf>) {
    let mut user: Option<String> = None;
    let mut paths: Vec<PathBuf> = Vec::new();
    for raw_line in unit_text.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if let Some(v) = line.strip_prefix("User=") {
            let u = v.trim().trim_matches('"').trim_matches('\'');
            if !u.is_empty() {
                user = Some(u.to_string());
            }
        } else if let Some(v) = line.strip_prefix("WorkingDirectory=") {
            let wd = v.trim().trim_matches('"').trim_matches('\'');
            if !wd.is_empty() {
                paths.push(PathBuf::from(wd));
            }
        } else if let Some(v) = line.strip_prefix("Environment=") {
            for token in v.split_whitespace() {
                let clean = token.trim_matches('"').trim_matches('\'');
                if let Some(h) = clean.strip_prefix("HOME=") {
                    let h = h.trim().trim_matches('"').trim_matches('\'');
                    if !h.is_empty() {
                        paths.push(PathBuf::from(h));
                    }
                }
            }
        }
    }
    (user, paths)
}

pub(crate) fn lookup_passwd_home(username: &str) -> Option<PathBuf> {
    let raw = std::fs::read_to_string("/etc/passwd").ok()?;
    for line in raw.lines() {
        let mut cols = line.split(':');
        let name = cols.next()?;
        if name != username {
            continue;
        }
        let _pw = cols.next()?;
        let _uid = cols.next()?;
        let _gid = cols.next()?;
        let _gecos = cols.next()?;
        let home = cols.next()?.trim();
        if !home.is_empty() && home != "/" && home != "/nonexistent" {
            return Some(PathBuf::from(home));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::parse_systemd_unit_homes;
    use std::path::PathBuf;

    #[test]
    fn extracts_service_user_and_homes_from_unit() {
        let unit = "[Service]
User=korafs
WorkingDirectory=/opt/korafs
Environment=\"HOME=/var/lib/korafs\" RUST_LOG=info
";
        let (user, homes) = parse_systemd_unit_homes(unit);
        assert_eq!(user.as_deref(), Some("korafs"));
        assert!(homes.contains(&PathBuf::from("/opt/korafs")));
        assert!(homes.contains(&PathBuf::from("/var/lib/korafs")));
    }
}
