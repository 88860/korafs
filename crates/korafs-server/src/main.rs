mod routes;
mod security;
mod state;

use clap::Parser;
use korafs_core::{
    config::{Config, MountConfig},
    context::CoreState,
    db,
};
use socket2::{Domain, Protocol, Socket, Type};
use std::collections::HashSet;
use std::net::{IpAddr, Ipv6Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;
use tracing_subscriber::{layer::SubscriberExt, util::SubscriberInitExt};

#[derive(Parser, Debug)]
#[command(
    name = "korafs",
    version,
    about = "KoraFS File, Media, WebDAV & Download Server"
)]
struct Cli {
    /// Path to YAML configuration file (auto-initialized with loopback 127.0.0.1:8080 if missing)
    #[arg(short, long, default_value = "config.yaml")]
    config: String,
    /// Expose Web UI on all public IPv4/IPv6 network interfaces ([::] dual-stack); defaults to loopback 127.0.0.1
    #[arg(long)]
    public: bool,
    /// Override Web listening port (e.g. 9999)
    #[arg(short = 'p', long)]
    port: Option<u16>,
    /// Override full listen address (e.g. [::]:9999, 0.0.0.0:9999, or 127.0.0.1:8080)
    #[arg(short = 'l', long)]
    listen: Option<String>,
    /// Override managed root directory path (e.g. /mnt/data)
    #[arg(short = 'd', long = "dir")]
    dir: Option<String>,
    /// Configure administrator username and start server
    #[arg(short = 'u', long)]
    username: Option<String>,
    /// Configure administrator password
    #[arg(short = 'P', long)]
    password: Option<String>,
    /// Initialize administrator account and exit immediately
    #[arg(long)]
    init_admin: Option<String>,
    /// Cleanly uninstall KoraFS only (keeps installed downloaders & user storage files)
    #[arg(long)]
    uninstall: bool,
    /// Cleanly uninstall KoraFS AND all 4 downloaders with zero residue (keeps user storage files)
    #[arg(long)]
    uninstall_all: bool,
    /// Combine with --uninstall to also uninstall all 4 downloaders
    #[arg(long)]
    with_downloaders: bool,
    /// Skip interactive confirmation prompt when uninstalling
    #[arg(short = 'y', long)]
    yes: bool,
}

fn generate_random_password(len: usize) -> String {
    const CHARSET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz23456789";
    let mut buf = vec![0u8; len];
    let ok = std::fs::File::open("/dev/urandom")
        .and_then(|mut f| std::io::Read::read_exact(&mut f, &mut buf))
        .is_ok();
    if !ok {
        let mut seed = chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0) as u64
            ^ (std::process::id() as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        for b in &mut buf {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            *b = (seed >> 32) as u8;
        }
    }
    buf.into_iter()
        .map(|b| CHARSET[(b as usize) % CHARSET.len()] as char)
        .collect()
}

fn print_startup_summary(
    cfg: &Config,
    config_path: &str,
    bound_addr: SocketAddr,
    is_dual_stack: bool,
    admin_cred: Option<(&str, &str, bool)>,
) {
    let port = bound_addr.port();
    let mode_label = if is_dual_stack {
        "IPv4 + IPv6 双栈公开监听"
    } else if bound_addr.ip().is_loopback() {
        "仅本机回环（推荐配合 Nginx/Caddy 反代）"
    } else {
        "公开网络监听"
    };
    let access_url = if is_dual_stack {
        format!("http://[::]:{}  /  http://<服务器IP>:{}", port, port)
    } else {
        format!("http://{}", bound_addr)
    };
    let root_dir = cfg
        .mounts
        .first()
        .map(|m| m.path.display().to_string())
        .unwrap_or_else(|| "./data/files".into());

    let qb = &cfg.downloaders.qbittorrent;
    let qb_line = if qb.enabled && !qb.url.trim().is_empty() {
        format!(
            "已启用 | 地址: {} | 账号: {} | 密码: {} | 保存目录: {}",
            qb.url.trim(),
            if qb.username.trim().is_empty() {
                "(免密/本地)"
            } else {
                qb.username.trim()
            },
            if qb.password.trim().is_empty() {
                "(空/本地免密)"
            } else {
                qb.password.trim()
            },
            if qb.save_path.trim().is_empty() {
                "(默认)"
            } else {
                qb.save_path.trim()
            }
        )
    } else if qb.enabled {
        "已开启但未配置地址（请在 设置 → 下载器调用设置 中填写）".into()
    } else {
        "未启用".into()
    };

    let aria = &cfg.downloaders.aria2;
    let aria_line = if aria.enabled && !aria.rpc_url.trim().is_empty() {
        format!(
            "已启用 | RPC: {} | 密钥: {} | 保存目录: {}",
            aria.rpc_url.trim(),
            if aria.secret.trim().is_empty() {
                "(无)"
            } else {
                aria.secret.trim()
            },
            if aria.save_path.trim().is_empty() {
                "(默认)"
            } else {
                aria.save_path.trim()
            }
        )
    } else if aria.enabled {
        "已开启但未配置 RPC 地址（请在 设置 → 下载器调用设置 中填写）".into()
    } else {
        "未启用".into()
    };

    let webdav_line = if cfg.webdav.enabled {
        format!(
            "已启用 | 端口: {} | 账号: {} | 密码: {} | 目录: {} | 模式: {}",
            cfg.webdav.port,
            cfg.webdav.username.trim(),
            if cfg.webdav.password.trim().is_empty() {
                "(未设置)"
            } else {
                cfg.webdav.password.trim()
            },
            if cfg.webdav.root_dir.trim().is_empty() {
                root_dir.as_str()
            } else {
                cfg.webdav.root_dir.trim()
            },
            if cfg.webdav.readonly { "只读" } else { "读写" }
        )
    } else {
        "未启用".into()
    };

    println!("\n============================================================");
    println!("  KoraFS v{} 启动成功", env!("CARGO_PKG_VERSION"));
    println!("------------------------------------------------------------");
    println!("  监听模式 : {}", mode_label);
    println!("  访问地址 : {}", access_url);
    println!("  监听端口 : {}", port);
    println!("  托管目录 : {}", root_dir);
    println!("  配置文件 : {}", config_path);
    if let Some((user, pass, is_random)) = admin_cred {
        if is_random {
            println!("  管理员   : {}  |  随机密码: {}  (请妥善保存，可登录后修改)", user, pass);
        } else {
            println!("  管理员   : {}  |  密码: {}  (通过命令行参数配置)", user, pass);
        }
    } else {
        println!("  管理员   : 使用现有数据库账号登录");
    }
    println!("------------------------------------------------------------");
    let tr = &cfg.downloaders.transmission;
    let tr_line = if tr.enabled && !tr.rpc_url.trim().is_empty() {
        format!("已启用 | RPC: {} | 保存目录: {}", tr.rpc_url.trim(), if tr.save_path.trim().is_empty() { root_dir.as_str() } else { tr.save_path.trim() })
    } else if tr.enabled {
        "已开启（待应用自动配置）".into()
    } else {
        "未启用".into()
    };
    let xl = &cfg.downloaders.xunlei;
    let xl_line = if xl.enabled && !xl.url.trim().is_empty() {
        format!("已启用 | 本机地址: {} | 保存目录: {}", xl.url.trim(), if xl.save_path.trim().is_empty() { root_dir.as_str() } else { xl.save_path.trim() })
    } else if xl.enabled {
        "已开启（待应用自动配置）".into()
    } else {
        "未启用".into()
    };
    println!("  qBittorrent : {}", qb_line);
    println!("  aria2       : {}", aria_line);
    println!("  Transmission: {}", tr_line);
    println!("  迅雷    : {}", xl_line);
    println!("  WebDAV      : {}", webdav_line);
    println!("============================================================\n");
}

async fn upsert_admin(
    pool: &sqlx::SqlitePool,
    username: &str,
    password: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    let hash = korafs_auth::password::hash_password(password)?;
    let now = chrono::Utc::now().timestamp();
    sqlx::query(
        "INSERT INTO users (username, password_hash, role, root_dir, readonly, created_at) VALUES (?1,?2,'admin','',0,?3)
         ON CONFLICT(username) DO UPDATE SET password_hash=excluded.password_hash, role='admin', readonly=0",
    )
    .bind(username)
    .bind(&hash)
    .bind(now)
    .execute(pool)
    .await?;
    Ok(())
}

/// 绑定双栈或回环监听器：当配置为 0.0.0.0 / [::] 对公监听时，优先通过 socket2 开启 IPv4+IPv6 单套接字双栈监听
async fn bind_server_listener(
    listen_str: &str,
) -> std::io::Result<(tokio::net::TcpListener, SocketAddr, bool)> {
    let addr: SocketAddr = listen_str
        .parse()
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidInput, e))?;

    let want_dual_stack = match addr.ip() {
        IpAddr::V4(v4) => v4.is_unspecified(),
        IpAddr::V6(v6) => v6.is_unspecified(),
    };

    if want_dual_stack {
        let v6_addr = SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), addr.port());
        if let Ok(sock) = Socket::new(Domain::IPV6, Type::STREAM, Some(Protocol::TCP)) {
            let _ = sock.set_only_v6(false);
            let _ = sock.set_reuse_address(true);
            if sock.set_nonblocking(true).is_ok()
                && sock.bind(&v6_addr.into()).is_ok()
                && sock.listen(1024).is_ok()
                && let Ok(tk) = tokio::net::TcpListener::from_std(sock.into())
            {
                tracing::info!(
                    "KoraFS dual-stack listener bound on http://[::]:{} (IPv4 + IPv6)",
                    addr.port()
                );
                return Ok((tk, v6_addr, true));
            }
        }
    }

    let tk = tokio::net::TcpListener::bind(addr).await?;
    let local_addr = tk.local_addr().unwrap_or(addr);
    tracing::info!("KoraFS listening on http://{}", local_addr);
    Ok((tk, local_addr, false))
}

/// 7x24 小时长期稳定运行定期清理守护协程：自动清理过期分享、闲置直链、残留上传分片、临时暂存目录与限流缓存
fn spawn_janitor(core: CoreState) {
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(300)).await;
            let now = chrono::Utc::now().timestamp();

            // 1. 清理到期分享链接
            let _ = sqlx::query("DELETE FROM shares WHERE expires_at > 0 AND expires_at < ?1")
                .bind(now)
                .execute(&core.db)
                .await;

            // 2. 清理 24 小时无连接或超过 2 分钟未启动的直接下载 Ticket
            let _ = sqlx::query(
                "DELETE FROM direct_tickets WHERE (?1 - last_active_at) > 86400 OR (first_access_at IS NULL AND (?1 - created_at) > 120)",
            )
            .bind(now)
            .execute(&core.db)
            .await;

            // 3. 清理过期上传会话与残留分片目录 (.korafs_uploads)
            let _ = sqlx::query("DELETE FROM upload_sessions WHERE expires_at < ?1")
                .bind(now)
                .execute(&core.db)
                .await;

            let active_uploads: HashSet<String> =
                sqlx::query_scalar::<_, String>("SELECT id FROM upload_sessions")
                    .fetch_all(&core.db)
                    .await
                    .unwrap_or_default()
                    .into_iter()
                    .collect();

            for m in core.mounts.list_mounts() {
                let up_root = m.path.join(".korafs_uploads");
                if let Ok(mut rd) = tokio::fs::read_dir(&up_root).await {
                    while let Ok(Some(ent)) = rd.next_entry().await {
                        let id = ent.file_name().to_string_lossy().into_owned();
                        if !active_uploads.contains(&id) {
                            let stale = ent
                                .metadata()
                                .await
                                .ok()
                                .and_then(|md| md.modified().ok())
                                .and_then(|mt| mt.elapsed().ok())
                                .map(|el| el.as_secs() > 600)
                                .unwrap_or(true);
                            if stale {
                                let _ = tokio::fs::remove_dir_all(ent.path()).await;
                            }
                        }
                    }
                }
            }

            // 4. 清理超过 1 小时的孤儿临时目录 (.korafs_tmp_* / .korafs_trash_*)
            for m in core.mounts.list_mounts() {
                let root = m.path;
                let _ = tokio::task::spawn_blocking(move || {
                    korafs_fs::archive::remove_stale_tmp_artifacts(&root, 4, 3600);
                })
                .await;
            }

            // 5. 清理超过 24 小时的历史已完成/已取消/失败任务记录
            let _ = sqlx::query(
                "DELETE FROM tasks WHERE status IN ('done', 'failed', 'cancelled') AND updated_at < ?1",
            )
            .bind(now - 86400)
            .execute(&core.db)
            .await;

            // 6. 清理源文件已删除或无索引的孤立缩略图缓存
            korafs_core::db::sweep_orphan_thumbs(&core.db, &core.config.media.thumbs_dir).await;

            // 7. 清理超过 2 小时的孤儿 HLS 转码临时目录（防止异常退出残留）
            if let Ok(mut rd) = tokio::fs::read_dir(&core.config.media.hls_tmp_dir).await {
                while let Ok(Some(ent)) = rd.next_entry().await {
                    let stale = ent
                        .metadata()
                        .await
                        .ok()
                        .and_then(|md| md.modified().ok())
                        .and_then(|mt| mt.elapsed().ok())
                        .map(|el| el.as_secs() > 7200)
                        .unwrap_or(false);
                    if stale {
                        let _ = tokio::fs::remove_dir_all(ent.path()).await;
                    }
                }
            }

            // 8. 清理内存限流与去重缓存中的过期项，并触发 SQLite WAL 截断检查点防止 WAL 膨胀
            core.dl_dedup.retain(|_, ts| now - *ts < 60);
            core.login_limiter.retain(|_, (_, ts)| now - *ts < 600);
            core.link_limiter.retain(|_, (_, ts)| now - *ts < 300);
            let _ = sqlx::query("PRAGMA wal_checkpoint(TRUNCATE)").execute(&core.db).await;
        }
    });
}

#[tokio::main(flavor = "multi_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::registry()
        .with(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "korafs=info,tower_http=info".into()),
        )
        .with(tracing_subscriber::fmt::layer())
        .init();

    let cli = Cli::parse();
    if cli.uninstall || cli.uninstall_all {
        run_uninstall(&cli).await?;
        return Ok(());
    }
    let mut raw_cfg = Config::load_or_init(&cli.config)?;
    let mut cfg_mutated = false;

    if let Some(dir_str) = cli.dir.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        let dir_path = PathBuf::from(dir_str);
        std::fs::create_dir_all(&dir_path)?;
        if let Some(first) = raw_cfg.mounts.first_mut() {
            first.path = dir_path;
        } else {
            raw_cfg.mounts.push(MountConfig {
                name: "root".into(),
                path: dir_path,
                nginx_internal_prefix: "/_internal/root".into(),
                readonly: false,
            });
        }
        cfg_mutated = true;
    }

    if let Some(explicit_listen) = cli
        .listen
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        raw_cfg.server.listen = explicit_listen.to_string();
        cfg_mutated = true;
    } else if cli.public || cli.port.is_some() {
        let cur_addr = raw_cfg.server.listen.parse::<SocketAddr>().ok();
        let port = cli
            .port
            .or_else(|| cur_addr.map(|a| a.port()))
            .unwrap_or(8080);
        let host = if cli.public {
            "0.0.0.0".to_string()
        } else {
            cur_addr
                .map(|a| {
                    if a.is_ipv6() {
                        format!("[{}]", a.ip())
                    } else {
                        a.ip().to_string()
                    }
                })
                .unwrap_or_else(|| "127.0.0.1".into())
        };
        raw_cfg.server.listen = format!("{}:{}", host, port);
        cfg_mutated = true;
    }

    if cfg_mutated {
        let _ = raw_cfg.save(std::path::Path::new(&cli.config));
    }

    let cfg = Arc::new(raw_cfg);
    let pool = db::init_pool(&cfg.server.db_path).await?;

    if let Some(username) = cli.init_admin {
        let (password, is_random) = match cli.password {
            Some(p) if !p.is_empty() => (p, false),
            _ => (generate_random_password(16), true),
        };
        upsert_admin(&pool, username.trim(), &password).await?;
        if is_random {
            println!("Admin '{}' initialized with random password: {}", username.trim(), password);
        } else {
            tracing::info!("Admin '{}' initialized.", username);
        }
        return Ok(());
    }

    let mut startup_admin_cred: Option<(String, String, bool)> = None;
    if cli.username.is_some() || cli.password.is_some() {
        let uname = cli.username.unwrap_or_else(|| "admin".to_string());
        let (pw, is_random) = match cli.password {
            Some(p) if !p.is_empty() => (p, false),
            _ => (generate_random_password(16), true),
        };
        upsert_admin(&pool, uname.trim(), &pw).await?;
        tracing::info!("Admin '{}' configured via CLI.", uname.trim());
        startup_admin_cred = Some((uname.trim().to_string(), pw, is_random));
    } else {
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM users")
            .fetch_one(&pool)
            .await
            .unwrap_or(0);
        if count == 0 {
            let random_pw = generate_random_password(16);
            upsert_admin(&pool, "admin", &random_pw).await?;
            tracing::warn!(
                "First boot: initialized admin 'admin' with generated random password '{}'",
                random_pw
            );
            startup_admin_cred = Some(("admin".to_string(), random_pw, true));
        }
    }

    let app_state = state::AppState::new(cfg.clone(), PathBuf::from(&cli.config), pool);
    korafs_fs::archive::cleanup_stale_tasks(&app_state.core.db, &app_state.core.mounts).await;
    {
        let core_sweep = app_state.core.clone();
        tokio::spawn(async move {
            korafs_core::db::sweep_orphan_thumbs(&core_sweep.db, &core_sweep.config.media.thumbs_dir).await;
        });
    }
    korafs_media::hls::spawn_reaper(app_state.hls.clone());
    spawn_janitor(app_state.core.clone());

    if cfg.webdav.enabled {
        let default_root = app_state
            .core
            .mounts
            .list_mounts()
            .into_iter()
            .next()
            .map(|m| m.path)
            .unwrap_or_else(|| PathBuf::from("./data/files"));
        let st = app_state.webdav.reload(&cfg.webdav, default_root).await;
        tracing::info!(
            "WebDAV startup status on port {}: running={}, msg={}",
            st.port,
            st.running,
            st.message
        );
    }

    // 后台自动拉起已启用的本机下载器（含迅雷 xlp），机器重启后无需手动再次点“应用”
    {
        let dl_cfg = cfg.downloaders.clone();
        let any_enabled = dl_cfg.qbittorrent.enabled
            || dl_cfg.aria2.enabled
            || dl_cfg.transmission.enabled
            || dl_cfg.xunlei.enabled;
        if any_enabled {
            let boot_root = app_state
                .core
                .mounts
                .list_mounts()
                .into_iter()
                .next()
                .map(|m| m.path.to_string_lossy().into_owned())
                .unwrap_or_else(|| "./data/files".into());
            let core_boot = app_state.core.clone();
            let hub_boot = app_state.downloaders.clone();
            tokio::spawn(async move {
                let mut mutable_cfg = dl_cfg;
                let res = korafs_downloader::provision::auto_provision_enabled(&mut mutable_cfg, &boot_root).await;
                for item in &res {
                    tracing::info!(
                        "Downloader boot provision [{}]: ok={}, started={}, msg={}",
                        item.engine,
                        item.ok,
                        item.started,
                        item.message
                    );
                }
                {
                    let mut live = core_boot.live_config.write().await;
                    live.downloaders = mutable_cfg.clone();
                }
                hub_boot.reload(&mutable_cfg);
            });
        }
    }

    let app = routes::build_router(app_state.clone());
    let (listener, bound_addr, is_dual_stack) = bind_server_listener(&cfg.server.listen).await?;

    print_startup_summary(
        &cfg,
        &cli.config,
        bound_addr,
        is_dual_stack,
        startup_admin_cred
            .as_ref()
            .map(|(u, p, r)| (u.as_str(), p.as_str(), *r)),
    );

    axum::serve(listener, app)
        .with_graceful_shutdown(async move {
            let _ = tokio::signal::ctrl_c().await;
            app_state.hls.kill_all().await;
        })
        .await?;
    Ok(())
}


/// 彻底卸载 KoraFS（支持仅卸载项目或连同全部下载器一起卸载，绝不删除用户存储目录内的业务文件）
async fn run_uninstall(cli: &Cli) -> Result<(), Box<dyn std::error::Error>> {
    use std::io::Write;
    use std::path::Path;

    let include_downloaders = cli.uninstall_all || cli.with_downloaders;
    let mode_desc = if include_downloaders {
        "彻底卸载 KoraFS 项目 + 全部 4 个下载器（qBittorrent / aria2 / Transmission / 迅雷）"
    } else {
        "仅卸载 KoraFS 项目本身（保留已安装的下载器）"
    };

    println!("============================================================");
    println!("  KoraFS 零残留卸载向导");
    println!("  卸载模式 : {}", mode_desc);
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
    let cfg_path = PathBuf::from(&cli.config);
    let parsed_cfg: Option<Config> = if cfg_path.exists() {
        Config::load_or_init(&cli.config).ok()
    } else {
        None
    };

    // 1. 停止并移除 systemd 服务（系统级与用户级）
    let sys_unit = PathBuf::from("/etc/systemd/system/korafs.service");
    if sys_unit.exists() {
        let _ = tokio::process::Command::new("systemctl")
            .args(["disable", "--now", "korafs"])
            .status()
            .await;
        if std::fs::remove_file(&sys_unit).is_ok() {
            removed.push(sys_unit.display().to_string());
        } else {
            let _ = tokio::process::Command::new("sudo")
                .args(["-n", "rm", "-f", "/etc/systemd/system/korafs.service"])
                .status()
                .await;
            if !sys_unit.exists() {
                removed.push(sys_unit.display().to_string());
            }
        }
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
        println!("[1/4] 正在彻底卸载全部下载器（进程、系统包/二进制、配置与缓存）...");
        let dl_results = korafs_downloader::provision::uninstall_all_engines_cli().await;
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
        if !p.exists() && p.symlink_metadata().is_err() {
            return;
        }
        let ok = if p.is_dir() {
            std::fs::remove_dir_all(p).is_ok()
        } else {
            std::fs::remove_file(p).is_ok()
        };
        if ok {
            log.push(p.display().to_string());
        }
    };

    if let Some(ref cfg) = parsed_cfg {
        // SQLite 主库及 WAL/SHM
        let db_p = PathBuf::from(&cfg.server.db_path);
        rm_any(&db_p, &mut removed);
        rm_any(Path::new(&format!("{}-wal", db_p.display())), &mut removed);
        rm_any(Path::new(&format!("{}-shm", db_p.display())), &mut removed);

        // 缩略图与 HLS 临时转码目录
        rm_any(Path::new(&cfg.media.thumbs_dir), &mut removed);
        rm_any(Path::new(&cfg.media.hls_tmp_dir), &mut removed);

        // 仅清理挂载目录内的 KoraFS 隐藏临时目录（绝不触碰用户文件）
        for m in &cfg.mounts {
            rm_any(&m.path.join(".korafs_uploads"), &mut removed);
            if let Ok(rd) = std::fs::read_dir(&m.path) {
                for ent in rd.flatten() {
                    let fname = ent.file_name().to_string_lossy().into_owned();
                    if fname.starts_with(".korafs_tmp_") || fname.starts_with(".korafs_trash_") {
                        rm_any(&ent.path(), &mut removed);
                    }
                }
            }
        }

        // 若 data/files 为初始化生成的空目录则顺带清理，随后若 data 目录已空一并移除（有文件绝不删除）
        if let Some(db_parent) = db_p.parent() {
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

    // 删除配置文件本身
    rm_any(&cfg_path, &mut removed);

    // 4. 删除 KoraFS 自身二进制文件（Linux 允许卸载运行中的可执行文件，零残留）
    println!("[3/4] 正在移除 KoraFS 主程序二进制...");
    if let Ok(exe) = std::env::current_exe() {
        rm_any(&exe, &mut removed);
    }

    println!("[4/4] 卸载完成！共清理 {} 项：", removed.len());
    for item in &removed {
        println!("  ✓ {}", item);
    }
    println!("所有用户存储目录中的业务文件均已完整保留。");
    Ok(())
}
