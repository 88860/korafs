use super::detect::{
    detect_binary_version, detect_install_method, extract_semver_str, local_bin_dir,
    parse_semver_tuple, replace_binary_in_place, state_root, InstallMethod,
};
use super::status::inspect_statuses;
use super::DownloaderVersionInfo;
use korafs_core::config::DownloadersConfig;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use tokio::process::Command;

fn parse_release_tag_from_url(loc: &str) -> Option<(String, String)> {
    let (_, tag_part) = loc.rsplit_once("/releases/tag/")?;
    let tag = tag_part.split(['?', '#']).next().unwrap_or(tag_part).trim();
    if tag.is_empty() {
        return None;
    }
    let ver = extract_semver_str(tag).unwrap_or_else(|| tag.trim_start_matches('v').to_string());
    Some((ver, loc.to_string()))
}

async fn query_github_latest_release(client: &reqwest::Client, repo: &str) -> (Option<String>, String) {
    let latest_page = format!("https://github.com/{repo}/releases/latest");
    let mut html_url = latest_page.clone();
    let mut latest = None;

    // 优先通过 GitHub /releases/latest 302 重定向解析最新 tag（完全不受 api.github.com 60次/小时限流影响）
    let nc = super::http_no_redir_client();
    if let Ok(resp) = nc.head(&latest_page).send().await
        && let Some(loc) = resp.headers().get(reqwest::header::LOCATION).and_then(|v| v.to_str().ok())
        && let Some((ver, url)) = parse_release_tag_from_url(loc)
    {
        return (Some(ver), url);
    }
    // 部分代理或网络环境对 HEAD 返回异常，回退 GET（禁止自动跳转）读取 Location
    if let Ok(resp) = nc.get(&latest_page).send().await
        && let Some(loc) = resp.headers().get(reqwest::header::LOCATION).and_then(|v| v.to_str().ok())
        && let Some((ver, url)) = parse_release_tag_from_url(loc)
    {
        return (Some(ver), url);
    }

    // 兜底使用 GitHub REST API
    let api_url = format!("https://api.github.com/repos/{repo}/releases/latest");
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

/// 并发检查 4 个下载器的官方仓库最新静态发行版本（统一走 GitHub Releases，不依赖系统包管理器）
pub async fn fetch_latest_versions(
    cfg: &DownloadersConfig,
    root_dir: &str,
) -> Vec<DownloaderVersionInfo> {
    let statuses = inspect_statuses(cfg, root_dir).await;
    let client = super::http_api_client().clone();

    let repos = [
        ("qb", "userdocs/qbittorrent-nox-static"),
        ("aria2", "abcfy2/aria2-static-build"),
        ("transmission", "sushazhi/fnos-transmission"),
        ("xunlei", "cnk3x/xunlei"),
    ];

    let mut set = tokio::task::JoinSet::new();
    for (idx, (eng, repo)) in repos.into_iter().enumerate() {
        let c = client.clone();
        let st = statuses.iter().find(|s| s.engine == eng).cloned();
        set.spawn(async move {
            let installed = st.as_ref().and_then(|s| s.installed_version.clone());
            let bin_path = st.as_ref().and_then(|s| s.binary_path.as_deref());
            let running = st.as_ref().is_some_and(|s| s.running || s.connected);
            let method = detect_install_method(bin_path, running);

            let (latest, html_url) = query_github_latest_release(&c, repo).await;
            let can_auto_update = matches!(method, InstallMethod::StaticBinary(_));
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


/// 在非群晖 Linux 上自动准备 xlp 所需的 DSM 兼容目录与 /etc/synoinfo.conf（设备名设为 KoraFS）
/// 返回 true 表示当前用户已对关键目录具备直接写权限
/// 安装/初始化阶段（以 root 执行 --init-admin 或 root 启动时）自动预建迅雷兼容目录，并归属给 korafs 用户
pub async fn prepare_xunlei_dsm_env_if_root() {
    let is_root = std::process::Command::new("id")
        .arg("-u")
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim() == "0")
        .unwrap_or(false);
    if !is_root {
        return;
    }
    let _ = ensure_xunlei_dsm_env(true, false).await;
    // 若系统已创建 korafs 服务账号，将兼容目录属主交给 korafs，避免后续以普通用户运行时无写权限
    let korafs_uid = std::process::Command::new("id")
        .args(["-u", "korafs"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string());
    let korafs_gid = std::process::Command::new("id")
        .args(["-g", "korafs"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string());
    if let (Some(u), Some(g)) = (korafs_uid, korafs_gid)
        && !u.is_empty()
        && !g.is_empty()
    {
        let owner = format!("{u}:{g}");
        let _ = Command::new("chown")
            .args(["-R", &owner, "/usr/syno", "/var/packages/pan-xunlei-com", "/etc/synoinfo.conf"])
            .status()
            .await;
    }
}

pub(super) async fn ensure_xunlei_dsm_env(is_root: bool, has_nopass_sudo: bool) -> bool {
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
        let owner = format!("{uid}:{gid}");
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
                "fi && chown -R {owner} /usr/syno /var/packages/pan-xunlei-com /etc/synoinfo.conf"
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

/// 停止指定下载器的本机守护进程（卸载/升级前调用，免 root 直接终止用户态进程）
pub async fn stop_engine_daemon(engine: &str) {
    let procs: &[&str] = match engine {
        "qb" => &["qbittorrent-nox"],
        "aria2" => &["aria2c"],
        "transmission" => &["transmission-daemon"],
        "xunlei" => &["xlp", "xunlei", "xunlei-pan-cli", "xunlei-pan-cli-launcher"],
        _ => return,
    };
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
    for _ in 0..15 {
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        let mut any_alive = false;
        for pname in procs {
            let comm: String = pname.chars().take(15).collect();
            if Command::new("pgrep")
                .args(["-x", &comm])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .await
                .is_ok_and(|s| s.success())
            {
                any_alive = true;
                break;
            }
        }
        if !any_alive {
            return;
        }
    }
    for pname in procs {
        let comm: String = pname.chars().take(15).collect();
        let _ = Command::new("pkill")
            .args(["-KILL", "-x", &comm])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .await;
    }
}

fn verify_elf_binary_file(path: &Path) -> Result<(), String> {
    use std::io::Read;
    let mut f = std::fs::File::open(path).map_err(|e| format!("读取二进制文件失败: {e}"))?;
    let mut magic = [0u8; 4];
    f.read_exact(&mut magic)
        .map_err(|_| "下载的可执行文件不完整或已损坏".to_string())?;
    if &magic != b"\x7fELF" {
        return Err("下载的可执行文件不是有效的 Linux ELF 二进制，已拒绝覆盖安装".into());
    }
    Ok(())
}

async fn upgrade_static_qb(dst_bin: &Path) -> Result<String, String> {
    let arch_prefix = match std::env::consts::ARCH {
        "x86_64" => "x86_64",
        "aarch64" => "aarch64",
        "arm" => "armv7",
        other => return Err(format!("暂不支持该架构自动更新静态版 qBittorrent: {other}")),
    };
    let asset = format!("{arch_prefix}-qbittorrent-nox");
    let direct = format!("https://github.com/userdocs/qbittorrent-nox-static/releases/latest/download/{asset}");
    let urls = [direct.clone(), format!("https://ghfast.top/{direct}"), format!("https://gh-proxy.com/{direct}")];
    let client = super::http_download_client();
    let mut data: Option<Vec<u8>> = None;
    let mut last_err = String::new();
    for u in &urls {
        match client.get(u).send().await {
            Ok(r) if r.status().is_success() => match r.bytes().await {
                Ok(b) if b.len() > 1_000_000 && b.starts_with(b"\x7fELF") => {
                    data = Some(b.to_vec());
                    break;
                }
                Ok(_) => last_err = "下载的静态二进制不完整或格式无效".into(),
                Err(e) => last_err = e.to_string(),
            },
            Ok(r) => last_err = format!("HTTP {}", r.status()),
            Err(e) => last_err = e.to_string(),
        }
    }
    let bytes = data.ok_or_else(|| format!("下载静态版 qBittorrent ({asset}) 失败: {last_err}"))?;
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
        ver.map(|v| format!("至 v{v}")).unwrap_or_default()
    ))
}

async fn upgrade_static_aria2(dst_bin: &Path) -> Result<String, String> {
    let arch_kw = match std::env::consts::ARCH {
        "x86_64" => "x86_64-linux-musl",
        "aarch64" => "aarch64-linux-musl",
        "arm" => "armv7-linux-musleabihf",
        other => return Err(format!("暂不支持该架构自动安装静态版 aria2: {other}")),
    };
    let client = super::http_download_client();
    let direct = format!(
        "https://github.com/abcfy2/aria2-static-build/releases/latest/download/aria2-{arch_kw}_static.zip"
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
            urls.insert(1, format!("https://ghfast.top/{asset_url}"));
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
    let bytes = data.ok_or_else(|| format!("下载静态版 aria2 失败: {last_err}"))?;
    let tmp_dir = state_root().join("aria2-static-tmp");
    let _ = std::fs::remove_dir_all(&tmp_dir);
    std::fs::create_dir_all(&tmp_dir).map_err(|e| e.to_string())?;
    let is_zip = asset_url.ends_with(".zip") || bytes.starts_with(b"PK\x03\x04");
    let extract_res: Result<(), String> = async {
        let src_bin = if is_zip {
            // 纯 Rust 内存解压 ZIP（不依赖系统 unzip / python3 / bsdtar），裸机 Debian/Alpine 免 root 直接可用
            let bin_bytes = extract_file_from_zip(&bytes, "aria2c")?;
            if !bin_bytes.starts_with(b"\x7fELF") {
                return Err("解压得到的 aria2c 不是有效的 Linux ELF 可执行文件".into());
            }
            let out_bin = tmp_dir.join("aria2c");
            std::fs::write(&out_bin, &bin_bytes).map_err(|e| e.to_string())?;
            out_bin
        } else {
            let archive = tmp_dir.join(if asset_url.ends_with(".tar.bz2") { "aria2.tar.bz2" } else { "aria2.tar.gz" });
            std::fs::write(&archive, &bytes).map_err(|e| e.to_string())?;
            let ok = Command::new("tar")
                .args(["-xf", &archive.to_string_lossy(), "-C", &tmp_dir.to_string_lossy()])
                .output()
                .await
                .map(|o| o.status.success())
                .unwrap_or(false);
            if !ok {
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
            find_aria2c(&tmp_dir).ok_or("压缩包中未找到 aria2c 可执行文件")?
        };
        verify_elf_binary_file(&src_bin)?;
        stop_engine_daemon("aria2").await;
        replace_binary_in_place(&src_bin, dst_bin).await
    }.await;
    let _ = std::fs::remove_dir_all(&tmp_dir);
    extract_res?;
    let ver = detect_binary_version(&dst_bin.to_string_lossy()).await;
    Ok(format!(
        "aria2 已更新{}",
        ver.map(|v| format!("至 v{v}")).unwrap_or_default()
    ))
}

/// 纯 Rust ZIP 条目提取器（支持 Stored=0 与 Deflate=8），避免依赖宿主机 unzip / python3
pub(super) fn extract_file_from_zip(zip_bytes: &[u8], target_basename: &str) -> Result<Vec<u8>, String> {
    use std::io::Read;
    if zip_bytes.len() < 22 {
        return Err("ZIP 压缩包内容不完整".into());
    }
    let search_start = zip_bytes.len().saturating_sub(65_557);
    let mut eocd_pos = None;
    for i in (search_start..=zip_bytes.len() - 22).rev() {
        if &zip_bytes[i..i + 4] == b"PK\x05\x06" {
            eocd_pos = Some(i);
            break;
        }
    }
    let eocd = eocd_pos.ok_or("无效的 ZIP 压缩包（未找到目录尾）")?;
    let cd_size = u32::from_le_bytes(zip_bytes[eocd + 12..eocd + 16].try_into().unwrap()) as usize;
    let cd_offset = u32::from_le_bytes(zip_bytes[eocd + 16..eocd + 20].try_into().unwrap()) as usize;
    let cd_end = cd_offset.checked_add(cd_size).ok_or("ZIP 中央目录越界")?;
    if cd_end > zip_bytes.len() {
        return Err("ZIP 中央目录越界".into());
    }
    let mut cursor = cd_offset;
    while cursor + 46 <= cd_end {
        if &zip_bytes[cursor..cursor + 4] != b"PK\x01\x02" {
            break;
        }
        let method = u16::from_le_bytes(zip_bytes[cursor + 10..cursor + 12].try_into().unwrap());
        let comp_size = u32::from_le_bytes(zip_bytes[cursor + 20..cursor + 24].try_into().unwrap()) as usize;
        let name_len = u16::from_le_bytes(zip_bytes[cursor + 28..cursor + 30].try_into().unwrap()) as usize;
        let extra_len = u16::from_le_bytes(zip_bytes[cursor + 30..cursor + 32].try_into().unwrap()) as usize;
        let comment_len = u16::from_le_bytes(zip_bytes[cursor + 32..cursor + 34].try_into().unwrap()) as usize;
        let local_off = u32::from_le_bytes(zip_bytes[cursor + 42..cursor + 46].try_into().unwrap()) as usize;
        let name_end = cursor + 46 + name_len;
        if name_end > cd_end {
            break;
        }
        let entry_name = std::str::from_utf8(&zip_bytes[cursor + 46..name_end]).unwrap_or("");
        let base = entry_name.rsplit('/').next().unwrap_or(entry_name);
        if base == target_basename && !entry_name.ends_with('/') {
            if local_off.saturating_add(30) > zip_bytes.len() || &zip_bytes[local_off..local_off + 4] != b"PK\x03\x04" {
                return Err("ZIP 本地文件头损坏".into());
            }
            let l_name_len = u16::from_le_bytes(zip_bytes[local_off + 26..local_off + 28].try_into().unwrap()) as usize;
            let l_extra_len = u16::from_le_bytes(zip_bytes[local_off + 28..local_off + 30].try_into().unwrap()) as usize;
            let data_start = local_off.saturating_add(30).saturating_add(l_name_len).saturating_add(l_extra_len);
            let data_end = data_start.saturating_add(comp_size);
            if data_end > zip_bytes.len() {
                return Err("ZIP 条目数据越界".into());
            }
            let comp_slice = &zip_bytes[data_start..data_end];
            return match method {
                0 => Ok(comp_slice.to_vec()),
                8 => {
                    let mut decoder = flate2::read::DeflateDecoder::new(comp_slice);
                    let mut out = Vec::new();
                    decoder.read_to_end(&mut out).map_err(|e| format!("ZIP Deflate 解压失败: {e}"))?;
                    Ok(out)
                }
                m => Err(format!("不支持的 ZIP 压缩算法: {m}")),
            };
        }
        cursor = name_end + extra_len + comment_len;
    }
    Err(format!("压缩包中未找到 {target_basename} 可执行文件"))
}

async fn upgrade_static_transmission(dst_bin: &Path) -> Result<String, String> {
    let arch = match std::env::consts::ARCH {
        "x86_64" => "amd64",
        "aarch64" => "arm64",
        other => return Err(format!("暂不支持该架构自动安装静态版 Transmission: {other}")),
    };
    let client = super::http_download_client();
    let fallback_direct = format!(
        "https://github.com/sushazhi/fnos-transmission/releases/download/v4.1.4/transmission-daemon-musl-4.1.4-{arch}"
    );
    let mut urls: Vec<String> = vec![
        fallback_direct.clone(),
        format!("https://ghfast.top/{}", fallback_direct),
        format!("https://gh-proxy.com/{}", fallback_direct),
    ];
    let suffix = format!("-{arch}");
    if let Ok(resp) = client
        .get("https://api.github.com/repos/sushazhi/fnos-transmission/releases?per_page=15")
        .header("Accept", "application/vnd.github+json")
        .send()
        .await
        && resp.status().is_success()
        && let Ok(rels) = resp.json::<Vec<serde_json::Value>>().await
    {
        for rel in rels {
            if let Some(u) = rel["assets"]
                .as_array()
                .and_then(|arr| {
                    arr.iter().find(|a| {
                        let n = a["name"].as_str().unwrap_or("");
                        n.starts_with("transmission-daemon-musl-") && n.ends_with(&suffix)
                    })
                })
                .and_then(|a| a["browser_download_url"].as_str())
            {
                let us = u.to_string();
                if !urls.contains(&us) {
                    urls.insert(0, us.clone());
                    urls.insert(1, format!("https://ghfast.top/{us}"));
                    urls.insert(2, format!("https://gh-proxy.com/{us}"));
                }
                break;
            }
        }
    }
    let mut data: Option<Vec<u8>> = None;
    let mut last_err = String::new();
    for u in &urls {
        match client.get(u).send().await {
            Ok(r) if r.status().is_success() => match r.bytes().await {
                Ok(b) if b.len() > 500_000 && b.starts_with(b"\x7fELF") => {
                    data = Some(b.to_vec());
                    break;
                }
                Ok(_) => last_err = "下载的 Transmission 静态二进制不完整或格式无效".into(),
                Err(e) => last_err = e.to_string(),
            },
            Ok(r) => last_err = format!("HTTP {}", r.status()),
            Err(e) => last_err = e.to_string(),
        }
    }
    let bytes = data.ok_or_else(|| format!("下载静态版 Transmission ({arch}) 失败: {last_err}"))?;
    let tmp_file = state_root().join("transmission-static-upgrade.tmp");
    let _ = std::fs::create_dir_all(state_root());
    std::fs::write(&tmp_file, &bytes).map_err(|e| e.to_string())?;
    stop_engine_daemon("transmission").await;
    let res = replace_binary_in_place(&tmp_file, dst_bin).await;
    let _ = std::fs::remove_file(&tmp_file);
    res?;
    let ver = detect_binary_version(&dst_bin.to_string_lossy()).await;
    Ok(format!(
        "Transmission 已更新{}",
        ver.map(|v| format!("至 v{v}")).unwrap_or_default()
    ))
}

/// 统一通过官方仓库静态二进制直装或原地更新 4 个下载器至 ~/.local/bin（完全免 root、不调用 apt 等系统包管理器）
pub async fn install_or_upgrade_binary(engine: &str, upgrade: bool) -> Result<String, String> {
    if engine == "xunlei" {
        let arch = match std::env::consts::ARCH {
            "x86_64" => "amd64",
            "aarch64" => "arm64",
            other => return Err(format!("暂不支持该架构自动安装迅雷: {other}")),
        };
        let client = super::http_download_client();
        let direct_latest = format!("https://github.com/cnk3x/xunlei/releases/latest/download/xlp-{arch}.tar.gz");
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
                candidate_urls.insert(1, format!("https://ghfast.top/{us}"));
            }
        }
        let fallback = format!("https://github.com/cnk3x/xunlei/releases/download/v3.20.2/xlp-{arch}.tar.gz");
        if !candidate_urls.contains(&fallback) {
            candidate_urls.push(fallback.clone());
            candidate_urls.push(format!("https://ghfast.top/{fallback}"));
            candidate_urls.push(format!("https://gh-proxy.com/{fallback}"));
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
        let bytes = downloaded.ok_or_else(|| format!("下载迅雷 (xlp-{arch}) 失败: {last_err}"))?;

        let dst_bin = local_bin_dir().join("xlp");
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
                .map_err(|e| format!("解压迅雷包失败: {e}"))?;
            if !out.status.success() {
                return Err("解压迅雷安装包失败".into());
            }
            fn find_bin_recursive(dir: &Path, arch: &str) -> Option<PathBuf> {
                let arch_bin = format!("xlp-{arch}");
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
            verify_elf_binary_file(&src_bin)?;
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
            ver.map(|v| format!(" v{v}")).unwrap_or_default(),
            dst_bin.display()
        ));
    }

    // 统一从官方仓库拉取静态二进制安装/更新至用户态 ~/.local/bin（完全免 root，不依赖 apt/dnf/pacman/apk）
    let res = match engine {
        "qb" => upgrade_static_qb(&local_bin_dir().join("qbittorrent-nox")).await,
        "aria2" => upgrade_static_aria2(&local_bin_dir().join("aria2c")).await,
        "transmission" => upgrade_static_transmission(&local_bin_dir().join("transmission-daemon")).await,
        _ => return Err("未知下载器".into()),
    };
    res.map(|msg| if upgrade { msg } else { msg.replace("已更新", "已安装") })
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

