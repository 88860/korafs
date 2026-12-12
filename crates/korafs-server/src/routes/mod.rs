pub mod static_assets;

use crate::security::security_middleware;
use crate::state::AppState;
use axum::{
    body::{Body, Bytes},
    extract::{DefaultBodyLimit, Path, Query, State},
    http::{header, HeaderMap, StatusCode},
    middleware,
    response::Response,
    routing::{delete, get, post, put},
    Json, Router,
};
use korafs_auth::jwt::AuthUser;
use korafs_core::{
    config::WebDavConfig,
    context::{resolve_dynamic_base_url, CoreState},
    error::AppError,
};
use korafs_downloader::{
    aria2::Aria2Engine,
    hub::DownloaderHub,
    qb::QbEngine,
    transmission::TransmissionClient,
    xunlei::XunleiClient,
};
use korafs_fs::webdav::WebDavManager;
use serde::Deserialize;
use std::sync::Arc;
use tower_http::compression::{
    predicate::{NotForContentType, Predicate},
    CompressionLayer,
};
use tower_http::trace::TraceLayer;

#[derive(Clone, Copy, Default)]
struct KoraCompressPredicate;

impl Predicate for KoraCompressPredicate {
    fn should_compress<B: axum::body::HttpBody>(&self, response: &axum::http::Response<B>) -> bool {
        if response.status() == StatusCode::PARTIAL_CONTENT
            || response.headers().contains_key(header::CONTENT_RANGE)
        {
            return false;
        }
        if let Some(cc) = response.headers().get(header::CACHE_CONTROL).and_then(|v| v.to_str().ok())
            && cc.contains("no-transform")
        {
            return false;
        }
        let ct = response
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        if ct.starts_with("video/")
            || ct.starts_with("audio/")
            || (ct.starts_with("image/") && !ct.contains("svg"))
            || ct.contains("zip")
            || ct.contains("7z")
            || ct.contains("octet-stream")
            || ct.contains("mp2t")
        {
            return false;
        }
        NotForContentType::GRPC.should_compress(response)
    }
}

fn app_version() -> &'static str {
    match option_env!("KORAFS_VERSION") {
        Some(v) if v.starts_with('v') => v,
        _ => concat!("v", env!("CARGO_PKG_VERSION")),
    }
}

async fn api_fallback(_user: AuthUser) -> AppError {
    AppError::NotFound("接口不存在".into())
}

pub fn build_router(state: AppState) -> Router {
    let api = Router::new()
        .route(
            "/health",
            get(|_user: AuthUser| async {
                Json(serde_json::json!({
                    "status": "ok",
                    "service": "korafs",
                    "version": app_version(),
                }))
            }),
        )
        // 1. 认证、头像与多账号权限管理
        .route("/auth/login", post(korafs_auth::handlers::login))
        .route("/auth/logout", post(korafs_auth::handlers::logout))
        .route("/auth/me", get(korafs_auth::handlers::me))
        .route("/auth/account", post(korafs_auth::handlers::update_account))
        .route(
            "/admin/users",
            get(korafs_auth::handlers::list_users).post(korafs_auth::handlers::create_user),
        )
        .route(
            "/admin/users/{id}",
            put(korafs_auth::handlers::admin_update_user)
                .delete(korafs_auth::handlers::delete_user),
        )
        // 2. 系统设置、公共 UI 外观、自定义背景/图标、WebDAV 与版本更新检测
        .route("/public/ui", get(get_public_ui))
        .route("/public/bg", get(serve_custom_bg))
        .route("/public/icon", get(serve_site_icon))
        .route("/settings", get(get_settings).put(update_settings))
        .route("/settings/webdav", get(get_webdav_settings).put(update_webdav_settings))
        .route("/settings/dirs", get(list_host_dirs))
        .route(
            "/settings/bg",
            post(upload_custom_bg).layer(DefaultBodyLimit::max(15 * 1024 * 1024)),
        )
        .route(
            "/settings/icon",
            post(upload_site_icon).layer(DefaultBodyLimit::max(6 * 1024 * 1024)),
        )
        .route("/settings/downloaders/test", post(test_downloaders))
        .route("/settings/downloaders/status", get(get_downloaders_status))
        .route("/settings/downloaders/apply", post(apply_downloaders_settings))
        .route("/settings/downloaders/versions", get(get_downloaders_versions))
        .route("/settings/downloaders/{engine}/install", post(install_single_downloader))
        .route("/settings/downloaders/{engine}/update", post(update_single_downloader))
        .route("/settings/downloaders/{engine}/uninstall", post(uninstall_single_downloader))
        .route("/system/update", get(check_update))
        // 3. 挂载点、磁盘容量与文件管理（含可取消任务与零残留回退）
        .route(
            "/mounts",
            get(|user: AuthUser, State(core): State<CoreState>| async move {
                if !user.is_admin() {
                    return Json(vec![serde_json::json!({
                        "name": "root",
                        "path": "",
                        "readonly": user.readonly,
                    })]);
                }
                let list: Vec<_> = core
                    .mounts
                    .list_mounts()
                    .into_iter()
                    .map(|m| {
                        serde_json::json!({
                            "name": m.name,
                            "path": m.path.to_string_lossy(),
                            "readonly": m.readonly || user.readonly,
                        })
                    })
                    .collect();
                Json(list)
            }),
        )
        .route("/fs/disk", get(korafs_fs::ops::get_disk_usage))
        .route("/fs/list", get(korafs_fs::ops::list_dir))
        .route("/fs/search", get(korafs_fs::search::search_files))
        .route("/fs/mkdir", post(korafs_fs::ops::mkdir))
        .route("/fs/rename", post(korafs_fs::ops::rename))
        .route("/fs/copy", post(korafs_fs::ops::copy_item))
        .route("/fs/move", post(korafs_fs::ops::move_item))
        .route("/fs/transfer-batch", post(korafs_fs::ops::transfer_batch))
        .route("/fs/delete", post(korafs_fs::ops::delete_item))
        .route("/fs/delete-batch", post(korafs_fs::ops::delete_batch_cancellable))
        .route(
            "/fs/text",
            get(korafs_fs::ops::read_text).put(korafs_fs::ops::save_text),
        )
        .route(
            "/fs/raw",
            get(korafs_fs::stream::download_authenticated)
                .head(korafs_fs::stream::download_authenticated),
        )
        .route(
            "/fs/raw-save",
            put(korafs_fs::upload::save_raw_binary)
                .layer(DefaultBodyLimit::max(64 * 1024 * 1024)),
        )
        .route("/fs/direct-ticket", post(korafs_fs::stream::create_direct_ticket))
        // 4. 小文件 1-RTT 直传 + 大文件分片断点续传上传
        .route(
            "/fs/upload/direct",
            put(korafs_fs::upload::direct_upload).layer(DefaultBodyLimit::max(16 * 1024 * 1024)),
        )
        .route("/fs/upload/init", post(korafs_fs::upload::init_upload))
        .route(
            "/fs/upload/{id}",
            get(korafs_fs::upload::get_upload_status).delete(korafs_fs::upload::abort_upload),
        )
        .route("/fs/upload/{id}/abort", post(korafs_fs::upload::abort_upload))
        .route(
            "/fs/upload/{id}/{chunk}",
            put(korafs_fs::upload::put_chunk).layer(DefaultBodyLimit::max(64 * 1024 * 1024)),
        )
        .route("/fs/upload/{id}/complete", post(korafs_fs::upload::complete_upload))
        // 5. 压缩包零落盘预览 + 异步解压/压缩 + 任务进度与取消回退
        .route("/fs/archive/list", get(korafs_fs::archive::list_archive))
        .route("/fs/archive/entry", get(korafs_fs::archive::read_archive_entry))
        .route("/fs/archive/extract", post(korafs_fs::archive::extract_archive))
        .route("/fs/archive/compress", post(korafs_fs::archive::compress_archive))
        .route("/tasks", get(korafs_fs::archive::list_tasks))
        .route("/tasks/{id}", get(korafs_fs::archive::get_task))
        .route("/tasks/{id}/cancel", post(korafs_fs::archive::cancel_task))
        // 6. 账号隔离分享与分享管理
        .route(
            "/shares",
            get(korafs_fs::stream::list_my_shares).post(korafs_fs::stream::create_share),
        )
        .route(
            "/shares/batch-delete",
            post(korafs_fs::stream::batch_delete_shares),
        )
        .route(
            "/shares/{token}",
            put(korafs_fs::stream::update_my_share).delete(korafs_fs::stream::delete_my_share),
        )
        // 7. 缩略图、多核硬件加速音视频播放、HLS 与多源精准字幕
        .route("/fs/thumb", get(korafs_media::thumb::get_thumbnail))
        .route("/media/probe", get(korafs_media::hls::probe_handler))
        .route("/media/hls/start", post(korafs_media::hls::start_hls))
        .route("/media/hls/{id}/heartbeat", post(korafs_media::hls::heartbeat_hls))
        .route("/media/hls/{id}/stop", post(korafs_media::hls::stop_hls))
        .route("/media/hls/{id}", delete(korafs_media::hls::stop_hls))
        .route("/media/hls/{id}/{file}", get(korafs_media::hls::serve_hls_file))
        .route("/media/subtitle/search", get(korafs_media::subtitle::search_subtitles))
        .route("/media/subtitle/apply", post(korafs_media::subtitle::apply_subtitle))
        .route(
            "/media/subtitle/extract",
            get(korafs_media::subtitle::extract_embedded_subtitle),
        )
        .route("/media/subtitle/file", get(korafs_media::subtitle::serve_external_subtitle))
        // 8. 在线办公（OnlyOffice 可选集成 + 内置浏览器预览/编辑）
        .route("/office/config", get(korafs_office::onlyoffice::get_editor_config))
        .route(
            "/office/raw",
            get(korafs_office::onlyoffice::serve_office_raw)
                .head(korafs_office::onlyoffice::serve_office_raw),
        )
        .route("/office/callback", post(korafs_office::onlyoffice::office_callback))
        // 9. 统一下载管理（qBittorrent / aria2 / Transmission / 迅雷）
        .route("/downloads/engines", get(korafs_downloader::hub::list_engines))
        .route("/downloads/defaults", get(korafs_downloader::hub::get_defaults))
        .route("/downloads", get(korafs_downloader::hub::list_tasks))
        .route("/downloads/inspect", post(korafs_downloader::hub::inspect_link))
        .route(
            "/downloads/torrent/inspect",
            post(korafs_downloader::hub::inspect_torrent).layer(DefaultBodyLimit::max(16 * 1024 * 1024)),
        )
        .route(
            "/downloads/torrent/add",
            post(korafs_downloader::hub::add_torrent).layer(DefaultBodyLimit::max(16 * 1024 * 1024)),
        )
        .route("/downloads/commit", post(korafs_downloader::hub::commit_download))
        .route("/downloads/add", post(korafs_downloader::hub::add_task))
        .route("/downloads/batch-add", post(korafs_downloader::hub::batch_add_tasks))
        .route("/downloads/batch-control", post(korafs_downloader::hub::batch_control_tasks))
        .route(
            "/downloads/{engine}/{id}/files",
            get(korafs_downloader::hub::list_task_files),
        )
        .route(
            "/downloads/xunlei/auth",
            get(korafs_downloader::hub::xunlei_auth_status),
        )
        .route(
            "/downloads/xunlei/logout",
            post(korafs_downloader::hub::xunlei_logout),
        )
        .route(
            "/downloads/xunlei/ui",
            axum::routing::any(proxy_xunlei_ui_root),
        )
        .route(
            "/downloads/xunlei/ui/",
            axum::routing::any(proxy_xunlei_ui_root),
        )
        .route(
            "/downloads/xunlei/ui/{*rest}",
            axum::routing::any(proxy_xunlei_ui),
        )
        .route(
            "/downloads/{engine}/{id}/{action}",
            post(korafs_downloader::hub::control_task),
        )
        .fallback(api_fallback);

    Router::new()
        .nest("/api/v1", api)
        .route("/webman/{*rest}", axum::routing::any(proxy_xunlei_webman))
        .route(
            "/d/{token}/{filename}",
            get(korafs_fs::stream::download_shared).head(korafs_fs::stream::download_shared),
        )
        .route(
            "/dl/{ticket}/{filename}",
            get(korafs_fs::stream::download_direct_ticket)
                .head(korafs_fs::stream::download_direct_ticket),
        )
        .fallback(static_assets::serve_spa)
        .layer(CompressionLayer::new().compress_when(KoraCompressPredicate))
        .layer(middleware::from_fn(security_middleware))
        .layer(TraceLayer::new_for_http())
        .with_state(state)
}

async fn get_public_ui(State(core): State<CoreState>) -> Json<korafs_core::config::UiConfig> {
    let cfg = core.live_config.read().await;
    Json(cfg.ui.clone())
}

fn build_webdav_url(headers: &HeaderMap, fallback_listen: &str, dav_port: u16) -> String {
    let base = resolve_dynamic_base_url(headers, fallback_listen);
    let (scheme, rest) = base.split_once("://").unwrap_or(("http", "127.0.0.1"));
    let host_only = if rest.starts_with('[') {
        rest.split_once(']')
            .map(|(h, _)| format!("{}]", h))
            .unwrap_or_else(|| rest.to_string())
    } else {
        rest.split(':').next().unwrap_or("127.0.0.1").to_string()
    };
    let dav_scheme = if scheme == "https" && dav_port == 443 {
        "https"
    } else {
        "http"
    };
    format!("{}://{}:{}/", dav_scheme, host_only, dav_port)
}

async fn get_webdav_settings(
    user: AuthUser,
    headers: HeaderMap,
    State(core): State<CoreState>,
    State(webdav): State<Arc<WebDavManager>>,
) -> Result<Json<serde_json::Value>, AppError> {
    if !user.is_admin() {
        return Err(AppError::Forbidden("需要管理员权限".into()));
    }
    let cfg = core.live_config.read().await;
    let dav = cfg.webdav.clone();
    let default_root = core
        .mounts
        .list_mounts()
        .into_iter()
        .next()
        .map(|m| m.path.to_string_lossy().into_owned())
        .unwrap_or_default();
    let status = webdav.current_status().await;
    let url = build_webdav_url(&headers, &cfg.server.listen, dav.port);
    Ok(Json(serde_json::json!({
        "enabled": dav.enabled,
        "port": dav.port,
        "root_dir": if dav.root_dir.trim().is_empty() { default_root } else { dav.root_dir },
        "readonly": dav.readonly,
        "username": dav.username,
        "password": dav.password,
        "url": url,
        "status": status,
    })))
}

#[derive(Deserialize)]
struct UpdateWebDavReq {
    enabled: bool,
    port: u16,
    #[serde(default)]
    root_dir: String,
    #[serde(default)]
    readonly: bool,
    username: String,
    password: String,
}

async fn update_webdav_settings(
    user: AuthUser,
    headers: HeaderMap,
    State(core): State<CoreState>,
    State(webdav): State<Arc<WebDavManager>>,
    Json(req): Json<UpdateWebDavReq>,
) -> Result<Json<serde_json::Value>, AppError> {
    if !user.is_admin() {
        return Err(AppError::Forbidden("需要管理员权限".into()));
    }
    if req.port == 0 {
        return Err(AppError::BadRequest("WebDAV 端口无效".into()));
    }
    let main_port = core
        .config
        .server
        .listen
        .rsplit_once(':')
        .and_then(|(_, p)| p.parse::<u16>().ok())
        .unwrap_or(8080);
    if req.enabled && req.port == main_port {
        return Err(AppError::BadRequest("WebDAV 端口不能与主 Web 服务端口相同（端口已被占用）".into()));
    }

    let trimmed_root = req.root_dir.trim().to_string();
    if !trimmed_root.is_empty() {
        let meta = tokio::fs::metadata(&trimmed_root)
            .await
            .map_err(|_| AppError::BadRequest("所选 WebDAV 挂载目录不存在或无权访问".into()))?;
        if !meta.is_dir() {
            return Err(AppError::BadRequest("所选 WebDAV 路径不是有效文件夹".into()));
        }
    }

    let fallback_root = core
        .mounts
        .list_mounts()
        .into_iter()
        .next()
        .map(|m| m.path)
        .unwrap_or_else(|| std::path::PathBuf::from("./data/files"));

    let new_dav = WebDavConfig {
        enabled: req.enabled,
        port: req.port,
        root_dir: trimmed_root.clone(),
        readonly: req.readonly,
        username: req.username.trim().to_string(),
        password: req.password,
    };

    {
        let mut cfg = core.live_config.write().await;
        cfg.webdav = new_dav.clone();
        cfg.save(&core.config_path).map_err(AppError::Internal)?;
    }

    let status = webdav.reload(&new_dav, fallback_root.clone()).await;
    let url = build_webdav_url(&headers, &core.config.server.listen, new_dav.port);
    Ok(Json(serde_json::json!({
        "ok": true,
        "enabled": new_dav.enabled,
        "port": new_dav.port,
        "root_dir": if new_dav.root_dir.is_empty() { fallback_root.to_string_lossy().into_owned() } else { new_dav.root_dir },
        "readonly": new_dav.readonly,
        "username": new_dav.username,
        "password": new_dav.password,
        "url": url,
        "status": status,
    })))
}

#[derive(Deserialize, Default)]
struct HostDirQuery {
    #[serde(default)]
    path: String,
}

async fn list_host_dirs(
    user: AuthUser,
    State(core): State<CoreState>,
    Query(q): Query<HostDirQuery>,
) -> Result<Json<serde_json::Value>, AppError> {
    if !user.is_admin() {
        return Err(AppError::Forbidden("需要管理员权限".into()));
    }
    let default_root = core
        .mounts
        .list_mounts()
        .into_iter()
        .next()
        .map(|m| m.path)
        .unwrap_or_else(|| std::path::PathBuf::from("/"));
    let target = if q.path.trim().is_empty() {
        default_root
    } else {
        std::path::PathBuf::from(q.path.trim())
    };
    let canon = target
        .canonicalize()
        .map_err(|_| AppError::BadRequest("目录不存在或无权读取".into()))?;
    let parent = canon
        .parent()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();

    let mut dirs = Vec::new();
    let mut rd = tokio::fs::read_dir(&canon)
        .await
        .map_err(|_| AppError::BadRequest("无法读取该目录".into()))?;
    while let Ok(Some(ent)) = rd.next_entry().await {
        let fname = ent.file_name().to_string_lossy().into_owned();
        if fname.starts_with(".korafs_") {
            continue;
        }
        if let Ok(ft) = ent.file_type().await
            && ft.is_dir()
        {
            dirs.push(serde_json::json!({
                "name": fname,
                "path": ent.path().to_string_lossy(),
            }));
        }
    }
    dirs.sort_by(|a, b| {
        a["name"]
            .as_str()
            .unwrap_or("")
            .to_lowercase()
            .cmp(&b["name"].as_str().unwrap_or("").to_lowercase())
    });

    Ok(Json(serde_json::json!({
        "current": canon.to_string_lossy(),
        "parent": parent,
        "dirs": dirs,
    })))
}

async fn get_settings(
    user: AuthUser,
    State(core): State<CoreState>,
) -> Result<Json<serde_json::Value>, AppError> {
    if !user.is_admin() {
        return Err(AppError::Forbidden("需要管理员权限".into()));
    }
    let cfg = core.live_config.read().await.clone();
    let root_dir = core
        .mounts
        .list_mounts()
        .into_iter()
        .next()
        .map(|m| m.path.to_string_lossy().into_owned())
        .unwrap_or_default();

    Ok(Json(serde_json::json!({
        "username": user.username,
        "root_dir": root_dir,
        "office_enabled": cfg.office.enabled,
        "ui": cfg.ui,
        "downloaders": {
            "qbittorrent": {
                "enabled": cfg.downloaders.qbittorrent.enabled,
                "url": cfg.downloaders.qbittorrent.url,
                "username": cfg.downloaders.qbittorrent.username,
                "has_password": !cfg.downloaders.qbittorrent.password.is_empty(),
                "save_path": if cfg.downloaders.qbittorrent.save_path.is_empty() { root_dir.clone() } else { cfg.downloaders.qbittorrent.save_path.clone() },
                "auto_trackers": cfg.downloaders.qbittorrent.auto_trackers,
            },
            "aria2": {
                "enabled": cfg.downloaders.aria2.enabled,
                "rpc_url": cfg.downloaders.aria2.rpc_url,
                "has_secret": !cfg.downloaders.aria2.secret.is_empty(),
                "save_path": if cfg.downloaders.aria2.save_path.is_empty() { root_dir.clone() } else { cfg.downloaders.aria2.save_path.clone() },
                "auto_trackers": cfg.downloaders.aria2.auto_trackers,
            },
            "transmission": {
                "enabled": cfg.downloaders.transmission.enabled,
                "rpc_url": cfg.downloaders.transmission.rpc_url,
                "username": cfg.downloaders.transmission.username,
                "has_password": !cfg.downloaders.transmission.password.is_empty(),
                "save_path": if cfg.downloaders.transmission.save_path.is_empty() { root_dir.clone() } else { cfg.downloaders.transmission.save_path.clone() },
                "auto_trackers": cfg.downloaders.transmission.auto_trackers,
            },
            "xunlei": {
                "enabled": cfg.downloaders.xunlei.enabled,
                "url": cfg.downloaders.xunlei.url,
                "username": cfg.downloaders.xunlei.username,
                "has_password": !cfg.downloaders.xunlei.password.is_empty(),
                "save_path": if cfg.downloaders.xunlei.save_path.is_empty() { root_dir.clone() } else { cfg.downloaders.xunlei.save_path.clone() },
                "account": cfg.downloaders.xunlei.account,
            }
        }
    })))
}

#[derive(Deserialize)]
struct UpdateQbReq {
    enabled: bool,
    #[serde(default)]
    url: String,
    #[serde(default)]
    username: String,
    password: Option<String>,
    save_path: Option<String>,
    auto_trackers: Option<bool>,
}

#[derive(Deserialize)]
struct UpdateAria2Req {
    enabled: bool,
    #[serde(default)]
    rpc_url: String,
    secret: Option<String>,
    save_path: Option<String>,
    auto_trackers: Option<bool>,
}

#[derive(Deserialize)]
struct UpdateTransmissionReq {
    enabled: bool,
    #[serde(default)]
    rpc_url: String,
    #[serde(default)]
    username: String,
    password: Option<String>,
    save_path: Option<String>,
    auto_trackers: Option<bool>,
}

#[derive(Deserialize)]
struct UpdateXunleiReq {
    enabled: bool,
    #[serde(default)]
    url: String,
    #[serde(default)]
    username: String,
    password: Option<String>,
    save_path: Option<String>,
    account: Option<String>,
}

#[derive(Deserialize)]
struct UpdateDownloadersReq {
    qbittorrent: Option<UpdateQbReq>,
    aria2: Option<UpdateAria2Req>,
    transmission: Option<UpdateTransmissionReq>,
    xunlei: Option<UpdateXunleiReq>,
}

#[derive(Deserialize)]
struct UpdateUiReq {
    language: Option<String>,
    site_title: Option<String>,
    default_theme: Option<String>,
    theme_preset: Option<String>,
    pill_style: Option<String>,
    login_style: Option<String>,
    accent_color: Option<String>,
    bg_color: Option<String>,
    surface_color: Option<String>,
    bg_pattern: Option<String>,
    bg_custom: Option<String>,
    icon_pack: Option<String>,
    site_icon_url: Option<String>,
    login_title: Option<String>,
    login_subtitle: Option<String>,
    login_notice: Option<String>,
    login_button_text: Option<String>,
}

fn sanitize_hex_color(raw: &str, allow_empty: bool) -> Result<String, AppError> {
    let s = raw.trim();
    if s.is_empty() {
        if allow_empty {
            return Ok(String::new());
        }
        return Err(AppError::BadRequest("颜色格式无效".into()));
    }
    let hex = s.strip_prefix('#').unwrap_or(s);
    if (hex.len() == 6 || hex.len() == 3) && hex.chars().all(|c| c.is_ascii_hexdigit()) {
        Ok(format!("#{}", hex.to_ascii_lowercase()))
    } else {
        Err(AppError::BadRequest(format!("颜色格式应为 #RRGGBB：{}", s)))
    }
}

#[derive(Deserialize)]
struct UpdateSettingsReq {
    root_dir: Option<String>,
    downloaders: Option<UpdateDownloadersReq>,
    ui: Option<UpdateUiReq>,
}

async fn update_settings(
    user: AuthUser,
    State(core): State<CoreState>,
    State(hub): State<Arc<DownloaderHub>>,
    Json(req): Json<UpdateSettingsReq>,
) -> Result<Json<serde_json::Value>, AppError> {
    if !user.is_admin() {
        return Err(AppError::Forbidden("需要管理员权限".into()));
    }

    let valid_root_dir = if let Some(raw_dir) = req
        .root_dir
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let dir_path = std::path::PathBuf::from(raw_dir);
        let meta = tokio::fs::metadata(&dir_path)
            .await
            .map_err(|_| AppError::BadRequest("所选存储目录不存在或无权访问".into()))?;
        if !meta.is_dir() {
            return Err(AppError::BadRequest("所选存储路径不是有效文件夹".into()));
        }
        Some(dir_path)
    } else {
        None
    };

    let mut cfg = core.live_config.write().await;

    if let Some(dir_path) = valid_root_dir {
        core.mounts.set_root(dir_path);
        cfg.mounts = core.mounts.list_mounts();
    }

    if let Some(ui) = req.ui {
        if let Some(v) = ui.language {
            let norm = v.trim().to_lowercase();
            cfg.ui.language = match norm.as_str() {
                "zh-tw" | "zh_tw" | "cht" => "zh-tw".into(),
                "en" | "en-us" => "en".into(),
                _ => "zh-cn".into(),
            };
        }
        if let Some(v) = ui.site_title {
            let trimmed = v.trim();
            cfg.ui.site_title = if trimmed.is_empty() {
                "KoraFS".into()
            } else {
                trimmed.to_string()
            };
        }
        if let Some(v) = ui.default_theme {
            cfg.ui.default_theme = if v == "light" {
                "light".into()
            } else {
                "dark".into()
            };
        }
        if let Some(v) = ui.theme_preset {
            let norm = v.trim().to_lowercase();
            cfg.ui.theme_preset = match norm.as_str() {
                "liquid_glass" | "ios" => "liquid_glass".into(),
                "sky_bloom" | "harmony" => "sky_bloom".into(),
                "obsidian_pulse" | "hyperos" => "obsidian_pulse".into(),
                "mist_veil" | "originos" => "mist_veil".into(),
                "custom" => "custom".into(),
                _ => "liquid_glass".into(),
            };
        }
        if let Some(v) = ui.pill_style {
            let norm = v.trim().to_lowercase();
            cfg.ui.pill_style = match norm.as_str() {
                "glass" | "solid" | "soft" | "outline" => norm,
                _ => String::new(),
            };
        }
        if let Some(v) = ui.login_style {
            let norm = v.trim().to_lowercase();
            cfg.ui.login_style = match norm.as_str() {
                "centered" | "floating" | "card" | "minimal" => norm,
                "glass" => "centered".into(),
                "split" => "floating".into(),
                _ => String::new(),
            };
        }
        if let Some(v) = ui.accent_color {
            cfg.ui.accent_color = sanitize_hex_color(&v, false)?;
        }
        if let Some(v) = ui.bg_color {
            cfg.ui.bg_color = sanitize_hex_color(&v, true)?;
        }
        if let Some(v) = ui.surface_color {
            cfg.ui.surface_color = sanitize_hex_color(&v, true)?;
        }
        if let Some(v) = ui.bg_pattern {
            let norm = v.trim().to_lowercase();
            cfg.ui.bg_pattern = match norm.as_str() {
                "liquid_mesh" | "ios_mesh" => "liquid_mesh".into(),
                "sky_bloom" | "harmony_bloom" => "sky_bloom".into(),
                "obsidian_silk" | "hyper_silk" => "obsidian_silk".into(),
                "mist_veil" | "origin_glass" => "mist_veil".into(),
                "aurora" | "dots" | "grid" | "waves" | "prism" | "custom" => norm,
                _ => String::new(),
            };
        }
        if let Some(v) = ui.bg_custom {
            cfg.ui.bg_custom = v.trim().chars().take(1024).collect();
        }
        if let Some(v) = ui.icon_pack {
            let norm = v.trim().to_lowercase();
            cfg.ui.icon_pack = match norm.as_str() {
                "folded" | "apple" | "ios" => "folded".into(),
                "vivid" | "harmony" => "vivid".into(),
                "minimal" | "hyperos" => "minimal".into(),
                "pastel" | "originos" => "pastel".into(),
                _ => "folded".into(),
            };
        }
        if let Some(v) = ui.site_icon_url {
            cfg.ui.site_icon_url = v.trim().chars().take(512).collect();
        }
        if let Some(v) = ui.login_title {
            cfg.ui.login_title = v.trim().to_string();
        }
        if let Some(v) = ui.login_subtitle {
            cfg.ui.login_subtitle = v.trim().to_string();
        }
        if let Some(v) = ui.login_notice {
            cfg.ui.login_notice = v.trim().to_string();
        }
        if let Some(v) = ui.login_button_text {
            let trimmed = v.trim();
            cfg.ui.login_button_text = if trimmed.is_empty() {
                "登录".into()
            } else {
                trimmed.to_string()
            };
        }

        // 生命周期清理：切离自定义背景或清空站点图标时立即删除磁盘旧文件
        let asset_dir = data_asset_dir(&core);
        if cfg.ui.bg_pattern != "custom" || !cfg.ui.bg_custom.starts_with("/api/v1/public/bg") {
            for old_ext in ["jpg", "png", "webp", "svg", "gif", "ico"] {
                let _ = tokio::fs::remove_file(asset_dir.join(format!("custom_bg.{}", old_ext))).await;
            }
        }
        if !cfg.ui.site_icon_url.starts_with("/api/v1/public/icon") {
            for old_ext in ["png", "jpg", "webp", "svg", "gif", "ico"] {
                let _ = tokio::fs::remove_file(asset_dir.join(format!("site_icon.{}", old_ext))).await;
            }
        }
    }

    if let Some(dl) = req.downloaders {
        apply_downloader_req_fields(&mut cfg.downloaders, dl);
        hub.reload(&cfg.downloaders);
    }

    cfg.save(&core.config_path).map_err(AppError::Internal)?;
    drop(cfg);

    Ok(Json(serde_json::json!({ "ok": true })))
}

fn data_asset_dir(core: &CoreState) -> std::path::PathBuf {
    std::path::Path::new(&core.config.server.db_path)
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(std::path::Path::to_path_buf)
        .unwrap_or_else(|| std::path::PathBuf::from("./data"))
}

fn detect_icon_or_bg_format(bytes: &[u8]) -> Option<(&'static str, &'static str)> {
    if let Some(fmt) = korafs_auth::handlers::detect_image_format(bytes) {
        return Some(fmt);
    }
    if bytes.len() >= 4 && &bytes[0..4] == b"\x00\x00\x01\x00" {
        return Some(("ico", "image/x-icon"));
    }
    let head = std::str::from_utf8(&bytes[..bytes.len().min(512)])
        .unwrap_or("")
        .trim_start();
    if (head.starts_with("<svg") || head.starts_with("<?xml"))
        && !head.to_lowercase().contains("<script")
    {
        return Some(("svg", "image/svg+xml"));
    }
    None
}

async fn upload_custom_bg(
    user: AuthUser,
    State(core): State<CoreState>,
    body: Bytes,
) -> Result<Json<serde_json::Value>, AppError> {
    if !user.is_admin() {
        return Err(AppError::Forbidden("需要管理员权限".into()));
    }
    if body.is_empty() || body.len() > 15 * 1024 * 1024 {
        return Err(AppError::BadRequest("图片大小需在 15MB 以内".into()));
    }
    let (ext, _) = detect_icon_or_bg_format(&body)
        .ok_or_else(|| AppError::BadRequest("不支持的图片格式，请上传 PNG / JPG / WebP / GIF / SVG".into()))?;

    let dir = data_asset_dir(&core);
    tokio::fs::create_dir_all(&dir).await?;
    for old_ext in ["jpg", "png", "webp", "svg", "gif", "ico"] {
        let _ = tokio::fs::remove_file(dir.join(format!("custom_bg.{}", old_ext))).await;
    }
    let target = dir.join(format!("custom_bg.{}", ext));
    tokio::fs::write(&target, &body).await?;

    let url = format!("/api/v1/public/bg?v={}", chrono::Utc::now().timestamp());
    let mut cfg = core.live_config.write().await;
    cfg.ui.bg_pattern = "custom".into();
    cfg.ui.bg_custom = url.clone();
    cfg.save(&core.config_path).map_err(AppError::Internal)?;

    Ok(Json(serde_json::json!({ "url": url })))
}

async fn serve_custom_bg(State(core): State<CoreState>) -> Result<Response, AppError> {
    let dir = data_asset_dir(&core);
    for (ext, mime) in [
        ("jpg", "image/jpeg"),
        ("png", "image/png"),
        ("webp", "image/webp"),
        ("svg", "image/svg+xml"),
        ("gif", "image/gif"),
    ] {
        let p = dir.join(format!("custom_bg.{}", ext));
        if let Ok(bytes) = tokio::fs::read(&p).await {
            let mut builder = Response::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, mime)
                .header(header::CACHE_CONTROL, "public, max-age=86400");
            if mime == "image/svg+xml" {
                builder = builder.header("Content-Security-Policy", "sandbox");
            }
            return Ok(builder.body(Body::from(bytes)).unwrap());
        }
    }
    Err(AppError::NotFound("背景图不存在".into()))
}

async fn upload_site_icon(
    user: AuthUser,
    State(core): State<CoreState>,
    body: Bytes,
) -> Result<Json<serde_json::Value>, AppError> {
    if !user.is_admin() {
        return Err(AppError::Forbidden("需要管理员权限".into()));
    }
    if body.is_empty() || body.len() > 5 * 1024 * 1024 {
        return Err(AppError::BadRequest("图标大小需在 5MB 以内".into()));
    }
    let (ext, _) = detect_icon_or_bg_format(&body)
        .ok_or_else(|| AppError::BadRequest("仅支持 PNG / JPG / WebP / SVG / ICO 图标格式".into()))?;

    let dir = data_asset_dir(&core);
    tokio::fs::create_dir_all(&dir).await?;
    for old_ext in ["png", "jpg", "webp", "svg", "gif", "ico"] {
        let _ = tokio::fs::remove_file(dir.join(format!("site_icon.{}", old_ext))).await;
    }
    tokio::fs::write(dir.join(format!("site_icon.{}", ext)), &body).await?;

    let url = format!("/api/v1/public/icon?v={}", chrono::Utc::now().timestamp());
    let mut cfg = core.live_config.write().await;
    cfg.ui.site_icon_url = url.clone();
    cfg.save(&core.config_path).map_err(AppError::Internal)?;

    Ok(Json(serde_json::json!({ "url": url })))
}

async fn serve_site_icon(State(core): State<CoreState>) -> Result<Response, AppError> {
    let dir = data_asset_dir(&core);
    for (ext, mime) in [
        ("png", "image/png"),
        ("ico", "image/x-icon"),
        ("svg", "image/svg+xml"),
        ("webp", "image/webp"),
        ("jpg", "image/jpeg"),
        ("gif", "image/gif"),
    ] {
        let p = dir.join(format!("site_icon.{}", ext));
        if let Ok(bytes) = tokio::fs::read(&p).await {
            let mut builder = Response::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, mime)
                .header(header::CACHE_CONTROL, "public, max-age=86400");
            if mime == "image/svg+xml" {
                builder = builder.header("Content-Security-Policy", "sandbox");
            }
            return Ok(builder.body(Body::from(bytes)).unwrap());
        }
    }
    Err(AppError::NotFound("站点图标不存在".into()))
}

#[derive(Deserialize)]
struct TestDownloadersReq {
    qbittorrent: Option<UpdateQbReq>,
    aria2: Option<UpdateAria2Req>,
    transmission: Option<UpdateTransmissionReq>,
    xunlei: Option<UpdateXunleiReq>,
}

async fn test_downloaders(
    user: AuthUser,
    State(core): State<CoreState>,
    Json(req): Json<TestDownloadersReq>,
) -> Result<Json<serde_json::Value>, AppError> {
    if !user.is_admin() {
        return Err(AppError::Forbidden("需要管理员权限".into()));
    }
    let saved = core.live_config.read().await.downloaders.clone();

    let qb_res = if let Some(q) = req.qbittorrent {
        let mut qb_cfg = saved.qbittorrent.clone();
        qb_cfg.url = q.url.trim().trim_end_matches('/').to_string();
        qb_cfg.username = q.username.trim().to_string();
        if let Some(pw) = q.password.as_deref().filter(|s| !s.is_empty()) {
            qb_cfg.password = pw.to_string();
        }
        match QbEngine::new(qb_cfg).test_connection().await {
            Ok(msg) => serde_json::json!({ "ok": true, "message": msg }),
            Err(e) => serde_json::json!({ "ok": false, "message": e }),
        }
    } else {
        serde_json::json!(null)
    };

    let a2_res = if let Some(a) = req.aria2 {
        let mut a2_cfg = saved.aria2.clone();
        a2_cfg.rpc_url = a.rpc_url.trim().to_string();
        if let Some(sec) = a.secret.as_deref().filter(|s| !s.is_empty()) {
            a2_cfg.secret = sec.to_string();
        }
        match Aria2Engine::new(a2_cfg).test_connection().await {
            Ok(msg) => serde_json::json!({ "ok": true, "message": msg }),
            Err(e) => serde_json::json!({ "ok": false, "message": e }),
        }
    } else {
        serde_json::json!(null)
    };

    let tr_res = if let Some(tr) = req.transmission {
        let mut tr_cfg = saved.transmission.clone();
        if !tr.rpc_url.trim().is_empty() {
            tr_cfg.rpc_url = tr.rpc_url.trim().to_string();
        }
        tr_cfg.username = tr.username.trim().to_string();
        if let Some(pw) = tr.password.as_deref().filter(|s| !s.is_empty()) {
            tr_cfg.password = pw.to_string();
        }
        match TransmissionClient::new(tr_cfg).test_connection().await {
            Ok(msg) => serde_json::json!({ "ok": true, "message": msg }),
            Err(e) => serde_json::json!({ "ok": false, "message": e }),
        }
    } else {
        serde_json::json!(null)
    };

    let xl_res = if let Some(xl) = req.xunlei {
        let mut xl_cfg = saved.xunlei.clone();
        if !xl.url.trim().is_empty() {
            xl_cfg.url = xl.url.trim().trim_end_matches('/').to_string();
        }
        xl_cfg.username = xl.username.trim().to_string();
        if let Some(pw) = xl.password.as_deref().filter(|s| !s.is_empty()) {
            xl_cfg.password = pw.to_string();
        }
        match XunleiClient::new(xl_cfg).test_connection().await {
            Ok(msg) => serde_json::json!({ "ok": true, "message": msg }),
            Err(e) => serde_json::json!({ "ok": false, "message": e }),
        }
    } else {
        serde_json::json!(null)
    };

    Ok(Json(serde_json::json!({
        "qbittorrent": qb_res,
        "aria2": a2_res,
        "transmission": tr_res,
        "xunlei": xl_res,
    })))
}

fn parse_semver(s: &str) -> (u64, u64, u64) {
    let mut parts = s.trim_start_matches('v').split('.');
    let major = parts.next().and_then(|x| x.parse().ok()).unwrap_or(0);
    let minor = parts.next().and_then(|x| x.parse().ok()).unwrap_or(0);
    let patch = parts.next().and_then(|x| x.parse().ok()).unwrap_or(0);
    (major, minor, patch)
}

async fn check_update(user: AuthUser) -> Result<Json<serde_json::Value>, AppError> {
    if !user.is_admin() {
        return Err(AppError::Forbidden("需要管理员权限".into()));
    }
    let current = app_version();
    static UPDATE_CLIENT: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
    let client = UPDATE_CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(10))
            .build()
            .unwrap_or_default()
    });
    let resp = client
        .get("https://api.github.com/repos/88860/korafs/releases/latest")
        .header("User-Agent", "korafs-updater")
        .header("Accept", "application/vnd.github+json")
        .send()
        .await
        .map_err(|e| AppError::Internal(format!("连接 GitHub 检查更新失败: {}", e)))?;
    if !resp.status().is_success() {
        return Err(AppError::Internal(format!("GitHub 返回状态 {}", resp.status())));
    }
    let v: serde_json::Value = resp.json().await.map_err(|e| AppError::Internal(e.to_string()))?;
    let latest = v["tag_name"].as_str().unwrap_or(current);
    let has_update = parse_semver(latest) > parse_semver(current);
    Ok(Json(serde_json::json!({
        "current_version": current,
        "latest_version": latest,
        "has_update": has_update,
        "release_url": v["html_url"].as_str().unwrap_or("https://github.com/88860/korafs/releases"),
        "notes": v["body"].as_str().unwrap_or(""),
        "published_at": v["published_at"].as_str().unwrap_or(""),
    })))
}

fn apply_downloader_req_fields(
    target: &mut korafs_core::config::DownloadersConfig,
    dl: UpdateDownloadersReq,
) {
    if let Some(qb) = dl.qbittorrent {
        target.qbittorrent.enabled = qb.enabled;
        target.qbittorrent.url = qb.url.trim().trim_end_matches('/').to_string();
        target.qbittorrent.username = qb.username.trim().to_string();
        if let Some(pw) = qb.password.as_deref().filter(|s| !s.is_empty()) {
            target.qbittorrent.password = pw.to_string();
        }
        if let Some(sp) = qb.save_path {
            target.qbittorrent.save_path = sp.trim().to_string();
        }
        target.qbittorrent.auto_trackers = qb.auto_trackers.unwrap_or(true);
    }
    if let Some(a2) = dl.aria2 {
        target.aria2.enabled = a2.enabled;
        target.aria2.rpc_url = a2.rpc_url.trim().to_string();
        if let Some(sec) = a2.secret.as_deref().filter(|s| !s.is_empty()) {
            target.aria2.secret = sec.to_string();
        }
        if let Some(sp) = a2.save_path {
            target.aria2.save_path = sp.trim().to_string();
        }
        target.aria2.auto_trackers = a2.auto_trackers.unwrap_or(true);
    }
    if let Some(tr) = dl.transmission {
        target.transmission.enabled = tr.enabled;
        target.transmission.rpc_url = tr.rpc_url.trim().to_string();
        target.transmission.username = tr.username.trim().to_string();
        if let Some(pw) = tr.password.as_deref().filter(|s| !s.is_empty()) {
            target.transmission.password = pw.to_string();
        }
        if let Some(sp) = tr.save_path {
            target.transmission.save_path = sp.trim().to_string();
        }
        target.transmission.auto_trackers = tr.auto_trackers.unwrap_or(true);
    }
    if let Some(xl) = dl.xunlei {
        target.xunlei.enabled = xl.enabled;
        target.xunlei.url = xl.url.trim().trim_end_matches('/').to_string();
        target.xunlei.username = xl.username.trim().to_string();
        if let Some(pw) = xl.password.as_deref().filter(|s| !s.is_empty()) {
            target.xunlei.password = pw.to_string();
        }
        if let Some(sp) = xl.save_path {
            target.xunlei.save_path = sp.trim().to_string();
        }
        if let Some(acc) = xl.account {
            target.xunlei.account = acc.trim().to_string();
        }
    }
}

async fn get_downloaders_status(
    user: AuthUser,
    State(core): State<CoreState>,
) -> Result<Json<serde_json::Value>, AppError> {
    if !user.is_admin() {
        return Err(AppError::Forbidden("需要管理员权限".into()));
    }
    let cfg = core.live_config.read().await.clone();
    let root_dir = core
        .mounts
        .list_mounts()
        .into_iter()
        .next()
        .map(|m| m.path.to_string_lossy().into_owned())
        .unwrap_or_default();
    let statuses = korafs_downloader::provision::inspect_statuses(&cfg.downloaders, &root_dir).await;
    Ok(Json(serde_json::json!({
        "root_dir": root_dir,
        "statuses": statuses,
    })))
}

async fn apply_downloaders_settings(
    user: AuthUser,
    State(core): State<CoreState>,
    State(hub): State<Arc<DownloaderHub>>,
    Json(req): Json<UpdateDownloadersReq>,
) -> Result<Json<serde_json::Value>, AppError> {
    if !user.is_admin() {
        return Err(AppError::Forbidden("需要管理员权限".into()));
    }
    let root_dir = core
        .mounts
        .list_mounts()
        .into_iter()
        .next()
        .map(|m| m.path.to_string_lossy().into_owned())
        .unwrap_or_else(|| "./data/files".into());

    let mut cfg = core.live_config.write().await;
    apply_downloader_req_fields(&mut cfg.downloaders, req);
    let provision = korafs_downloader::provision::apply_and_provision_enabled(&mut cfg.downloaders, &root_dir).await;
    hub.reload(&cfg.downloaders);
    cfg.save(&core.config_path).map_err(AppError::Internal)?;
    let dl_snapshot = cfg.downloaders.clone();
    drop(cfg);

    // 稍作等待让刚拉起的本机守护进程完成端口监听
    tokio::time::sleep(std::time::Duration::from_millis(450)).await;
    let statuses = korafs_downloader::provision::inspect_statuses(&dl_snapshot, &root_dir).await;

    Ok(Json(serde_json::json!({
        "ok": true,
        "root_dir": root_dir,
        "provision": provision,
        "statuses": statuses,
    })))
}

async fn get_downloaders_versions(
    user: AuthUser,
    State(core): State<CoreState>,
) -> Result<Json<serde_json::Value>, AppError> {
    if !user.is_admin() {
        return Err(AppError::Forbidden("需要管理员权限".into()));
    }
    let cfg = core.live_config.read().await.clone();
    let root_dir = core
        .mounts
        .list_mounts()
        .into_iter()
        .next()
        .map(|m| m.path.to_string_lossy().into_owned())
        .unwrap_or_default();
    let versions = korafs_downloader::provision::fetch_latest_versions(&cfg.downloaders, &root_dir).await;
    Ok(Json(serde_json::json!({ "versions": versions })))
}

async fn install_single_downloader(
    user: AuthUser,
    State(core): State<CoreState>,
    State(hub): State<Arc<DownloaderHub>>,
    Path(engine): Path<String>,
) -> Result<Json<serde_json::Value>, AppError> {
    if !user.is_admin() {
        return Err(AppError::Forbidden("需要管理员权限".into()));
    }
    let root_dir = core
        .mounts
        .list_mounts()
        .into_iter()
        .next()
        .map(|m| m.path.to_string_lossy().into_owned())
        .unwrap_or_else(|| "./data/files".into());

    let mut cfg = core.live_config.write().await;
    let res = korafs_downloader::provision::install_and_enable_engine(&mut cfg.downloaders, &root_dir, &engine).await;
    hub.reload(&cfg.downloaders);
    cfg.save(&core.config_path).map_err(AppError::Internal)?;
    let dl_snapshot = cfg.downloaders.clone();
    drop(cfg);

    tokio::time::sleep(std::time::Duration::from_millis(400)).await;
    let statuses = korafs_downloader::provision::inspect_statuses(&dl_snapshot, &root_dir).await;
    Ok(Json(serde_json::json!({
        "ok": res.ok || res.installed,
        "result": res,
        "statuses": statuses,
    })))
}

async fn update_single_downloader(
    user: AuthUser,
    State(core): State<CoreState>,
    State(hub): State<Arc<DownloaderHub>>,
    Path(engine): Path<String>,
) -> Result<Json<serde_json::Value>, AppError> {
    if !user.is_admin() {
        return Err(AppError::Forbidden("需要管理员权限".into()));
    }
    let root_dir = core
        .mounts
        .list_mounts()
        .into_iter()
        .next()
        .map(|m| m.path.to_string_lossy().into_owned())
        .unwrap_or_else(|| "./data/files".into());

    let mut cfg = core.live_config.write().await;
    let res = korafs_downloader::provision::update_engine(&mut cfg.downloaders, &root_dir, &engine).await;
    hub.reload(&cfg.downloaders);
    let _ = cfg.save(&core.config_path);
    let dl_snapshot = cfg.downloaders.clone();
    drop(cfg);

    let statuses = korafs_downloader::provision::inspect_statuses(&dl_snapshot, &root_dir).await;
    Ok(Json(serde_json::json!({
        "ok": res.ok,
        "result": res,
        "statuses": statuses,
    })))
}

async fn uninstall_single_downloader(
    user: AuthUser,
    State(core): State<CoreState>,
    State(hub): State<Arc<DownloaderHub>>,
    Path(engine): Path<String>,
) -> Result<Json<serde_json::Value>, AppError> {
    if !user.is_admin() {
        return Err(AppError::Forbidden("需要管理员权限".into()));
    }
    let root_dir = core
        .mounts
        .list_mounts()
        .into_iter()
        .next()
        .map(|m| m.path.to_string_lossy().into_owned())
        .unwrap_or_else(|| "./data/files".into());

    let mut cfg = core.live_config.write().await;
    let res = korafs_downloader::provision::uninstall_engine(&mut cfg.downloaders, &engine).await;
    hub.reload(&cfg.downloaders);
    let _ = cfg.save(&core.config_path);
    let dl_snapshot = cfg.downloaders.clone();
    drop(cfg);

    let statuses = korafs_downloader::provision::inspect_statuses(&dl_snapshot, &root_dir).await;
    Ok(Json(serde_json::json!({
        "ok": res.ok,
        "result": res,
        "statuses": statuses,
    })))
}

async fn proxy_xunlei_ui_root(
    user: AuthUser,
    State(core): State<CoreState>,
    req: axum::extract::Request,
) -> Result<Response, AppError> {
    proxy_xunlei_ui_inner(user, core, String::new(), req).await
}

async fn proxy_xunlei_ui(
    user: AuthUser,
    State(core): State<CoreState>,
    Path(rest): Path<String>,
    req: axum::extract::Request,
) -> Result<Response, AppError> {
    proxy_xunlei_ui_inner(user, core, rest, req).await
}

async fn proxy_xunlei_webman(
    user: AuthUser,
    State(core): State<CoreState>,
    Path(rest): Path<String>,
    req: axum::extract::Request,
) -> Result<Response, AppError> {
    let full = format!("webman/{}", rest.trim_start_matches('/'));
    proxy_xunlei_ui_inner(user, core, full, req).await
}

/// 将本机回环迅雷 Web/登录界面通过管理员鉴权反代到设置弹窗，避免对外暴露迅雷端口
async fn proxy_xunlei_ui_inner(
    user: AuthUser,
    core: CoreState,
    rest: String,
    req: axum::extract::Request,
) -> Result<Response, AppError> {
    if !user.is_admin() {
        return Err(AppError::Forbidden("仅管理员可访问迅雷登录窗口".into()));
    }
    let xl_cfg = core.live_config.read().await.downloaders.xunlei.clone();
    if !xl_cfg.enabled {
        return Err(AppError::BadRequest("迅雷尚未开启".into()));
    }
    let base = if xl_cfg.url.trim().is_empty() {
        "http://127.0.0.1:2345".to_string()
    } else {
        xl_cfg.url.trim().trim_end_matches('/').to_string()
    };
    let query = req.uri().query().map(|q| format!("?{}", q)).unwrap_or_default();
    let target_url = if rest.is_empty() {
        format!("{}/{}", base, query)
    } else {
        format!("{}/{}{}", base, rest.trim_start_matches('/'), query)
    };

    static XL_PROXY_CLIENT: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
    let client = XL_PROXY_CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(20))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap_or_default()
    });

    let method = req.method().clone();
    let headers = req.headers().clone();
    let body_bytes = axum::body::to_bytes(req.into_body(), 10 * 1024 * 1024)
        .await
        .map_err(|e| AppError::BadRequest(e.to_string()))?;

    let mut out_req = client.request(
        reqwest::Method::from_bytes(method.as_str().as_bytes()).unwrap_or(reqwest::Method::GET),
        &target_url,
    );
    if !xl_cfg.username.trim().is_empty() {
        out_req = out_req.basic_auth(xl_cfg.username.trim(), Some(xl_cfg.password.as_str()));
    }
    for (k, v) in headers.iter() {
        let name = k.as_str();
        if (matches!(name, "content-type" | "accept" | "accept-language" | "cookie" | "user-agent" | "pan-auth" | "authorization")
            || name.starts_with("x-"))
            && let Ok(val) = v.to_str()
        {
            out_req = out_req.header(name, val);
        }
    }
    out_req = out_req.header("origin", &base).header("referer", format!("{}/", base));
    if !body_bytes.is_empty() {
        out_req = out_req.body(body_bytes.to_vec());
    }

    let upstream = out_req
        .send()
        .await
        .map_err(|e| AppError::Internal(format!("连接迅雷服务失败: {}", e)))?;

    let status = StatusCode::from_u16(upstream.status().as_u16()).unwrap_or(StatusCode::OK);
    let mut builder = Response::builder().status(status);
    for (k, v) in upstream.headers().iter() {
        let name = k.as_str();
        if matches!(name, "content-type" | "cache-control") {
            builder = builder.header(k.as_str(), v.as_bytes());
        } else if name == "set-cookie"
            && let Ok(sc) = v.to_str()
        {
            // 移除可能阻断同源 HTTP iframe 的 Secure / Domain 属性
            let cleaned: Vec<&str> = sc
                .split(';')
                .map(|part| part.trim())
                .filter(|part| {
                    let low = part.to_ascii_lowercase();
                    !low.starts_with("domain=") && low != "secure"
                })
                .collect();
            builder = builder.header("set-cookie", cleaned.join("; "));
        } else if name == "location"
            && let Ok(loc) = v.to_str()
        {
            let rewritten = if loc.starts_with("/webman/") {
                loc.to_string()
            } else if loc.starts_with('/') {
                format!("/api/v1/downloads/xunlei/ui{}", loc)
            } else if let Some(stripped) = loc.strip_prefix(&base) {
                if stripped.starts_with("/webman/") {
                    stripped.to_string()
                } else {
                    format!("/api/v1/downloads/xunlei/ui{}", stripped)
                }
            } else {
                loc.to_string()
            };
            let rewritten = if query.contains("korafs_qr=1") && !rewritten.contains("korafs_qr=1") {
                if rewritten.contains('?') {
                    format!("{}&korafs_qr=1", rewritten)
                } else {
                    format!("{}?korafs_qr=1", rewritten)
                }
            } else {
                rewritten
            };
            builder = builder.header("location", rewritten);
        }
    }
    let is_html = upstream
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_ascii_lowercase().contains("text/html"))
        .unwrap_or(false);
    let qr_mode = query.contains("korafs_qr=1")
        || headers
            .get("referer")
            .and_then(|v| v.to_str().ok())
            .map(|s| s.contains("korafs_qr=1"))
            .unwrap_or(false);
    let resp_bytes = upstream
        .bytes()
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?;
    if is_html && qr_mode {
        let mut html = String::from_utf8_lossy(&resp_bytes).into_owned();
        // 仅注入轻量登录成功探测桥（插入 <head> 早于迅雷主脚本执行），不遮挡迅雷原生二维码、协议勾选与刷新按钮
        let inject = r#"<script id="korafs-xl-qr-bridge">
(function(){
  if (window.__korafsXlBridge) return;
  window.__korafsXlBridge = true;
  var notified = false;
  function notifyLoggedIn() {
    if (notified) return;
    notified = true;
    try { window.parent.postMessage({ type: 'korafs-xunlei-logged-in' }, window.location.origin); } catch (_) {}
  }
  function checkPayload(u, d) {
    if (!d || typeof d !== 'object') return;
    if (u.indexOf('/auth/qrlogin/status') >= 0 && (d.status === 'complete' || d.state === 'complete' || d.status === 'CONFIRMED')) {
      notifyLoggedIn();
      return;
    }
    if (u.indexOf('/device/info/watch') >= 0 && d.user && (d.user.name || d.user.id)) {
      notifyLoggedIn();
      return;
    }
    if ((u.indexOf('/drive/v1/user') >= 0 || u.indexOf('/drive/v1/tasks') >= 0 || u.indexOf('/device/authlogin') >= 0)
        && (d.nickname || d.name || d.uid || d.user_id || (d.user && d.user.id) || Array.isArray(d.tasks))) {
      notifyLoggedIn();
    }
  }
  function isWatchedUrl(u) {
    return u.indexOf('/auth/qrlogin/status') >= 0
      || u.indexOf('/device/info/watch') >= 0
      || u.indexOf('/device/authlogin') >= 0
      || u.indexOf('/drive/v1/user') >= 0
      || u.indexOf('/drive/v1/tasks') >= 0;
  }
  var origFetch = window.fetch;
  if (typeof origFetch === 'function') {
    window.fetch = function() {
      var p = origFetch.apply(this, arguments);
      try {
        var u = String((arguments[0] && arguments[0].url) || arguments[0] || '');
        if (isWatchedUrl(u)) {
          p.then(function(res){
            if (res && res.ok) {
              res.clone().json().then(function(d){ checkPayload(u, d); }).catch(function(){});
            }
          }).catch(function(){});
        }
      } catch (_) {}
      return p;
    };
  }
  var origOpen = XMLHttpRequest.prototype.open;
  var origSend = XMLHttpRequest.prototype.send;
  if (origOpen && origSend) {
    XMLHttpRequest.prototype.open = function(m, url) {
      this.__korafsUrl = String(url || '');
      return origOpen.apply(this, arguments);
    };
    XMLHttpRequest.prototype.send = function() {
      var self = this;
      if (self.__korafsUrl && isWatchedUrl(self.__korafsUrl)) {
        self.addEventListener('load', function(){
          if (self.status >= 200 && self.status < 300) {
            try { checkPayload(self.__korafsUrl, JSON.parse(self.responseText || '{}')); } catch (_) {}
          }
        });
      }
      return origSend.apply(this, arguments);
    };
  }
})();
</script>"#;
        if let Some(pos) = html.find("<head>") {
            html.insert_str(pos + "<head>".len(), inject);
        } else if let Some(pos) = html.find("</head>") {
            html.insert_str(pos, inject);
        } else {
            html.insert_str(0, inject);
        }
        return builder
            .body(Body::from(html.into_bytes()))
            .map_err(|e| AppError::Internal(e.to_string()));
    }
    builder
        .body(Body::from(resp_bytes))
        .map_err(|e| AppError::Internal(e.to_string()))
}
