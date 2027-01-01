use axum::{
    body::Body,
    extract::State,
    http::{header, HeaderMap, StatusCode},
    middleware,
    response::Response,
    Extension, Json,
};
use korafs_auth::jwt::AuthUser;
use korafs_core::{
    context::{CoreState, RequestPeerInfo},
    error::AppError,
};
use serde::Deserialize;
use std::sync::Arc;

static TLS_OP_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// 当开启原生 HTTPS 且勾选自动跳转时，将明文 HTTP 请求 307 重定向到 HTTPS（保留方法/请求体；放行健康检查与 ACME HTTP-01 验证路径）
pub(crate) async fn https_redirect_middleware(
    State(core): State<CoreState>,
    State(tls): State<Arc<crate::tls::TlsManager>>,
    req: axum::extract::Request,
    next: middleware::Next,
) -> Response {
    let path = req.uri().path();
    if path == "/api/v1/health" || path.starts_with("/.well-known/acme-challenge/") {
        return next.run(req).await;
    }
    let peer = req.extensions().get::<korafs_core::context::RequestPeerInfo>().copied();
    let trusted = &core.config.server.trusted_proxies;
    let is_https = korafs_core::context::is_https_request_with_peer(req.headers(), peer.as_ref(), trusted);
    if !is_https && let Some(target_port) = tls.redirect_target_port() {
        let from_trusted_proxy = peer.is_some_and(|p| korafs_core::net::is_trusted_proxy_ip(p.peer_ip, trusted));
        let raw_host_hdr = if from_trusted_proxy {
            req.headers().get("x-forwarded-host").or_else(|| req.headers().get(header::HOST))
        } else {
            req.headers().get(header::HOST)
        };
        if let Some(sanitized) = raw_host_hdr
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.split(',').next())
            .and_then(korafs_core::context::sanitize_host_authority)
        {
            let stripped = korafs_core::context::strip_host_port(&sanitized);
            let host_only = if sanitized.starts_with('[') {
                format!("[{stripped}]")
            } else {
                stripped.to_string()
            };
            let authority = if target_port == 443 {
                host_only
            } else {
                format!("{host_only}:{target_port}")
            };
            let pq = req.uri().path_and_query().map(|x| x.as_str()).unwrap_or("/");
            let loc = format!("https://{authority}{pq}");
            if let Ok(resp) = Response::builder()
                .status(StatusCode::TEMPORARY_REDIRECT)
                .header(header::LOCATION, loc)
                .body(Body::empty())
            {
                return resp;
            }
        }
    }
    next.run(req).await
}

fn tls_config_dir(core: &CoreState) -> std::path::PathBuf {
    core.config_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from("."))
}

async fn build_tls_status_json(
    core: &CoreState,
    tls_mgr: &crate::tls::TlsManager,
    headers: &HeaderMap,
    peer: Option<&RequestPeerInfo>,
) -> serde_json::Value {
    let (tls, trusted, listen_addr) = {
        let cfg = core.live_config.read().await;
        (
            cfg.server.tls.clone(),
            cfg.server.trusted_proxies.clone(),
            cfg.server.listen.clone(),
        )
    };
    let cfg_dir = tls_config_dir(core);
    let cert_path = crate::tls::resolve_tls_path(&cfg_dir, &tls.cert_path, "cert.pem");
    let key_path = crate::tls::resolve_tls_path(&cfg_dir, &tls.key_path, "key.pem");
    let (has_cert, has_key, cert_info) = tokio::task::spawn_blocking(move || {
        let hc = cert_path.is_file();
        let hk = key_path.is_file();
        let ci = if hc {
            crate::tls::read_cert_info_only(&cert_path)
        } else {
            None
        };
        (hc, hk, ci)
    })
    .await
    .unwrap_or((false, false, None));
    let (active, active_port, last_error) = tls_mgr.status_snapshot().await;
    serde_json::json!({
        "enabled": tls.enabled,
        "https_port": if tls.https_port == 0 { 8443 } else { tls.https_port },
        "redirect_http": tls.redirect_http,
        "listen": listen_addr,
        "has_cert": has_cert,
        "has_key": has_key,
        "active": active,
        "active_port": active_port,
        "last_error": last_error,
        "cert_info": cert_info,
        "detected_https": korafs_core::context::is_https_request_with_peer(headers, peer, &trusted),
        "detected_via": korafs_core::context::detect_access_via_with_peer(headers, peer, &trusted),
        "detected_host": korafs_core::context::extract_request_host_with_peer(headers, peer, &trusted),
        "detected_client_ip": korafs_core::context::extract_client_ip_with_peer(headers, peer.map(|p| p.peer_ip), &trusted),
    })
}

pub(crate) async fn get_tls_settings(
    user: AuthUser,
    headers: HeaderMap,
    peer: Option<Extension<RequestPeerInfo>>,
    State(core): State<CoreState>,
    State(tls_mgr): State<Arc<crate::tls::TlsManager>>,
) -> Result<Json<serde_json::Value>, AppError> {
    if !user.is_admin() {
        return Err(AppError::Forbidden("仅管理员可查看 HTTPS 证书配置".into()));
    }
    Ok(Json(build_tls_status_json(&core, &tls_mgr, &headers, peer.as_ref().map(|e| &e.0)).await))
}

#[derive(Deserialize)]
pub(crate) struct UpdateTlsReq {
    enabled: Option<bool>,
    https_port: Option<u16>,
    redirect_http: Option<bool>,
}

async fn save_tls_config(
    core: &CoreState,
    next_tls: korafs_core::config::TlsConfig,
) -> Result<(), AppError> {
    let _cfg_guard = super::config_write_lock().lock().await;
    let mut next_cfg = core.live_config.read().await.clone();
    next_cfg.server.tls = next_tls.clone();
    let cfg_path = core.config_path.clone();
    let to_save = next_cfg.clone();
    tokio::task::spawn_blocking(move || to_save.save(&cfg_path))
        .await
        .map_err(|e| AppError::Internal(format!("保存配置文件任务异常: {e}")))?
        .map_err(|e| AppError::Internal(format!("保存配置文件失败: {e}")))?;
    core.live_config.write().await.server.tls = next_tls;
    Ok(())
}

struct TlsCertOptions {
    enabled: bool,
    https_port: Option<u16>,
    redirect_http: Option<bool>,
}

async fn persist_and_apply_tls_cert(
    core: &CoreState,
    tls_mgr: &crate::tls::TlsManager,
    headers: &HeaderMap,
    peer: Option<&RequestPeerInfo>,
    cert_pem: &str,
    key_pem: &str,
    opts: TlsCertOptions,
) -> Result<Json<serde_json::Value>, AppError> {
    let (listen_addr, next_tls) = {
        let cfg = core.live_config.read().await;
        let mut t = cfg.server.tls.clone();
        t.enabled = opts.enabled;
        if let Some(port) = opts.https_port {
            if port == 0 {
                return Err(AppError::BadRequest("HTTPS 端口范围必须为 1–65535".into()));
            }
            t.https_port = port;
        }
        if let Some(red) = opts.redirect_http {
            t.redirect_http = red;
        }
        (cfg.server.listen.clone(), t)
    };

    let cfg_dir = tls_config_dir(core);
    let cert_path = crate::tls::resolve_tls_path(&cfg_dir, &next_tls.cert_path, "cert.pem");
    let key_path = crate::tls::resolve_tls_path(&cfg_dir, &next_tls.key_path, "key.pem");
    let prev_cert = tokio::fs::read_to_string(&cert_path).await.ok();
    let prev_key = tokio::fs::read_to_string(&key_path).await.ok();
    let (cp_w, kp_w, cert_s, key_s) = (
        cert_path.clone(),
        key_path.clone(),
        cert_pem.trim().to_string(),
        key_pem.trim().to_string(),
    );
    tokio::task::spawn_blocking(move || crate::tls::write_pem_files(&cp_w, &kp_w, &cert_s, &key_s))
        .await
        .map_err(|e| AppError::Internal(e.to_string()))??;

    // 热加载并立即启停 HTTPS 监听；若失败则回滚旧证书文件（先前不存在时清理新建文件）
    if let Err(e) = tls_mgr.apply_config(&cfg_dir, &listen_addr, &next_tls).await {
        match (prev_cert, prev_key) {
            (Some(pc), Some(pk)) => {
                let (cp_r, kp_r) = (cert_path.clone(), key_path.clone());
                let _ = tokio::task::spawn_blocking(move || crate::tls::write_pem_files(&cp_r, &kp_r, &pc, &pk)).await;
            }
            _ => {
                let _ = tokio::fs::remove_file(&cert_path).await;
                let _ = tokio::fs::remove_file(&key_path).await;
            }
        }
        return Err(e);
    }

    if let Err(e) = save_tls_config(core, next_tls).await {
        let prev_tls = core.live_config.read().await.server.tls.clone();
        let _ = tls_mgr.apply_config(&cfg_dir, &listen_addr, &prev_tls).await;
        return Err(e);
    }
    Ok(Json(build_tls_status_json(core, tls_mgr, headers, peer).await))
}

pub(crate) async fn update_tls_settings(
    user: AuthUser,
    headers: HeaderMap,
    peer: Option<Extension<RequestPeerInfo>>,
    State(core): State<CoreState>,
    State(tls_mgr): State<Arc<crate::tls::TlsManager>>,
    Json(req): Json<UpdateTlsReq>,
) -> Result<Json<serde_json::Value>, AppError> {
    if !user.is_admin() {
        return Err(AppError::Forbidden("仅管理员可修改 HTTPS 配置".into()));
    }
    let _op_guard = TLS_OP_LOCK.lock().await;
    let (listen_addr, next_tls) = {
        let cfg = core.live_config.read().await;
        let mut t = cfg.server.tls.clone();
        if let Some(en) = req.enabled {
            t.enabled = en;
        }
        if let Some(port) = req.https_port {
            if port == 0 {
                return Err(AppError::BadRequest("HTTPS 端口范围必须为 1–65535".into()));
            }
            t.https_port = port;
        }
        if let Some(red) = req.redirect_http {
            t.redirect_http = red;
        }
        (cfg.server.listen.clone(), t)
    };

    let cfg_dir = tls_config_dir(&core);
    // 先校验并应用（若开启但证书无效/端口冲突则直接报错，不破坏旧配置）
    tls_mgr.apply_config(&cfg_dir, &listen_addr, &next_tls).await?;
    if let Err(e) = save_tls_config(&core, next_tls).await {
        let prev_tls = core.live_config.read().await.server.tls.clone();
        let _ = tls_mgr.apply_config(&cfg_dir, &listen_addr, &prev_tls).await;
        return Err(e);
    }
    Ok(Json(build_tls_status_json(&core, &tls_mgr, &headers, peer.as_ref().map(|e| &e.0)).await))
}

#[derive(Deserialize)]
pub(crate) struct UploadTlsCertReq {
    cert_pem: String,
    key_pem: String,
    enabled: Option<bool>,
    https_port: Option<u16>,
    redirect_http: Option<bool>,
}

pub(crate) async fn upload_tls_cert(
    user: AuthUser,
    headers: HeaderMap,
    peer: Option<Extension<RequestPeerInfo>>,
    State(core): State<CoreState>,
    State(tls_mgr): State<Arc<crate::tls::TlsManager>>,
    Json(req): Json<UploadTlsCertReq>,
) -> Result<Json<serde_json::Value>, AppError> {
    if !user.is_admin() {
        return Err(AppError::Forbidden("仅管理员可导入 HTTPS 证书".into()));
    }
    if req.cert_pem.trim().is_empty() || req.key_pem.trim().is_empty() {
        return Err(AppError::BadRequest(
            "请同时提供证书（PEM/CRT）和私钥（KEY）内容".into(),
        ));
    }
    let (cp_val, kp_val) = (req.cert_pem.clone(), req.key_pem.clone());
    tokio::task::spawn_blocking(move || crate::tls::validate_and_parse_pem(&cp_val, &kp_val))
        .await
        .map_err(|e| AppError::Internal(e.to_string()))??;
    let _op_guard = TLS_OP_LOCK.lock().await;
    persist_and_apply_tls_cert(
        &core,
        &tls_mgr,
        &headers,
        peer.as_ref().map(|e| &e.0),
        &req.cert_pem,
        &req.key_pem,
        TlsCertOptions {
            enabled: req.enabled.unwrap_or(true),
            https_port: req.https_port,
            redirect_http: req.redirect_http,
        },
    )
    .await
}

#[derive(Deserialize)]
pub(crate) struct SelfSignedTlsReq {
    #[serde(default)]
    hosts: Vec<String>,
    valid_days: Option<u32>,
    enabled: Option<bool>,
    https_port: Option<u16>,
    redirect_http: Option<bool>,
}

pub(crate) async fn generate_self_signed_tls_cert(
    user: AuthUser,
    headers: HeaderMap,
    peer: Option<Extension<RequestPeerInfo>>,
    State(core): State<CoreState>,
    State(tls_mgr): State<Arc<crate::tls::TlsManager>>,
    Json(req): Json<SelfSignedTlsReq>,
) -> Result<Json<serde_json::Value>, AppError> {
    if !user.is_admin() {
        return Err(AppError::Forbidden("仅管理员可签发自签名 HTTPS 证书".into()));
    }
    let mut hosts = req.hosts;
    if hosts.iter().all(|h| h.trim().is_empty()) {
        let trusted = core.live_config.read().await.server.trusted_proxies.clone();
        let detected = korafs_core::context::extract_request_host_with_peer(
            &headers,
            peer.as_ref().map(|e| &e.0),
            &trusted,
        );
        if !detected.is_empty() {
            hosts.push(detected);
        }
        hosts.push("localhost".into());
        hosts.push("127.0.0.1".into());
    }
    let valid_days = req.valid_days.unwrap_or(3650);
    let (cert_pem, key_pem) = tokio::task::spawn_blocking(move || {
        let pair = crate::tls::generate_self_signed_pem(&hosts, valid_days)?;
        let _ = crate::tls::validate_and_parse_pem(&pair.0, &pair.1)?;
        Ok::<_, AppError>(pair)
    })
    .await
    .map_err(|e| AppError::Internal(e.to_string()))??;
    let _op_guard = TLS_OP_LOCK.lock().await;
    persist_and_apply_tls_cert(
        &core,
        &tls_mgr,
        &headers,
        peer.as_ref().map(|e| &e.0),
        &cert_pem,
        &key_pem,
        TlsCertOptions {
            enabled: req.enabled.unwrap_or(true),
            https_port: req.https_port,
            redirect_http: req.redirect_http,
        },
    )
    .await
}

pub(crate) async fn reload_tls_cert(
    user: AuthUser,
    headers: HeaderMap,
    peer: Option<Extension<RequestPeerInfo>>,
    State(core): State<CoreState>,
    State(tls_mgr): State<Arc<crate::tls::TlsManager>>,
) -> Result<Json<serde_json::Value>, AppError> {
    if !user.is_admin() {
        return Err(AppError::Forbidden("仅管理员可热重载 HTTPS 证书".into()));
    }
    let _op_guard = TLS_OP_LOCK.lock().await;
    let (listen_addr, tls_cfg) = {
        let cfg = core.live_config.read().await;
        (cfg.server.listen.clone(), cfg.server.tls.clone())
    };
    let cfg_dir = tls_config_dir(&core);
    tls_mgr.apply_config(&cfg_dir, &listen_addr, &tls_cfg).await?;
    Ok(Json(build_tls_status_json(&core, &tls_mgr, &headers, peer.as_ref().map(|e| &e.0)).await))
}

pub(crate) async fn delete_tls_cert(
    user: AuthUser,
    headers: HeaderMap,
    peer: Option<Extension<RequestPeerInfo>>,
    State(core): State<CoreState>,
    State(tls_mgr): State<Arc<crate::tls::TlsManager>>,
) -> Result<Json<serde_json::Value>, AppError> {
    if !user.is_admin() {
        return Err(AppError::Forbidden("仅管理员可删除 HTTPS 证书".into()));
    }
    let _op_guard = TLS_OP_LOCK.lock().await;
    tls_mgr.stop().await;
    let cfg_dir = tls_config_dir(&core);
    let mut next_tls = core.live_config.read().await.server.tls.clone();
    let cert_path = crate::tls::resolve_tls_path(&cfg_dir, &next_tls.cert_path, "cert.pem");
    let key_path = crate::tls::resolve_tls_path(&cfg_dir, &next_tls.key_path, "key.pem");
    let managed_tls_dir = cfg_dir.join("data").join("tls");
    let managed_canon = managed_tls_dir.canonicalize().ok();
    for p in [&cert_path, &key_path] {
        if let (Some(mc), Ok(pc)) = (managed_canon.as_ref(), p.canonicalize())
            && pc.starts_with(mc)
        {
            let _ = tokio::fs::remove_file(p).await;
        }
    }
    next_tls.enabled = false;
    next_tls.redirect_http = false;
    save_tls_config(&core, next_tls).await?;
    Ok(Json(build_tls_status_json(&core, &tls_mgr, &headers, peer.as_ref().map(|e| &e.0)).await))
}
