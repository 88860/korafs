use super::detect::{
    detect_engine_binary, local_bin_dir, parse_semver_tuple, state_root,
};
use super::install::{
    ensure_xunlei_dsm_env, install_or_upgrade_binary, stop_engine_daemon,
};
use super::status::{
    extract_port, generate_secret, inspect_single_status,
    is_qb_http_service, resolve_writable_save_path, tcp_reachable,
};
use crate::common::is_loopback_url;
use super::{ProvisionResult, UninstallEngineResult, UpdateEngineResult};
use korafs_core::config::DownloadersConfig;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use tokio::process::Command;

fn remote_provision_result(engine: &str, res: Result<String, String>) -> ProvisionResult {
    let (ok, message) = match res {
        Ok(msg) => (true, msg),
        Err(msg) => (false, msg),
    };
    ProvisionResult {
        engine: engine.into(),
        ok,
        installed: true,
        started: ok,
        message,
    }
}

fn sanitize_conf_value(raw: &str) -> String {
    raw.replace(['\r', '\n', '\0'], "")
}

pub async fn auto_provision_enabled(
    cfg: &mut DownloadersConfig,
    root_dir: &str,
) -> Vec<ProvisionResult> {
    let mut results = Vec::new();
    let _ = std::fs::create_dir_all(root_dir);
    let base_dir = state_root();
    let _ = std::fs::create_dir_all(&base_dir);

    let initial_trackers = if cfg.qbittorrent.enabled || cfg.aria2.enabled || cfg.transmission.enabled {
        crate::trackers::fetch_latest_trackers().await
    } else {
        Vec::new()
    };

    // 1. qBittorrent
    if cfg.qbittorrent.enabled {
        cfg.qbittorrent.auto_trackers = true;
        cfg.qbittorrent.save_path = resolve_writable_save_path(&cfg.qbittorrent.save_path, root_dir);
        if cfg.qbittorrent.url.trim().is_empty() {
            cfg.qbittorrent.url = "http://127.0.0.1:8080".into();
        }
        if !is_loopback_url(&cfg.qbittorrent.url) {
            let res = crate::qb::QbEngine::new(cfg.qbittorrent.clone()).test_connection().await;
            results.push(remote_provision_result("qb", res));
        } else {
        if cfg.qbittorrent.url == "http://127.0.0.1:8080"
            && !is_qb_http_service("http://127.0.0.1:8080").await
            && is_qb_http_service("http://127.0.0.1:8081").await
        {
            cfg.qbittorrent.url = "http://127.0.0.1:8081".into();
        }
        let qb_port = extract_port(&cfg.qbittorrent.url, 8080);
        let qb_addr = format!("127.0.0.1:{qb_port}");
        let qb_bin = detect_engine_binary("qb");
        let qb_port_up = is_qb_http_service(&format!("http://{qb_addr}")).await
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
            // 清理历史可能残留的 qBittorrent 磁盘日志目录（SEC-07）
            let _ = std::fs::remove_dir_all(prof_dir.join("qBittorrent").join("data").join("logs"));
            if let Ok(home) = std::env::var("HOME") {
                let _ = std::fs::remove_dir_all(std::path::PathBuf::from(home).join(".local/share/qBittorrent/logs"));
            }
            let conf_file = conf_dir.join("qBittorrent.conf");
            let qb_trackers_ini = initial_trackers.join("\\n");
            let already = is_qb_http_service(&format!("http://{qb_addr}")).await;
            if !already {
                use base64::Engine as _;
                if cfg.qbittorrent.username.trim().is_empty() {
                    cfg.qbittorrent.username = "admin".into();
                }
                if cfg.qbittorrent.password.trim().is_empty() {
                    cfg.qbittorrent.password = generate_secret(20);
                }
                let qb_user = sanitize_conf_value(&cfg.qbittorrent.username);
                let qb_save = sanitize_conf_value(&cfg.qbittorrent.save_path);
                let mut salt = [0u8; 16];
                if std::fs::File::open("/dev/urandom")
                    .and_then(|mut f| std::io::Read::read_exact(&mut f, &mut salt))
                    .is_err()
                {
                    salt.copy_from_slice(uuid::Uuid::new_v4().as_bytes());
                }
                let dk = korafs_auth::password::pbkdf2_hmac_sha512(
                    cfg.qbittorrent.password.as_bytes(),
                    &salt,
                    100_000,
                );
                let b64_salt = base64::engine::general_purpose::STANDARD.encode(salt);
                let b64_hash = base64::engine::general_purpose::STANDARD.encode(dk);
                let mut conf = format!(
                    "[Meta]\nMigrationVersion=8\n\n\
                     [LegalNotice]\nAccepted=true\n\n\
                     [BitTorrent]\n\
                     Session\\DefaultSavePath={qb_save}\n\
                     Session\\DHTEnabled=true\n\
                     Session\\PeXEnabled=true\n\
                     Session\\LSDEnabled=true\n\
                     Session\\AddTrackersEnabled=true\n"
                );
                if !qb_trackers_ini.is_empty() {
                    conf.push_str(&format!("Session\\AdditionalTrackers={qb_trackers_ini}\n"));
                }
                conf.push_str(&format!(
                    "Session\\Port=50000\n\
                     Session\\MaxConnections=1000\n\
                     Session\\MaxConnectionsPerTorrent=250\n\
                     Session\\MaxUploads=30\n\
                     Session\\MaxUploadsPerTorrent=4\n\
                     Session\\ConnectionSpeed=120\n\
                     Session\\HashingThreadsCount=2\n\
                     Session\\MaxActiveDownloads=8\n\
                     Session\\MaxActiveTorrents=16\n\
                     Session\\GlobalMaxRatio=0\n\
                     Session\\GlobalMaxSeedingMinutes=0\n\
                     Session\\MaxRatioAction=0\n\
                     Session\\SaveResumeDataInterval=5\n\
                     Session\\ExportDir=\n\
                     Session\\ExportDirFin=\n\
                     Session\\InterfaceAddress=\n\n\
                     [Application]\n\
                     FileLogger\\Enabled=false\n\
                     FileLogger\\Backup=false\n\
                     FileLogger\\DeleteOld=true\n\n\
                     [Preferences]\n\
                     WebUI\\Address=127.0.0.1\n\
                     WebUI\\Port={qb_port}\n\
                     WebUI\\Username={qb_user}\n\
                     WebUI\\Password_PBKDF2=\"@ByteArray({b64_salt}:{b64_hash})\"\n\
                     WebUI\\LocalHostAuth=true\n\
                     WebUI\\CSRFProtection=true\n\
                     WebUI\\HostHeaderValidation=true\n"
                ));
                let _ = super::detect::write_private_file(&conf_file, conf.as_bytes());
            }
            let started = if already {
                let qb_eng = crate::qb::QbEngine::new(cfg.qbittorrent.clone());
                qb_eng.sync_save_path().await;
                let _ = qb_eng.sync_trackers().await;
                true
            } else {
                let spawned = Command::new(&bin)
                    .arg(format!("--profile={}", prof_dir.display()))
                    .arg(format!("--webui-port={qb_port}"))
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
                            qb_probe.sync_save_path().await;
                            let _ = qb_probe.sync_trackers().await;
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
                    format!("qBittorrent 已就绪 (127.0.0.1:{qb_port})")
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
                message: "未检测到 qBittorrent，请在下载器管理中点击安装后重新启用".into(),
            });
        }
        }
    }

    // 2. aria2
    if cfg.aria2.enabled {
        cfg.aria2.auto_trackers = true;
        cfg.aria2.save_path = resolve_writable_save_path(&cfg.aria2.save_path, root_dir);
        if cfg.aria2.rpc_url.trim().is_empty() {
            cfg.aria2.rpc_url = "http://127.0.0.1:6060/jsonrpc".into();
        }
        if !is_loopback_url(&cfg.aria2.rpc_url) {
            let res = crate::aria2::Aria2Engine::new(cfg.aria2.clone()).test_connection().await;
            results.push(remote_provision_result("aria2", res));
        } else {
        let a2_port = extract_port(&cfg.aria2.rpc_url, 6060);
        let a2_addr = format!("127.0.0.1:{a2_port}");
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
            let already = tcp_reachable(&a2_addr).await;
            let started = if already {
                let a2_eng = crate::aria2::Aria2Engine::new(cfg.aria2.clone());
                a2_eng.sync_save_path().await;
                let _ = a2_eng.sync_trackers().await;
                true
            } else {
                let a2_save = sanitize_conf_value(&cfg.aria2.save_path);
                let a2_secret = sanitize_conf_value(&cfg.aria2.secret);
                let mut conf = format!(
                    "dir={a2_save}\n\
                     enable-rpc=true\n\
                     rpc-listen-all=false\n\
                     rpc-listen-port={a2_port}\n\
                     rpc-secret={a2_secret}\n\
                     disable-ipv6=false\n\
                     listen-port=50002\n\
                     dht-listen-port=50002\n\
                     enable-dht=true\n\
                     enable-dht6=true\n\
                     bt-enable-lpd=true\n\
                     enable-peer-exchange=true\n\
                     bt-max-peers=128\n\
                     bt-request-peer-speed-limit=10M\n\
                     bt-max-open-files=200\n\
                     bt-tracker-connect-timeout=10\n\
                     bt-tracker-timeout=10\n\
                     bt-save-metadata=false\n\
                     rpc-save-upload-metadata=false\n\
                     bt-remove-unselected-file=true\n\
                     seed-time=0\n\
                     follow-torrent=true\n\
                     async-dns=true\n\
                     file-allocation=trunc\n\
                     auto-file-renaming=true\n\
                     allow-overwrite=false\n\
                     continue=true\n\
                     max-concurrent-downloads=8\n\
                     max-connection-per-server=16\n\
                     split=16\n\
                     min-split-size=4M\n\
                     input-file={}\n\
                     save-session={}\n\
                     save-session-interval=15\n\
                     auto-save-interval=30\n",
                    session_file.display(),
                    session_file.display()
                );
                if !initial_trackers.is_empty() {
                    conf.push_str(&format!(
                        "bt-tracker={}\n",
                        crate::trackers::join_for_aria2(&initial_trackers)
                    ));
                }
                let _ = super::detect::write_private_file(&conf_file, conf.as_bytes());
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
                            a2_probe.restore_pending_torrents().await;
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
                message: "未检测到 aria2，请在下载器管理中点击安装后重新启用".into(),
            });
        }
        }
    }

    // 3. Transmission
    if cfg.transmission.enabled {
        cfg.transmission.auto_trackers = true;
        cfg.transmission.save_path = resolve_writable_save_path(&cfg.transmission.save_path, root_dir);
        if cfg.transmission.rpc_url.trim().is_empty() {
            cfg.transmission.rpc_url = "http://127.0.0.1:9090/transmission/rpc".into();
        }
        if !is_loopback_url(&cfg.transmission.rpc_url) {
            let res = crate::transmission::TransmissionClient::new(cfg.transmission.clone()).test_connection().await;
            results.push(remote_provision_result("transmission", res));
        } else {
        let tr_port = extract_port(&cfg.transmission.rpc_url, 9090);
        let tr_addr = format!("127.0.0.1:{tr_port}");
        let tr_bin = detect_engine_binary("transmission");
        if let Some(bin) = tr_bin {
            let tr_dir = base_dir.join("transmission");
            let _ = std::fs::create_dir_all(&tr_dir);
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(&tr_dir, std::fs::Permissions::from_mode(0o700));
            }
            let settings_file = tr_dir.join("settings.json");
            let already = tcp_reachable(&tr_addr).await;
            if !already {
                if cfg.transmission.username.trim().is_empty() {
                    cfg.transmission.username = "korafs".into();
                }
                if cfg.transmission.password.trim().is_empty() {
                    cfg.transmission.password = generate_secret(20);
                }
                let settings = serde_json::json!({
                    "download-dir": cfg.transmission.save_path,
                    "start-added-torrents": true,
                    "incomplete-dir-enabled": false,
                    "trash-original-torrent-files": true,
                    "rename-partial-files": false,
                    "ratio-limit-enabled": true,
                    "ratio-limit": 0,
                    "idle-seeding-limit-enabled": true,
                    "idle-seeding-limit": 0,
                    "rpc-enabled": true,
                    "rpc-bind-address": "127.0.0.1",
                    "rpc-port": tr_port,
                    "rpc-url": "/transmission/",
                    "rpc-authentication-required": true,
                    "rpc-username": cfg.transmission.username.trim(),
                    "rpc-password": cfg.transmission.password,
                    "rpc-whitelist-enabled": true,
                    "rpc-whitelist": "127.0.0.1,::1",
                    "rpc-host-whitelist-enabled": true,
                    "rpc-host-whitelist": "localhost,127.0.0.1,::1",
                    "bind-address-ipv4": "0.0.0.0",
                    "bind-address-ipv6": "::",
                    "peer-port": 50001,
                    "peer-port-random-on-start": false,
                    "peer-limit-global": 800,
                    "peer-limit-per-torrent": 200,
                    "upload-slots-per-torrent": 4,
                    "download-queue-size": 8,
                    "cache-size-mb": 128,
                    "preallocation": 1,
                    "dht-enabled": true,
                    "pex-enabled": true,
                    "lpd-enabled": true,
                    "utp-enabled": true,
                    "message-level": 1,
                    "default-trackers": crate::trackers::join_for_transmission(&initial_trackers)
                });
                let _ = super::detect::write_private_file(
                    &settings_file,
                    serde_json::to_string_pretty(&settings).unwrap_or_default().as_bytes(),
                );
            }
            let started = if already {
                let tr_eng = crate::transmission::TransmissionClient::new(cfg.transmission.clone());
                tr_eng.sync_save_path().await;
                let _ = tr_eng.sync_trackers().await;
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
                            tr_probe.sync_save_path().await;
                            let _ = tr_probe.sync_trackers().await;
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
        } else if tcp_reachable(&tr_addr).await {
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
                message: "未检测到 Transmission，请在下载器管理中点击安装后重新启用".into(),
            });
        }
        }
    }

    // 4. Native Xunlei (无 Docker 本机直装)
    if cfg.xunlei.enabled {
        cfg.xunlei.save_path = resolve_writable_save_path(&cfg.xunlei.save_path, root_dir);
        if cfg.xunlei.url.trim().is_empty() {
            cfg.xunlei.url = "http://127.0.0.1:7070".into();
        }
        if !is_loopback_url(&cfg.xunlei.url) {
            let res = crate::xunlei::XunleiClient::new(cfg.xunlei.clone()).test_connection().await;
            results.push(remote_provision_result("xunlei", res));
        } else {
        let xl_port = extract_port(&cfg.xunlei.url, 7070);
        let xl_addr = format!("127.0.0.1:{xl_port}");
        let xl_bin = detect_engine_binary("xunlei");
        if let Some(bin) = xl_bin {
            let xl_data = base_dir.join("xunlei");
            let _ = std::fs::create_dir_all(&xl_data);
            let _ = std::fs::create_dir_all(&cfg.xunlei.save_path);
            let already = tcp_reachable(&xl_addr).await;
            let xl_port_str = xl_port.to_string();
            let xl_data_str = xl_data.to_string_lossy().into_owned();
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

                cmd.env("XL_DASHBOARD_IP", "127.0.0.1")
                    .env("XL_DASHBOARD_PORT", &xl_port_str)
                    .env("XL_DIR_DOWNLOAD", &cfg.xunlei.save_path)
                    .env("XL_DIR_DATA", &xl_data)
                    .env("XL_CHROOT", "/")
                    .env("XL_PREVENT_UPDATE", "true")
                    .env("XL_MODEL", "KoraFS")
                    .stdin(Stdio::null())
                    .stdout(Stdio::inherit())
                    .stderr(Stdio::inherit());

                match cmd.spawn() {
                    Ok(mut child) => {
                        // xlp -> launcher -> pan-cli 全链冷启动约需 8~14 秒，最长等待 20 秒并确认非 502
                        let probe_client = super::http_probe_client();
                        let probe_url = format!(
                            "http://127.0.0.1:{xl_port}/webman/3rdparty/pan-xunlei-com/index.cgi/device/now"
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
                                fail_detail = exit_st
                                    .code()
                                    .map(|c| format!("进程退出码 {c}（请通过 journalctl -u korafs 查看日志）"))
                                    .unwrap_or_else(|| "进程异常退出（请通过 journalctl -u korafs 查看日志）".into());
                                break;
                            }
                        }
                        if started {
                            tokio::spawn(async move {
                                let _ = child.wait().await;
                            });
                        } else {
                            let _ = child.kill().await;
                        }
                    }
                    Err(e) => {
                        fail_detail = format!("无法拉起进程: {e}");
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
                        "迅雷需要初始化 /usr/syno、/etc/synoinfo.conf 与 /var/packages 目录，请以 root 运行或配置免密 sudo（{fail_detail}）"
                    )
                } else if !fail_detail.is_empty() {
                    format!("迅雷启动失败：{fail_detail}")
                } else {
                    "迅雷启动超时（25 秒内未就绪），请通过 journalctl -u korafs 查看系统日志".into()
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
    }

    results
}


pub async fn apply_and_provision_enabled(
    cfg: &mut DownloadersConfig,
    root_dir: &str,
) -> Vec<ProvisionResult> {
    let mut pre_failed: Vec<ProvisionResult> = Vec::new();
    let targets = [
        ("qb", cfg.qbittorrent.enabled, cfg.qbittorrent.url.as_str(), extract_port(&cfg.qbittorrent.url, 8080)),
        ("aria2", cfg.aria2.enabled, cfg.aria2.rpc_url.as_str(), extract_port(&cfg.aria2.rpc_url, 6060)),
        ("transmission", cfg.transmission.enabled, cfg.transmission.rpc_url.as_str(), extract_port(&cfg.transmission.rpc_url, 9090)),
        ("xunlei", cfg.xunlei.enabled, cfg.xunlei.url.as_str(), extract_port(&cfg.xunlei.url, 7070)),
    ];

    for (engine, enabled, raw_url, port) in targets {
        if !enabled {
            continue;
        }
        if !raw_url.trim().is_empty() && !is_loopback_url(raw_url) {
            continue;
        }
        let has_bin = detect_engine_binary(engine).is_some();
        let port_up = if engine == "qb" {
            is_qb_http_service(&format!("http://127.0.0.1:{port}")).await
                || is_qb_http_service("http://127.0.0.1:8080").await
                || is_qb_http_service("http://127.0.0.1:8081").await
        } else {
            tcp_reachable(&format!("127.0.0.1:{port}")).await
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
            let p = extract_port(&cfg.qbittorrent.url, 8080);
            detect_engine_binary("qb").is_some()
                || is_qb_http_service(&format!("http://127.0.0.1:{p}")).await
                || is_qb_http_service("http://127.0.0.1:8080").await
                || is_qb_http_service("http://127.0.0.1:8081").await
        }
        "aria2" => {
            let p = extract_port(&cfg.aria2.rpc_url, 6060);
            detect_engine_binary("aria2").is_some()
                || tcp_reachable(&format!("127.0.0.1:{p}")).await
                || tcp_reachable("127.0.0.1:6060").await
        }
        "transmission" => {
            let p = extract_port(&cfg.transmission.rpc_url, 9090);
            detect_engine_binary("transmission").is_some()
                || tcp_reachable(&format!("127.0.0.1:{p}")).await
                || tcp_reachable("127.0.0.1:9090").await
        }
        "xunlei" => {
            let p = extract_port(&cfg.xunlei.url, 7070);
            detect_engine_binary("xunlei").is_some()
                || tcp_reachable(&format!("127.0.0.1:{p}")).await
                || tcp_reachable("127.0.0.1:7070").await
        }
        _ => false,
    };

    let mut install_note = String::new();
    if !already_installed {
        match install_or_upgrade_binary(engine, false).await {
            Ok(msg) => install_note = format!("{msg}；"),
            Err(e) => {
                install_note = format!("自动安装未完成（{e}），尝试连接本机已有服务；");
            }
        }
    }

    match engine {
        "qb" => {
            cfg.qbittorrent.enabled = true;
            if cfg.qbittorrent.url.trim().is_empty() || cfg.qbittorrent.url.contains(":8081") {
                cfg.qbittorrent.url = "http://127.0.0.1:8080".into();
            }
        }
        "aria2" => {
            cfg.aria2.enabled = true;
            if cfg.aria2.rpc_url.trim().is_empty() || cfg.aria2.rpc_url.contains(":6800") {
                cfg.aria2.rpc_url = "http://127.0.0.1:6060/jsonrpc".into();
            }
        }
        "transmission" => {
            cfg.transmission.enabled = true;
            if cfg.transmission.rpc_url.trim().is_empty() || cfg.transmission.rpc_url.contains(":9091") {
                cfg.transmission.rpc_url = "http://127.0.0.1:9090/transmission/rpc".into();
            }
        }
        "xunlei" => {
            cfg.xunlei.enabled = true;
            if cfg.xunlei.url.trim().is_empty() || cfg.xunlei.url.contains(":2345") {
                cfg.xunlei.url = "http://127.0.0.1:7070".into();
            }
        }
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
            message: format!("{install_note}未能完成自动配置"),
        }
    }
}

/// 直接更新指定下载器到最新版本（原地升级、无旧备份残留）
pub async fn update_engine(
    cfg: &mut DownloadersConfig,
    root_dir: &str,
    engine: &str,
) -> UpdateEngineResult {
    let before = inspect_single_status(engine, cfg, root_dir)
        .await
        .and_then(|s| s.installed_version);

    let is_upgrade = before.is_some();
    match install_or_upgrade_binary(engine, is_upgrade).await {
        Ok(msg) => {
            match engine {
                "qb" => {
                    cfg.qbittorrent.enabled = true;
                    if cfg.qbittorrent.url.trim().is_empty() || cfg.qbittorrent.url.contains(":8081") {
                        cfg.qbittorrent.url = "http://127.0.0.1:8080".into();
                    }
                    cfg.qbittorrent.save_path = resolve_writable_save_path(&cfg.qbittorrent.save_path, root_dir);
                }
                "aria2" => {
                    cfg.aria2.enabled = true;
                    if cfg.aria2.rpc_url.trim().is_empty() || cfg.aria2.rpc_url.contains(":6800") {
                        cfg.aria2.rpc_url = "http://127.0.0.1:6060/jsonrpc".into();
                    }
                    cfg.aria2.save_path = resolve_writable_save_path(&cfg.aria2.save_path, root_dir);
                }
                "transmission" => {
                    cfg.transmission.enabled = true;
                    if cfg.transmission.rpc_url.trim().is_empty() || cfg.transmission.rpc_url.contains(":9091") {
                        cfg.transmission.rpc_url = "http://127.0.0.1:9090/transmission/rpc".into();
                    }
                    cfg.transmission.save_path = resolve_writable_save_path(&cfg.transmission.save_path, root_dir);
                }
                "xunlei" => {
                    cfg.xunlei.enabled = true;
                    if cfg.xunlei.url.trim().is_empty() || cfg.xunlei.url.contains(":2345") {
                        cfg.xunlei.url = "http://127.0.0.1:7070".into();
                    }
                    cfg.xunlei.save_path = resolve_writable_save_path(&cfg.xunlei.save_path, root_dir);
                }
                _ => {}
            }
            let prov_list = auto_provision_enabled(cfg, root_dir).await;
            let prov_ok = prov_list
                .iter()
                .find(|r| r.engine == engine)
                .is_none_or(|r| r.ok);
            let after = inspect_single_status(engine, cfg, root_dir)
                .await
                .and_then(|s| s.installed_version);
            let upgraded = prov_ok && match (&before, &after) {
                (Some(b), Some(a)) => parse_semver_tuple(a) > parse_semver_tuple(b),
                (None, Some(_)) => true,
                (Some(_), None) => false,
                (None, None) => false,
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
                let fail_msg = if !prov_ok {
                    prov_list
                        .into_iter()
                        .find(|r| r.engine == engine)
                        .map(|r| r.message)
                        .unwrap_or_else(|| "下载器更新后未能正常启动".into())
                } else {
                    format!("当前软件源已是最新版本 (v{ver_s})，暂无更高版本可升级")
                };
                UpdateEngineResult {
                    engine: engine.to_string(),
                    ok: false,
                    old_version: before,
                    new_version: after,
                    message: fail_msg,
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
    let Ok(meta) = path.symlink_metadata() else {
        return;
    };
    let ok = if meta.file_type().is_dir() && !meta.file_type().is_symlink() {
        std::fs::remove_dir_all(path).is_ok()
    } else {
        std::fs::remove_file(path).is_ok()
    };
    if ok {
        removed.push(path.display().to_string());
    }
}

/// 彻底卸载单个下载器：停止进程、清除 ~/.local/bin 二进制、删除配置/会话/日志/缓存（免 root，绝不删除用户存储目录中的文件）
pub async fn uninstall_engine_host_only(engine: &str) -> UninstallEngineResult {
    let mut removed = Vec::new();
    let base_dir = state_root();
    let bin_dir = local_bin_dir();
    stop_engine_daemon(engine).await;

    match engine {
        "qb" => {
            remove_path_if_exists(&base_dir.join("qb"), &mut removed);
            remove_path_if_exists(&bin_dir.join("qbittorrent-nox"), &mut removed);
        }
        "aria2" => {
            for f in ["aria2.conf", "aria2.session", "aria2-history.json", "aria2-pending.json", "aria2.log", "aria2.pid"] {
                remove_path_if_exists(&base_dir.join(f), &mut removed);
            }
            remove_path_if_exists(&bin_dir.join("aria2c"), &mut removed);
        }
        "transmission" => {
            remove_path_if_exists(&base_dir.join("transmission"), &mut removed);
            remove_path_if_exists(&bin_dir.join("transmission-daemon"), &mut removed);
        }
        "xunlei" => {
            remove_path_if_exists(&base_dir.join("xunlei"), &mut removed);
            remove_path_if_exists(&base_dir.join("xlp-install-tmp"), &mut removed);
            remove_path_if_exists(&bin_dir.join("xlp"), &mut removed);
            remove_path_if_exists(&bin_dir.join("xunlei"), &mut removed);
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

    UninstallEngineResult {
        engine: engine.to_string(),
        ok: true,
        message: format!("{engine} 已卸载"),
        removed_items: removed,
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
            cfg.xunlei.save_path.clear();
        }
        _ => {}
    }
    res
}

fn prune_dir_if_empty(dir: &Path, removed: &mut Vec<String>) {
    if dir.is_dir()
        && let Ok(mut rd) = std::fs::read_dir(dir)
        && rd.next().is_none()
        && std::fs::remove_dir(dir).is_ok()
    {
        removed.push(dir.display().to_string());
    }
}

fn cleanup_home_downloader_residue(home: &Path, removed: &mut Vec<String>) {
    let config_dir = home.join(".config");
    let cache_dir = home.join(".cache");
    let local_dir = home.join(".local");
    let local_bin = local_dir.join("bin");

    remove_path_if_exists(&config_dir.join("korafs-downloaders"), removed);
    remove_path_if_exists(&config_dir.join("qBittorrent"), removed);
    remove_path_if_exists(&cache_dir.join("qBittorrent"), removed);
    for bin_name in ["qbittorrent-nox", "aria2c", "transmission-daemon", "xlp", "xunlei"] {
        remove_path_if_exists(&local_bin.join(bin_name), removed);
    }

    prune_dir_if_empty(&local_bin, removed);
    prune_dir_if_empty(&local_dir, removed);
    prune_dir_if_empty(&config_dir, removed);
    prune_dir_if_empty(&cache_dir, removed);
}

/// 供项目 CLI 卸载参数调用：彻底卸载全部 4 个下载器并清理当前用户及指定服务账号 HOME 下的全部残留
pub async fn uninstall_all_engines_cli_with_homes(extra_homes: &[PathBuf]) -> Vec<UninstallEngineResult> {
    let mut results = Vec::with_capacity(4);
    for engine in ["qb", "aria2", "transmission", "xunlei"] {
        results.push(uninstall_engine_host_only(engine).await);
    }

    let mut homes: Vec<PathBuf> = Vec::new();
    if let Ok(cur_home) = std::env::var("HOME") {
        let p = PathBuf::from(cur_home.trim());
        if !p.as_os_str().is_empty() {
            homes.push(p);
        }
    }
    for h in extra_homes {
        if !h.as_os_str().is_empty() && !homes.iter().any(|existing| existing == h) {
            homes.push(h.clone());
        }
    }

    let mut extra_removed = Vec::new();
    for h in &homes {
        cleanup_home_downloader_residue(h, &mut extra_removed);
    }
    let base_dir = state_root();
    remove_path_if_exists(&base_dir, &mut extra_removed);
    if !extra_removed.is_empty()
        && let Some(last) = results.last_mut()
    {
        last.removed_items.extend(extra_removed);
    }
    results
}


pub async fn cleanup_orphan_torrent_metadata(hub: &crate::hub::DownloaderHub) -> usize {
    let base_dir = state_root();
    let qb_fut = async {
        let qb = hub.qb().ok()?;
        let tasks = qb.list().await.ok()?;
        Some(tasks.into_iter().map(|t| t.id.trim().to_ascii_lowercase()).filter(|h| !h.is_empty()).collect::<std::collections::HashSet<String>>())
    };
    let tr_fut = async {
        let tr = hub.transmission().ok()?;
        let tasks = tr.list().await.ok()?;
        Some(tasks.into_iter().map(|t| t.id.trim().to_ascii_lowercase()).filter(|h| !h.is_empty()).collect::<std::collections::HashSet<String>>())
    };
    let xl_fut = async {
        let xl = hub.xunlei().ok()?;
        if !xl.auth_status().await.logged_in {
            return None;
        }
        let tasks = xl.list().await.ok()?;
        let xl_dir = hub.save_defaults().3;
        if xl_dir.trim().is_empty() {
            return None;
        }
        let mut live_hashes = std::collections::HashSet::new();
        let mut live_names = std::collections::HashSet::new();
        for t in tasks {
            if let Some(ih) = t.info_hash.map(|s| s.trim().to_ascii_lowercase()).filter(|s| !s.is_empty()) {
                live_hashes.insert(ih);
            }
            let n = t.name.trim().to_ascii_lowercase();
            if !n.is_empty() {
                live_names.insert(n);
            }
        }
        Some((std::path::PathBuf::from(xl_dir.trim()).join(".bt"), live_hashes, live_names))
    };
    let (qb_hashes, tr_hashes, xl_data) = tokio::join!(qb_fut, tr_fut, xl_fut);
    tokio::task::spawn_blocking(move || {
        let mut removed = 0usize;
        if let Some(live_hashes) = qb_hashes {
            let bt_backup = base_dir.join("qb").join("qBittorrent").join("data").join("BT_backup");
            removed += prune_orphan_meta_dir(&bt_backup, &live_hashes, &["torrent", "fastresume"], 600);
        }
        if let Some(live_hashes) = tr_hashes {
            let tr_base = base_dir.join("transmission");
            removed += prune_orphan_meta_dir(&tr_base.join("torrents"), &live_hashes, &["torrent"], 600);
            removed += prune_orphan_meta_dir(&tr_base.join("resume"), &live_hashes, &["resume"], 600);
        }
        if let Some((bt_dir, live_hashes, live_names)) = xl_data {
            removed += prune_orphan_xunlei_bt_dir(&bt_dir, &live_hashes, &live_names, 600);
        }
        removed
    })
    .await
    .unwrap_or(0)
}

pub(super) fn prune_orphan_xunlei_bt_dir(
    bt_dir: &std::path::Path,
    live_hashes: &std::collections::HashSet<String>,
    live_names: &std::collections::HashSet<String>,
    min_age_secs: u64,
) -> usize {
    let mut removed = 0usize;
    for (p, bytes) in crate::torrent::scan_torrent_files(bt_dir, 4 * 1024 * 1024) {
        let fname = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
        let is_live = crate::torrent::extract_torrent_info(&bytes, fname).is_some_and(|(ih, title)| {
            live_hashes.contains(&ih.to_ascii_lowercase())
                || live_names.contains(&title.trim().to_ascii_lowercase())
        });
        if is_live {
            continue;
        }
        let old_enough = std::fs::metadata(&p)
            .ok()
            .and_then(|meta| meta.modified().ok())
            .and_then(|mt| mt.elapsed().ok())
            .is_some_and(|el| el.as_secs() >= min_age_secs);
        if old_enough && std::fs::remove_file(&p).is_ok() {
            removed += 1;
        }
    }
    let _ = std::fs::remove_dir(bt_dir);
    removed
}

pub(super) fn prune_orphan_meta_dir(
    dir: &std::path::Path,
    live_hashes: &std::collections::HashSet<String>,
    allowed_exts: &[&str],
    min_age_secs: u64,
) -> usize {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return 0;
    };
    let mut removed = 0usize;
    for ent in rd.flatten() {
        let p = ent.path();
        if !p.is_file() {
            continue;
        }
        let Some(ext) = p.extension().and_then(|e| e.to_str()).map(|s| s.to_ascii_lowercase()) else {
            continue;
        };
        if !allowed_exts.iter().any(|&a| a == ext) {
            continue;
        }
        let Some(stem) = p.file_stem().and_then(|s| s.to_str()).map(|s| s.to_ascii_lowercase()) else {
            continue;
        };
        let is_live = live_hashes.iter().any(|h| {
            stem == *h || (h.len() >= 16 && stem.ends_with(&h[..16]))
        });
        if is_live {
            continue;
        }
        let old_enough = ent
            .metadata()
            .ok()
            .and_then(|md| md.modified().ok())
            .and_then(|mt| mt.elapsed().ok())
            .map(|el| el.as_secs() >= min_age_secs)
            .unwrap_or(false);
        if old_enough && std::fs::remove_file(&p).is_ok() {
            removed += 1;
        }
    }
    removed
}

