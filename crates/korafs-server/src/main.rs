mod cli;
mod janitor;
mod routes;
mod security;
mod state;
mod storage_owner;
mod tls;
mod uninstall;

use clap::Parser;
use cli::{
    Cli, generate_random_password, parse_init_admin_spec, print_startup_summary, upsert_admin,
};
use korafs_core::{
    config::{Config, MountConfig},
    db,
};
use socket2::{Domain, Protocol, Socket, Type};
use std::net::{IpAddr, Ipv6Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;
use tracing_subscriber::{layer::SubscriberExt, util::SubscriberInitExt};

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
                tracing::info!("KoraFS listener bound on http://[::]:{}", addr.port());
                let local_addr = tk.local_addr().unwrap_or(v6_addr);
                return Ok((tk, local_addr, true));
            }
        }
    }

    let tk = tokio::net::TcpListener::bind(addr).await?;
    let local_addr = tk.local_addr().unwrap_or(addr);
    tracing::info!("KoraFS listening on http://{}", local_addr);
    Ok((tk, local_addr, false))
}

pub(crate) static UPDATE_RESTART_REQUESTED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::registry()
        .with(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "korafs=info,tower_http=info".into()),
        )
        .with(tracing_subscriber::fmt::layer())
        .init();

    let cli = Cli::parse();
    // 阻塞型特权子命令直接在单线程进程内执行，避免拉起多线程 Tokio 运行时
    if let Some(account) = cli.own_storage.as_deref() {
        match storage_owner::run(std::path::Path::new(&cli.config), account)? {}
    }
    if let Some(account) = cli.secure_runtime.as_deref() {
        storage_owner::secure_runtime_files(std::path::Path::new(&cli.config), account)?;
        return Ok(());
    }
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let exit_code = rt.block_on(async_main(cli))?;
    drop(rt);
    if exit_code != 0 {
        std::process::exit(exit_code);
    }
    Ok(())
}

async fn async_main(cli: Cli) -> Result<i32, Box<dyn std::error::Error>> {
    if cli.uninstall || cli.uninstall_all {
        uninstall::run_uninstall(&cli).await?;
        return Ok(0);
    }
    let mut raw_cfg = Config::load_or_init(&cli.config)?;
    let mut cfg_mutated = false;
    if cli.disable_tls && raw_cfg.server.tls.enabled {
        raw_cfg.server.tls.enabled = false;
        cfg_mutated = true;
        tracing::warn!("--disable-tls specified: native HTTPS listener has been disabled.");
    }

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
            .unwrap_or(8090);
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
        raw_cfg.server.listen = format!("{host}:{port}");
        cfg_mutated = true;
    }

    if cfg_mutated
        && let Err(e) = raw_cfg.save(std::path::Path::new(&cli.config))
    {
        tracing::error!("Failed to save mutated config '{}': {}", cli.config, e);
    }

    let cfg = Arc::new(raw_cfg);
    let pool = db::init_pool(&cfg.server.db_path).await?;

    if let Some(raw_spec) = cli.init_admin {
        korafs_downloader::provision::prepare_xunlei_dsm_env_if_root().await;
        let (username, inline_pass) = parse_init_admin_spec(&raw_spec);
        let (password, is_random) = match cli
            .password
            .filter(|p| !p.is_empty())
            .or_else(|| std::env::var("KORAFS_ADMIN_PASSWORD").ok().filter(|p| !p.is_empty()))
            .or(inline_pass)
        {
            Some(p) => (p, false),
            None => (generate_random_password(16), true),
        };
        upsert_admin(&pool, &username, &password).await?;
        if is_random {
            println!(
                "Admin '{username}' initialized with random password: {password}"
            );
        } else {
            tracing::info!("Admin '{}' initialized.", username);
        }
        return Ok(0);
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
            .await?;
        if count == 0 {
            let random_pw = generate_random_password(16);
            upsert_admin(&pool, "admin", &random_pw).await?;
            tracing::warn!("First boot: initialized default admin account 'admin' (password printed to stdout only)");
            startup_admin_cred = Some(("admin".to_string(), random_pw, true));
        }
    }

    // 启动时自动确保所有已配置挂载目录存在并校验当前运行用户的写权限
    for m in &cfg.mounts {
        if !m.path.exists() {
            let _ = std::fs::create_dir_all(&m.path);
        }
        if !m.readonly && !korafs_downloader::provision::is_dir_writable(&m.path) {
            tracing::warn!(
                "Mount '{}' ({}) is NOT writable by the current OS user! Admin file/hide/download writes will fail until ownership is fixed (e.g. sudo chown -R $(whoami) '{}')",
                m.name,
                m.path.display(),
                m.path.display()
            );
        }
    }

    let app_state = state::AppState::new(cfg.clone(), PathBuf::from(&cli.config), pool);
    korafs_fs::tasks::cleanup_stale_tasks(&app_state.core.db, &app_state.core.mounts).await;
    korafs_media::hls::spawn_reaper(app_state.hls.clone(), app_state.core.clone());
    korafs_media::thumb::spawn_background_backfill(
        app_state.core.clone(),
        app_state.thumbs.clone(),
        app_state.hls.clone(),
    );
    janitor::spawn_active_download_sync(
        app_state.downloaders.clone(),
        app_state.thumbs.clone(),
        app_state.core.shutdown_token.clone(),
    );
    janitor::spawn_janitor(
        app_state.core.clone(),
        app_state.downloaders.clone(),
        app_state.hls.clone(),
    );
    tokio::spawn(async {
        let _ = korafs_downloader::trackers::fetch_latest_trackers().await;
    });
    {
        let ff_bin = cfg.media.ffmpeg_bin.clone();
        let hw_req = cfg.media.hwaccel.clone();
        tokio::task::spawn_blocking(move || {
            let _ = korafs_media::hwaccel::detect_hw_pipeline(&ff_bin, &hw_req);
        });
    }

    if cfg.webdav.enabled {
        let default_root = app_state
            .core
            .mounts
            .list_mounts()
            .into_iter()
            .next()
            .map(|m| m.path)
            .unwrap_or_else(|| PathBuf::from("./data/files"));
        let st = app_state
            .webdav
            .reload(
                &cfg.webdav,
                default_root,
                app_state.core.db.clone(),
                cfg.media.thumbs_dir.clone(),
            )
            .await;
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
                let _op_guard = routes::downloaders::downloader_op_lock().lock().await;
                let mut mutable_cfg = core_boot.live_config.read().await.downloaders.clone();
                let prev_a2_secret = mutable_cfg.aria2.secret.clone();
                let res = korafs_downloader::provision::auto_provision_enabled(
                    &mut mutable_cfg,
                    &boot_root,
                )
                .await;
                for item in &res {
                    tracing::info!(
                        "Downloader boot provision [{}]: ok={}, started={}, msg={}",
                        item.engine,
                        item.ok,
                        item.started,
                        item.message
                    );
                }
                let _cfg_guard = routes::config_write_lock().lock().await;
                let cfg_to_save = {
                    let mut live = core_boot.live_config.write().await;
                    live.downloaders = mutable_cfg.clone();
                    if mutable_cfg.aria2.secret != prev_a2_secret
                        && !mutable_cfg.aria2.secret.trim().is_empty()
                    {
                        Some(live.clone())
                    } else {
                        None
                    }
                };
                if let Some(snapshot) = cfg_to_save {
                    let cfg_path = core_boot.config_path.clone();
                    match tokio::task::spawn_blocking(move || snapshot.save(&cfg_path)).await {
                        Ok(Ok(())) => {}
                        Ok(Err(e)) => {
                            tracing::warn!("Failed to persist generated aria2 secret to config.yaml: {}", e);
                        }
                        Err(e) => {
                            tracing::warn!("Config save task panicked: {}", e);
                        }
                    }
                }
                drop(_cfg_guard);
                hub_boot.reload(&mutable_cfg);
            });
        }
    }

    let app = routes::build_router(app_state.clone());
    app_state.tls.set_router(app.clone());
    if cfg.server.tls.enabled {
        let cfg_dir = PathBuf::from(&cli.config)
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."));
        match app_state
            .tls
            .apply_config(&cfg_dir, &cfg.server.listen, &cfg.server.tls)
            .await
        {
            Ok(Some(info)) => {
                tracing::info!(
                    "Native HTTPS enabled on port {} (CN={}, expires={})",
                    cfg.server.tls.https_port,
                    info.subject_cn,
                    info.not_after
                );
            }
            Ok(None) => {}
            Err(e) => {
                tracing::error!(
                    "Failed to start native HTTPS listener (falling back to HTTP): {}",
                    e
                );
            }
        }
    }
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

    let http_app = app.layer(axum::middleware::from_fn(
        |connect_info: axum::extract::ConnectInfo<SocketAddr>,
         mut req: axum::extract::Request,
         next: axum::middleware::Next| async move {
            // 明文 HTTP 端口强制剥离外部可能伪造的内部直连 TLS 标记，并注入真实 TCP 对端信息
            req.headers_mut().remove("x-korafs-direct-tls");
            req.extensions_mut().insert(korafs_core::context::RequestPeerInfo {
                peer_ip: connect_info.0.ip(),
                is_direct_tls: false,
            });
            next.run(req).await
        },
    ));

    axum::serve(
        listener,
        http_app.into_make_service_with_connect_info::<SocketAddr>(),
    )
        .with_graceful_shutdown(async move {
            let shutdown_tok = app_state.core.shutdown_token.clone();
            tokio::select! {
                _ = shutdown_signal() => {}
                _ = shutdown_tok.cancelled() => {}
            }
            app_state.core.shutdown_token.cancel();
            let a2_cfg = app_state
                .core
                .live_config
                .read()
                .await
                .downloaders
                .aria2
                .clone();
            if a2_cfg.enabled && !a2_cfg.rpc_url.trim().is_empty() {
                let a2 = korafs_downloader::aria2::Aria2Engine::new(a2_cfg);
                let _ = tokio::time::timeout(std::time::Duration::from_secs(2), a2.flush_state())
                    .await;
            }
            app_state.webdav.stop().await;
            app_state.tls.stop().await;
            app_state.hls.kill_all().await;
            tokio::time::sleep(std::time::Duration::from_millis(150)).await;
            let _ = sqlx::query("PRAGMA wal_checkpoint(TRUNCATE)")
                .execute(&app_state.core.db)
                .await;
        })
        .await?;
    Ok(if UPDATE_RESTART_REQUESTED.load(std::sync::atomic::Ordering::Acquire) { 75 } else { 0 })
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut sig) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            sig.recv().await;
        } else {
            std::future::pending::<()>().await;
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {}
        _ = terminate => {}
    }
}
