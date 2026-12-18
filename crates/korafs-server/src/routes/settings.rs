use super::app_version;
use super::downloaders::{apply_downloader_req_fields, UpdateDownloadersReq};
use axum::{
    body::{Body, Bytes},
    extract::{Query, State},
    http::{header, HeaderMap, StatusCode},
    response::Response,
    Json,
};
use korafs_auth::jwt::AuthUser;
use korafs_core::{
    config::WebDavConfig,
    context::{resolve_dynamic_base_url, CoreState},
    error::AppError,
};
use korafs_downloader::hub::DownloaderHub;
use korafs_fs::webdav::WebDavManager;
use serde::Deserialize;
use std::sync::Arc;

pub(crate) async fn get_public_ui(
    State(core): State<CoreState>,
) -> Json<korafs_core::config::UiConfig> {
    let cfg = core.live_config.read().await;
    Json(cfg.ui.clone())
}

fn build_webdav_url(headers: &HeaderMap, fallback_listen: &str, dav_port: u16) -> String {
    let base = resolve_dynamic_base_url(headers, fallback_listen);
    let (scheme, rest) = base.split_once("://").unwrap_or(("http", "127.0.0.1"));
    let host_only = if rest.starts_with('[') {
        rest.split_once(']')
            .map(|(h, _)| format!("{h}]"))
            .unwrap_or_else(|| rest.to_string())
    } else {
        rest.split(':').next().unwrap_or("127.0.0.1").to_string()
    };
    let dav_scheme = if scheme == "https" && dav_port == 443 {
        "https"
    } else {
        "http"
    };
    format!("{dav_scheme}://{host_only}:{dav_port}/")
}

pub(crate) async fn get_webdav_settings(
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
pub(crate) struct UpdateWebDavReq {
    enabled: bool,
    port: u16,
    #[serde(default)]
    root_dir: String,
    #[serde(default)]
    readonly: bool,
    username: String,
    password: String,
}

pub(crate) async fn update_webdav_settings(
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
        .unwrap_or(8090);
    if req.enabled && req.port == main_port {
        return Err(AppError::BadRequest(
            "WebDAV 端口不能与主 Web 服务端口相同（端口已被占用）".into(),
        ));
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
pub(crate) struct HostDirQuery {
    #[serde(default)]
    path: String,
}

pub(crate) async fn list_host_dirs(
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

pub(crate) async fn get_settings(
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
    glass_opacity: Option<u8>,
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
        Err(AppError::BadRequest(format!("颜色格式应为 #RRGGBB：{s}")))
    }
}

#[derive(Deserialize)]
pub(crate) struct UpdateSettingsReq {
    root_dir: Option<String>,
    downloaders: Option<UpdateDownloadersReq>,
    ui: Option<UpdateUiReq>,
}

pub(crate) async fn update_settings(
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
        korafs_fs::ops::invalidate_dir_cache_for(&dir_path);
        core.mounts.set_root(dir_path);
        cfg.mounts = core.mounts.list_mounts();
        let _ = core.fs_events.send("*".to_string());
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
                "carbon_dark"
                | "porcelain_light"
                | "obsidian_ember"
                | "slate_mist"
                | "graphite_indigo"
                | "warm_linen"
                | "custom" => norm,
                _ => "carbon_dark".into(),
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
                "focused" | "split" | "elevated" | "clock" | "minimal" => norm,
                "centered" | "glass" => "elevated".into(),
                "floating" => "split".into(),
                "card" => "focused".into(),
                _ => "focused".into(),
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
                "kora_grid" | "warm_linen" | "aurora" | "dots" | "grid" | "waves" | "prism"
                | "custom" => norm,
                _ => String::new(),
            };
        }
        if let Some(v) = ui.bg_custom {
            cfg.ui.bg_custom = v.trim().chars().take(1024).collect();
        }
        if let Some(v) = ui.glass_opacity {
            cfg.ui.glass_opacity = v.clamp(20, 100);
        }
        if let Some(v) = ui.icon_pack {
            let norm = v.trim().to_lowercase();
            cfg.ui.icon_pack = match norm.as_str() {
                "folded" | "vivid" | "minimal" | "pastel" => norm,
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
                let _ =
                    tokio::fs::remove_file(asset_dir.join(format!("custom_bg.{old_ext}"))).await;
            }
        }
        if !cfg.ui.site_icon_url.starts_with("/api/v1/public/icon") {
            for old_ext in ["png", "jpg", "webp", "svg", "gif", "ico"] {
                let _ =
                    tokio::fs::remove_file(asset_dir.join(format!("site_icon.{old_ext}"))).await;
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
    let head = std::str::from_utf8(&bytes[..bytes.len().min(2048)])
        .unwrap_or("")
        .trim_start_matches('\u{feff}')
        .trim_start();
    let head_lower = head.to_lowercase();
    if (head_lower.starts_with("<svg")
        || head_lower.starts_with("<?xml")
        || head_lower.contains("<svg"))
        && !head_lower.contains("<script")
    {
        return Some(("svg", "image/svg+xml"));
    }
    None
}

pub(crate) async fn upload_custom_bg(
    user: AuthUser,
    State(core): State<CoreState>,
    body: Bytes,
) -> Result<Json<serde_json::Value>, AppError> {
    if !user.is_admin() {
        return Err(AppError::Forbidden("需要管理员权限".into()));
    }
    if body.is_empty() || body.len() > 25 * 1024 * 1024 {
        return Err(AppError::BadRequest("图片大小需在 25MB 以内".into()));
    }
    let (ext, _) = detect_icon_or_bg_format(&body).ok_or_else(|| {
        AppError::BadRequest("不支持的图片格式，请上传 PNG / JPG / WebP / GIF / SVG".into())
    })?;

    let dir = data_asset_dir(&core);
    tokio::fs::create_dir_all(&dir).await?;
    for old_ext in ["jpg", "png", "webp", "svg", "gif", "ico"] {
        let _ = tokio::fs::remove_file(dir.join(format!("custom_bg.{old_ext}"))).await;
    }
    let target = dir.join(format!("custom_bg.{ext}"));
    tokio::fs::write(&target, &body).await?;

    let url = format!("/api/v1/public/bg?v={}", chrono::Utc::now().timestamp());
    let mut cfg = core.live_config.write().await;
    cfg.ui.bg_pattern = "custom".into();
    cfg.ui.bg_custom = url.clone();
    cfg.save(&core.config_path).map_err(AppError::Internal)?;

    Ok(Json(serde_json::json!({ "url": url })))
}

pub(crate) async fn serve_custom_bg(State(core): State<CoreState>) -> Result<Response, AppError> {
    let dir = data_asset_dir(&core);
    for (ext, mime) in [
        ("jpg", "image/jpeg"),
        ("png", "image/png"),
        ("webp", "image/webp"),
        ("svg", "image/svg+xml"),
        ("gif", "image/gif"),
        ("ico", "image/x-icon"),
    ] {
        let p = dir.join(format!("custom_bg.{ext}"));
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

pub(crate) async fn upload_site_icon(
    user: AuthUser,
    State(core): State<CoreState>,
    body: Bytes,
) -> Result<Json<serde_json::Value>, AppError> {
    if !user.is_admin() {
        return Err(AppError::Forbidden("需要管理员权限".into()));
    }
    if body.is_empty() || body.len() > 10 * 1024 * 1024 {
        return Err(AppError::BadRequest("图标大小需在 10MB 以内".into()));
    }
    let (ext, _) = detect_icon_or_bg_format(&body)
        .ok_or_else(|| AppError::BadRequest("仅支持 PNG / JPG / WebP / SVG / ICO 图标格式".into()))?;

    let dir = data_asset_dir(&core);
    tokio::fs::create_dir_all(&dir).await?;
    for old_ext in ["png", "jpg", "webp", "svg", "gif", "ico"] {
        let _ = tokio::fs::remove_file(dir.join(format!("site_icon.{old_ext}"))).await;
    }
    tokio::fs::write(dir.join(format!("site_icon.{ext}")), &body).await?;

    let url = format!("/api/v1/public/icon?v={}", chrono::Utc::now().timestamp());
    let mut cfg = core.live_config.write().await;
    cfg.ui.site_icon_url = url.clone();
    cfg.save(&core.config_path).map_err(AppError::Internal)?;

    Ok(Json(serde_json::json!({ "url": url })))
}

pub(crate) async fn serve_site_icon(State(core): State<CoreState>) -> Result<Response, AppError> {
    let dir = data_asset_dir(&core);
    for (ext, mime) in [
        ("png", "image/png"),
        ("ico", "image/x-icon"),
        ("svg", "image/svg+xml"),
        ("webp", "image/webp"),
        ("jpg", "image/jpeg"),
        ("gif", "image/gif"),
    ] {
        let p = dir.join(format!("site_icon.{ext}"));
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

fn parse_semver(s: &str) -> (u64, u64, u64, bool) {
    let trimmed = s.trim().trim_start_matches(['v', 'V']);
    let without_build = trimmed.split('+').next().unwrap_or("");
    let (core_ver, has_pre) = match without_build.split_once('-') {
        Some((c, pre)) => (c, !pre.is_empty()),
        None => (without_build, false),
    };
    let mut parts = core_ver.split('.');
    let major = parts.next().and_then(|x| x.parse().ok()).unwrap_or(0);
    let minor = parts.next().and_then(|x| x.parse().ok()).unwrap_or(0);
    let patch = parts.next().and_then(|x| x.parse().ok()).unwrap_or(0);
    (major, minor, patch, !has_pre)
}

pub(crate) async fn check_update(user: AuthUser) -> Result<Json<serde_json::Value>, AppError> {
    if !user.is_admin() {
        return Err(AppError::Forbidden("需要管理员权限".into()));
    }
    let current = app_version();
    let releases_url = "https://github.com/88860/korafs/releases";
    const UA: &str = concat!("KoraFS/", env!("CARGO_PKG_VERSION"));
    static UPDATE_CLIENT: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
    let client = UPDATE_CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(10))
            .build()
            .unwrap_or_default()
    });
    let resp = client
        .get("https://api.github.com/repos/88860/korafs/releases/latest")
        .header("User-Agent", UA)
        .header("Accept", "application/vnd.github+json")
        .send()
        .await
        .map_err(|e| AppError::Internal(format!("连接 GitHub 检查更新失败: {e}")))?;

    let status = resp.status();
    if status.is_success() {
        let v: serde_json::Value = resp
            .json()
            .await
            .map_err(|e| AppError::Internal(e.to_string()))?;
        let latest = v["tag_name"].as_str().unwrap_or(current);
        let has_update = parse_semver(latest) > parse_semver(current);
        let raw_url = v["html_url"].as_str().unwrap_or(releases_url);
        let safe_url = if raw_url.starts_with("https://github.com/88860/korafs/") { raw_url } else { releases_url };
        return Ok(Json(serde_json::json!({
            "current_version": current,
            "latest_version": latest,
            "has_update": has_update,
            "release_url": safe_url,
            "notes": v["body"].as_str().unwrap_or(""),
            "published_at": v["published_at"].as_str().unwrap_or(""),
        })));
    }

    // 404 表示仓库暂未发布正式 GitHub Release（严格跟随 Releases，不回退读取裸 Git Tag）
    if status == reqwest::StatusCode::NOT_FOUND {
        return Ok(Json(serde_json::json!({
            "current_version": current,
            "latest_version": current,
            "has_update": false,
            "release_url": releases_url,
            "notes": "",
            "published_at": "",
        })));
    }

    // 403/429 触发 GitHub API 匿名限流时，改用免限流的 /releases/latest 302 跳转头解析最新 Release 版本号
    if status == reqwest::StatusCode::FORBIDDEN
        || status == reqwest::StatusCode::TOO_MANY_REQUESTS
    {
        static UPDATE_NO_REDIR_CLIENT: std::sync::OnceLock<reqwest::Client> =
            std::sync::OnceLock::new();
        let no_redir = UPDATE_NO_REDIR_CLIENT.get_or_init(|| {
            reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(10))
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .unwrap_or_default()
        });
        if let Ok(r2) = no_redir
            .get("https://github.com/88860/korafs/releases/latest")
            .header("User-Agent", UA)
            .send()
            .await
        {
            if let Some(loc) = r2
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|v| v.to_str().ok())
                && let Some(tag) = extract_release_tag_from_location(loc)
            {
                let has_update = parse_semver(tag) > parse_semver(current);
                let safe_loc = if loc.starts_with("https://github.com/88860/korafs/") { loc } else { releases_url };
                return Ok(Json(serde_json::json!({
                    "current_version": current,
                    "latest_version": tag,
                    "has_update": has_update,
                    "release_url": safe_loc,
                    "notes": "",
                    "published_at": "",
                })));
            }
            if r2.status().is_success() || r2.status().is_redirection() {
                return Ok(Json(serde_json::json!({
                    "current_version": current,
                    "latest_version": current,
                    "has_update": false,
                    "release_url": releases_url,
                    "notes": "",
                    "published_at": "",
                })));
            }
        }
    }

    Err(AppError::Internal(format!("GitHub 返回状态 {status}")))
}

fn extract_release_tag_from_location(loc: &str) -> Option<&str> {
    let (_, tag) = loc.rsplit_once("/releases/tag/")?;
    let tag = tag.split(['?', '#']).next().unwrap_or(tag).trim();
    if tag.is_empty() { None } else { Some(tag) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semver_and_release_location_parsing() {
        assert_eq!(parse_semver("v1.1.0"), (1, 1, 0, true));
        assert!(parse_semver("v1.2.0") > parse_semver("v1.1.0"));
        assert!(parse_semver("v1.2.0") > parse_semver("v1.2.0-rc.1"));
        assert!(parse_semver("v1.1.0") == parse_semver("1.1.0"));
        assert_eq!(
            extract_release_tag_from_location("https://github.com/88860/korafs/releases/tag/v1.1.0"),
            Some("v1.1.0")
        );
        assert_eq!(
            extract_release_tag_from_location("https://github.com/88860/korafs/releases"),
            None
        );
    }
}
