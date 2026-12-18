use crate::state::AppState;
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

/// 当开启原生 HTTPS 且勾选自动跳转时，将明文 HTTP 请求 307 重定向到 HTTPS（保留方法/请求体；放行健康检查与 ACME HTTP-01 验证路径）
pub(crate) async fn https_redirect_middleware(
    State(state): State<AppState>,
    req: axum::extract::Request,
    next: middleware::Next,
) -> Response {
    let path = req.uri().path();
    if path == "/api/v1/health" || path.starts_with("/.well-known/acme-challenge/") {
        return next.run(req).await;
    }
    let peer = req.extensions().get::<korafs_core::context::RequestPeerInfo>().copied();
    let trusted = &state.core.config.server.trusted_proxies;
    let is_https = korafs_core::context::is_https_request_with_peer(req.headers(), peer.as_ref(), trusted);
    if !is_https {
        let tls_cfg = state.core.live_config.read().await.server.tls.clone();
        if tls_cfg.enabled && tls_cfg.redirect_http {
            let (active, active_port, _) = state.tls.status_snapshot().await;
            if active {
                let target_port = active_port.unwrap_or(if tls_cfg.https_port == 0 {
                    8443
                } else {
                    tls_cfg.https_port
                });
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
                    let host_only = if sanitized.starts_with('[') {
                        sanitized
                            .split(']')
                            .next()
                            .map(|h| format!("{h}]"))
                            .unwrap_or(sanitized)
                    } else {
                        sanitized.split(':').next().unwrap_or(&sanitized).to_string()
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
    let cfg = core.live_config.read().await;
    let tls = cfg.server.tls.clone();
    let trusted = &cfg.server.trusted_proxies;
    let cfg_dir = tls_config_dir(core);
    let cert_path = crate::tls::resolve_tls_path(&cfg_dir, &tls.cert_path, "cert.pem");
    let key_path = crate::tls::resolve_tls_path(&cfg_dir, &tls.key_path, "key.pem");
    let has_cert = cert_path.is_file();
    let has_key = key_path.is_file();
    let cert_info = if has_cert {
        crate::tls::read_cert_info_only(&cert_path)
    } else {
        None
    };
    let (active, active_port, last_error) = tls_mgr.status_snapshot().await;
    serde_json::json!({
        "enabled": tls.enabled,
        "https_port": if tls.https_port == 0 { 8443 } else { tls.https_port },
        "redirect_http": tls.redirect_http,
        "listen": cfg.server.listen,
        "has_cert": has_cert,
        "has_key": has_key,
        "active": active,
        "active_port": active_port,
        "last_error": last_error,
        "cert_info": cert_info,
        "detected_https": korafs_core::context::is_https_request_with_peer(headers, peer, trusted),
        "detected_via": korafs_core::context::detect_access_via(headers),
        "detected_host": korafs_core::context::extract_request_host(headers),
        "detected_client_ip": korafs_core::context::extract_client_ip_with_peer(headers, peer.map(|p| p.peer_ip), trusted),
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

    {
        let mut cfg = core.live_config.write().await;
        cfg.server.tls = next_tls;
        cfg.save(&core.config_path)
            .map_err(|e| AppError::Internal(format!("保存配置文件失败: {e}")))?;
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
    // 1. 先在内存中严格校验证书格式与公私钥匹配，不匹配绝不落盘
    let _ = crate::tls::validate_and_parse_pem(&req.cert_pem, &req.key_pem)?;

    let (listen_addr, next_tls) = {
        let cfg = core.live_config.read().await;
        let mut t = cfg.server.tls.clone();
        if let Some(en) = req.enabled {
            t.enabled = en;
        } else {
            t.enabled = true;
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
    let cert_path = crate::tls::resolve_tls_path(&cfg_dir, &next_tls.cert_path, "cert.pem");
    let key_path = crate::tls::resolve_tls_path(&cfg_dir, &next_tls.key_path, "key.pem");
    let prev_cert = std::fs::read_to_string(&cert_path).ok();
    let prev_key = std::fs::read_to_string(&key_path).ok();
    crate::tls::write_pem_files(&cert_path, &key_path, req.cert_pem.trim(), req.key_pem.trim())?;

    // 2. 热加载并立即启停 HTTPS 监听；若失败则回滚旧证书文件
    if let Err(e) = tls_mgr.apply_config(&cfg_dir, &listen_addr, &next_tls).await {
        if let (Some(pc), Some(pk)) = (prev_cert, prev_key) {
            let _ = crate::tls::write_pem_files(&cert_path, &key_path, &pc, &pk);
        }
        return Err(e);
    }

    {
        let mut cfg = core.live_config.write().await;
        cfg.server.tls = next_tls;
        cfg.save(&core.config_path)
            .map_err(|e| AppError::Internal(format!("保存配置文件失败: {e}")))?;
    }
    Ok(Json(build_tls_status_json(&core, &tls_mgr, &headers, peer.as_ref().map(|e| &e.0)).await))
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
        let detected = korafs_core::context::extract_request_host(&headers);
        if !detected.is_empty() {
            hosts.push(detected);
        }
        hosts.push("localhost".into());
        hosts.push("127.0.0.1".into());
    }
    let valid_days = req.valid_days.unwrap_or(3650);
    let (cert_pem, key_pem) = crate::tls::generate_self_signed_pem(&hosts, valid_days)?;
    let _ = crate::tls::validate_and_parse_pem(&cert_pem, &key_pem)?;

    let (listen_addr, next_tls) = {
        let cfg = core.live_config.read().await;
        let mut t = cfg.server.tls.clone();
        t.enabled = req.enabled.unwrap_or(true);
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
    let cert_path = crate::tls::resolve_tls_path(&cfg_dir, &next_tls.cert_path, "cert.pem");
    let key_path = crate::tls::resolve_tls_path(&cfg_dir, &next_tls.key_path, "key.pem");
    let prev_cert = std::fs::read_to_string(&cert_path).ok();
    let prev_key = std::fs::read_to_string(&key_path).ok();
    crate::tls::write_pem_files(&cert_path, &key_path, cert_pem.trim(), key_pem.trim())?;
    if let Err(e) = tls_mgr.apply_config(&cfg_dir, &listen_addr, &next_tls).await {
        if let (Some(pc), Some(pk)) = (prev_cert, prev_key) {
            let _ = crate::tls::write_pem_files(&cert_path, &key_path, &pc, &pk);
        }
        return Err(e);
    }

    {
        let mut cfg = core.live_config.write().await;
        cfg.server.tls = next_tls;
        cfg.save(&core.config_path)
            .map_err(|e| AppError::Internal(format!("保存配置文件失败: {e}")))?;
    }
    Ok(Json(build_tls_status_json(&core, &tls_mgr, &headers, peer.as_ref().map(|e| &e.0)).await))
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
    tls_mgr.stop().await;
    let cfg_dir = tls_config_dir(&core);
    {
        let mut cfg = core.live_config.write().await;
        let cert_path =
            crate::tls::resolve_tls_path(&cfg_dir, &cfg.server.tls.cert_path, "cert.pem");
        let key_path = crate::tls::resolve_tls_path(&cfg_dir, &cfg.server.tls.key_path, "key.pem");
        let _ = std::fs::remove_file(&cert_path);
        let _ = std::fs::remove_file(&key_path);
        cfg.server.tls.enabled = false;
        cfg.server.tls.redirect_http = false;
        cfg.save(&core.config_path)
            .map_err(|e| AppError::Internal(format!("保存配置文件失败: {e}")))?;
    }
    Ok(Json(build_tls_status_json(&core, &tls_mgr, &headers, peer.as_ref().map(|e| &e.0)).await))
}
