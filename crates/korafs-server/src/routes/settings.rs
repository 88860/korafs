use korafs_core::build_info::app_version;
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
    context::{resolve_server_base_url, CoreState, RequestPeerInfo},
    error::AppError,
};
use korafs_downloader::hub::DownloaderHub;
use korafs_fs::webdav::WebDavManager;
use serde::Deserialize;
use std::sync::Arc;

pub(crate) async fn get_public_ui(
    State(core): State<CoreState>,
) -> Json<serde_json::Value> {
    let cfg = core.live_config.read().await;
    let mut val = serde_json::to_value(&cfg.ui).unwrap_or_else(|_| serde_json::json!({}));
    if let Some(obj) = val.as_object_mut() {
        obj.insert("app_version".into(), serde_json::json!(app_version()));
    }
    Json(val)
}

fn build_webdav_url(
    headers: &HeaderMap,
    peer: Option<&RequestPeerInfo>,
    trusted_proxies: &[String],
    fallback_listen: &str,
    dav_port: u16,
) -> String {
    let base = resolve_server_base_url(headers, peer, trusted_proxies, fallback_listen);
    let (scheme, rest) = base.split_once("://").unwrap_or(("http", "127.0.0.1"));
    let stripped = korafs_core::context::strip_host_port(rest);
    let host_only = if rest.starts_with('[') {
        format!("[{stripped}]")
    } else {
        stripped.to_string()
    };
    let dav_scheme = if scheme == "https" && dav_port == 443 {
        "https"
    } else {
        "http"
    };
    format!("{dav_scheme}://{host_only}:{dav_port}/")
}

fn primary_root_path(core: &CoreState) -> std::path::PathBuf {
    core.mounts
        .primary_root_path()
        .unwrap_or_else(|| std::path::PathBuf::from("./data/files"))
}

fn is_safe_ui_url(raw: &str) -> bool {
    let s = raw.trim();
    if s.is_empty() {
        return true;
    }
    if s.chars().any(|c| c.is_control() || c.is_whitespace() || matches!(c, '"' | '\'' | '<' | '>')) {
        return false;
    }
    if s.starts_with('/') {
        return !s.starts_with("//");
    }
    let low = s.to_ascii_lowercase();
    low.starts_with("http://") || low.starts_with("https://")
}

fn svg_contains_script_or_event_handler(lower: &str) -> bool {
    const FORBIDDEN_SUBSTRINGS: &[&str] = &[
        "<script",
        ":script",
        "<foreignobject",
        "<iframe",
        "<object",
        "<embed",
        "<!entity",
        "<!doctype",
        "javascript:",
        "vbscript:",
        "data:",
        "&#",
    ];
    if FORBIDDEN_SUBSTRINGS.iter().any(|s| lower.contains(s)) {
        return true;
    }
    if (lower.contains("<animate") || lower.contains("<set")) && lower.contains("href") {
        return true;
    }
    let bytes = lower.as_bytes();
    for i in 0..bytes.len().saturating_sub(3) {
        if bytes[i] == b'o'
            && bytes[i + 1] == b'n'
            && (i == 0 || bytes[i - 1].is_ascii_whitespace() || bytes[i - 1] == b'/' || bytes[i - 1] == b'"' || bytes[i - 1] == b'\'')
        {
            let mut j = i + 2;
            while j < bytes.len() && bytes[j].is_ascii_lowercase() {
                j += 1;
            }
            if j > i + 2 {
                while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                    j += 1;
                }
                if j < bytes.len() && bytes[j] == b'=' {
                    return true;
                }
            }
        }
    }
    false
}

async fn save_live_config(
    core: &CoreState,
    next: korafs_core::config::Config,
    _cfg_guard: &tokio::sync::MutexGuard<'_, ()>,
) -> Result<(), AppError> {
    let cfg_path = core.config_path.clone();
    let to_save = next.clone();
    tokio::task::spawn_blocking(move || to_save.save(&cfg_path))
        .await
        .map_err(|e| AppError::Internal(format!("保存配置文件任务异常: {e}")))?
        .map_err(AppError::Internal)?;
    *core.live_config.write().await = next;
    Ok(())
}

pub(crate) async fn get_webdav_settings(
    user: AuthUser,
    headers: HeaderMap,
    peer: Option<axum::extract::Extension<RequestPeerInfo>>,
    State(core): State<CoreState>,
    State(webdav): State<Arc<WebDavManager>>,
) -> Result<Json<serde_json::Value>, AppError> {
    if !user.is_admin() {
        return Err(AppError::Forbidden("需要管理员权限".into()));
    }
    let (dav, listen_addr, trusted) = {
        let cfg = core.live_config.read().await;
        (
            cfg.webdav.clone(),
            cfg.server.listen.clone(),
            cfg.server.trusted_proxies.clone(),
        )
    };
    let default_root = core
        .mounts
        .primary_root_path()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    let status = webdav.current_status().await;
    let url = build_webdav_url(&headers, peer.as_ref().map(|e| &e.0), &trusted, &listen_addr, dav.port);
    Ok(Json(serde_json::json!({
        "enabled": dav.enabled,
        "port": dav.port,
        "root_dir": if dav.root_dir.trim().is_empty() { default_root } else { dav.root_dir },
        "readonly": dav.readonly,
        "username": dav.username,
        "has_password": !dav.password.is_empty(),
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
    #[serde(default)]
    password: String,
}

pub(crate) async fn update_webdav_settings(
    user: AuthUser,
    headers: HeaderMap,
    peer: Option<axum::extract::Extension<RequestPeerInfo>>,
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

    let (listen_addr, tls_enabled, tls_port, trusted, prev_dav_pw) = {
        let cfg = core.live_config.read().await;
        (
            cfg.server.listen.clone(),
            cfg.server.tls.enabled,
            cfg.server.tls.https_port,
            cfg.server.trusted_proxies.clone(),
            cfg.webdav.password.clone(),
        )
    };
    let eff_tls_port = if tls_port == 0 { 8443 } else { tls_port };
    if req.enabled && tls_enabled && req.port == eff_tls_port {
        return Err(AppError::BadRequest(
            "WebDAV 端口不能与 HTTPS 服务端口相同（端口已被占用）".into(),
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

    let fallback_root = primary_root_path(&core);
    let next_pw = if req.password.is_empty() {
        prev_dav_pw
    } else {
        req.password
    };

    let new_dav = WebDavConfig {
        enabled: req.enabled,
        port: req.port,
        root_dir: trimmed_root.clone(),
        readonly: req.readonly,
        username: req.username.trim().to_string(),
        password: next_pw,
    };

    let cfg_guard = super::config_write_lock().lock().await;
    let status = webdav
        .reload(
            &new_dav,
            fallback_root.clone(),
            core.db.clone(),
            core.config.media.thumbs_dir.clone(),
        )
        .await;
    let ok = !new_dav.enabled || status.running;
    if ok {
        let mut next_cfg = core.live_config.read().await.clone();
        next_cfg.webdav = new_dav.clone();
        save_live_config(&core, next_cfg, &cfg_guard).await?;
    }
    drop(cfg_guard);
    let url = build_webdav_url(&headers, peer.as_ref().map(|e| &e.0), &trusted, &listen_addr, new_dav.port);
    Ok(Json(serde_json::json!({
        "ok": ok,
        "enabled": new_dav.enabled,
        "port": new_dav.port,
        "root_dir": if new_dav.root_dir.is_empty() { fallback_root.to_string_lossy().into_owned() } else { new_dav.root_dir },
        "readonly": new_dav.readonly,
        "username": new_dav.username,
        "has_password": !new_dav.password.is_empty(),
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
        .primary_root_path()
        .unwrap_or_else(|| std::path::PathBuf::from("/"));
    let target = if q.path.trim().is_empty() {
        default_root
    } else {
        std::path::PathBuf::from(q.path.trim())
    };
    let canon = tokio::fs::canonicalize(&target)
        .await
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
    dirs.sort_by_cached_key(|a| a["name"].as_str().unwrap_or("").to_lowercase());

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
        .primary_root_path()
        .map(|p| p.to_string_lossy().into_owned())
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

    let _dl_op_guard = if req.downloaders.is_some() {
        Some(super::downloaders::downloader_op_lock().lock().await)
    } else {
        None
    };
    let cfg_guard = super::config_write_lock().lock().await;
    let mut cfg = core.live_config.read().await.clone();
    let old_mount_paths: Vec<std::path::PathBuf> =
        core.mounts.list_mounts().into_iter().map(|m| m.path).collect();
    let mut next_mounts: Option<std::path::PathBuf> = None;
    let mut reload_dl = false;

    if let Some(dir_path) = valid_root_dir {
        next_mounts = Some(dir_path.clone());
        if let Some(first) = cfg.mounts.first_mut() {
            first.path = dir_path;
        } else {
            cfg.mounts.push(korafs_core::config::MountConfig {
                name: "root".into(),
                path: dir_path,
                nginx_internal_prefix: "/_internal/root".into(),
                readonly: false,
            });
        }
    }

    let mut clean_old_bg = false;
    let mut clean_old_icon = false;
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
            let trimmed: String = v.trim().chars().take(120).collect();
            cfg.ui.site_title = if trimmed.is_empty() {
                "KoraFS".into()
            } else {
                trimmed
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
                "dots" | "grid" | "custom" => norm,
                "kora_grid" => "grid".into(),
                _ => String::new(),
            };
        }
        if let Some(v) = ui.bg_custom {
            let trimmed: String = v.trim().chars().take(1024).collect();
            if !is_safe_ui_url(&trimmed) {
                return Err(AppError::BadRequest("自定义背景 URL 格式无效".into()));
            }
            cfg.ui.bg_custom = trimmed;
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
            let trimmed: String = v.trim().chars().take(512).collect();
            if !is_safe_ui_url(&trimmed) {
                return Err(AppError::BadRequest("站点图标 URL 格式无效".into()));
            }
            cfg.ui.site_icon_url = trimmed;
        }
        if let Some(v) = ui.login_title {
            cfg.ui.login_title = v.trim().chars().take(120).collect();
        }
        if let Some(v) = ui.login_subtitle {
            cfg.ui.login_subtitle = v.trim().chars().take(240).collect();
        }
        if let Some(v) = ui.login_notice {
            cfg.ui.login_notice = v.trim().chars().take(1000).collect();
        }
        if let Some(v) = ui.login_button_text {
            cfg.ui.login_button_text = v.trim().chars().take(80).collect();
        }

        clean_old_bg = cfg.ui.bg_pattern != "custom" || !cfg.ui.bg_custom.starts_with("/api/v1/public/bg");
        clean_old_icon = !cfg.ui.site_icon_url.starts_with("/api/v1/public/icon");
    }

    if let Some(dl) = req.downloaders {
        apply_downloader_req_fields(&mut cfg.downloaders, dl)?;
        reload_dl = true;
    }

    let dl_to_reload = reload_dl.then(|| cfg.downloaders.clone());
    let next_mounts_cfg = next_mounts.is_some().then(|| cfg.mounts.clone());
    save_live_config(&core, cfg, &cfg_guard).await?;

    // 生命周期清理：切离自定义背景或清空站点图标时在配置锁内删除磁盘旧文件
    let asset_dir = data_asset_dir(&core);
    if clean_old_bg {
        for old_ext in ["jpg", "png", "webp", "svg", "gif", "ico"] {
            let _ = tokio::fs::remove_file(asset_dir.join(format!("custom_bg.{old_ext}"))).await;
        }
    }
    if clean_old_icon {
        for old_ext in ["png", "jpg", "webp", "svg", "gif", "ico"] {
            let _ = tokio::fs::remove_file(asset_dir.join(format!("site_icon.{old_ext}"))).await;
        }
    }
    drop(cfg_guard);

    if let Some(dir_path) = next_mounts {
        for old_p in old_mount_paths {
            korafs_fs::ops::invalidate_dir_cache_for(&old_p);
        }
        korafs_fs::ops::invalidate_dir_cache_for(&dir_path);
        if let Some(mounts_cfg) = next_mounts_cfg {
            core.mounts.set_mounts(&mounts_cfg);
        }
        let _ = core.fs_events.send("*".to_string());
    }
    if let Some(dl_cfg) = dl_to_reload {
        hub.reload(&dl_cfg);
    }

    Ok(Json(serde_json::json!({ "ok": true })))
}

fn data_asset_dir(core: &CoreState) -> std::path::PathBuf {
    let raw = std::path::Path::new(&core.config.server.db_path);
    let abs = if raw.is_absolute() {
        raw.to_path_buf()
    } else if let Some(cfg_dir) = core.config_path.parent().filter(|p| !p.as_os_str().is_empty()) {
        cfg_dir.join(raw)
    } else {
        raw.to_path_buf()
    };
    abs.parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(std::path::Path::to_path_buf)
        .unwrap_or_else(|| std::path::PathBuf::from("./data"))
}

fn detect_image_format(bytes: &[u8]) -> Option<(&'static str, &'static str)> {
    if bytes.len() >= 8 && bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some(("png", "image/png"))
    } else if bytes.len() >= 3 && bytes.starts_with(b"\xFF\xD8\xFF") {
        Some(("jpg", "image/jpeg"))
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some(("webp", "image/webp"))
    } else if bytes.len() >= 6 && (bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a")) {
        Some(("gif", "image/gif"))
    } else {
        None
    }
}

fn detect_icon_or_bg_format(bytes: &[u8]) -> Option<(&'static str, &'static str)> {
    if let Some(fmt) = detect_image_format(bytes) {
        return Some(fmt);
    }
    if bytes.len() >= 4 && &bytes[0..4] == b"\x00\x00\x01\x00" {
        return Some(("ico", "image/x-icon"));
    }
    let full = std::str::from_utf8(bytes)
        .ok()?
        .trim_start_matches('\u{feff}')
        .trim_start();
    let lower = full.to_ascii_lowercase();
    let mut head_end = lower.len().min(2048);
    while head_end > 0 && !lower.is_char_boundary(head_end) {
        head_end -= 1;
    }
    let head_lower = &lower[..head_end];
    if (head_lower.starts_with("<svg")
        || head_lower.starts_with("<?xml")
        || head_lower.contains("<svg"))
        && !svg_contains_script_or_event_handler(&lower)
    {
        return Some(("svg", "image/svg+xml"));
    }
    None
}

async fn write_ui_asset(
    core: &CoreState,
    prefix: &str,
    exts: &[&str],
    body: &Bytes,
    max_bytes: usize,
    size_err: &str,
    fmt_err: &str,
) -> Result<&'static str, AppError> {
    if body.is_empty() || body.len() > max_bytes {
        return Err(AppError::BadRequest(size_err.into()));
    }
    let (ext, _) = detect_icon_or_bg_format(body)
        .ok_or_else(|| AppError::BadRequest(fmt_err.into()))?;
    let dir = data_asset_dir(core);
    tokio::fs::create_dir_all(&dir).await?;
    let target = dir.join(format!("{prefix}.{ext}"));
    let tmp = dir.join(format!(".{prefix}.tmp.{}", uuid::Uuid::new_v4().simple()));
    tokio::fs::write(&tmp, body).await?;
    if let Err(e) = tokio::fs::rename(&tmp, &target).await {
        let _ = tokio::fs::remove_file(&tmp).await;
        return Err(e.into());
    }
    for old_ext in exts {
        if *old_ext != ext {
            let _ = tokio::fs::remove_file(dir.join(format!("{prefix}.{old_ext}"))).await;
        }
    }
    Ok(ext)
}

async fn serve_ui_asset(
    core: &CoreState,
    prefix: &str,
    exts: &[(&str, &str)],
    not_found_msg: &str,
) -> Result<Response, AppError> {
    let dir = data_asset_dir(core);
    for (ext, mime) in exts {
        let p = dir.join(format!("{prefix}.{ext}"));
        if let Ok(bytes) = tokio::fs::read(&p).await {
            let mut builder = Response::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, *mime)
                .header(header::CACHE_CONTROL, "public, max-age=86400");
            if *mime == "image/svg+xml" {
                builder = builder.header("Content-Security-Policy", "sandbox");
            }
            return builder
                .body(Body::from(bytes))
                .map_err(|e| AppError::Internal(e.to_string()));
        }
    }
    Err(AppError::NotFound(not_found_msg.into()))
}

pub(crate) async fn upload_custom_bg(
    user: AuthUser,
    State(core): State<CoreState>,
    body: Bytes,
) -> Result<Json<serde_json::Value>, AppError> {
    if !user.is_admin() {
        return Err(AppError::Forbidden("需要管理员权限".into()));
    }
    let cfg_guard = super::config_write_lock().lock().await;
    write_ui_asset(
        &core,
        "custom_bg",
        &["jpg", "png", "webp", "svg", "gif", "ico"],
        &body,
        25 * 1024 * 1024,
        "图片大小需在 25MB 以内",
        "不支持的图片格式，请上传 PNG / JPG / WebP / GIF / SVG",
    )
    .await?;
    let url = format!("/api/v1/public/bg?v={}", chrono::Utc::now().timestamp());
    let mut cfg = core.live_config.read().await.clone();
    cfg.ui.bg_pattern = "custom".into();
    cfg.ui.bg_custom = url.clone();
    save_live_config(&core, cfg, &cfg_guard).await?;
    drop(cfg_guard);
    Ok(Json(serde_json::json!({ "url": url })))
}

pub(crate) async fn serve_custom_bg(State(core): State<CoreState>) -> Result<Response, AppError> {
    serve_ui_asset(
        &core,
        "custom_bg",
        &[
            ("jpg", "image/jpeg"),
            ("png", "image/png"),
            ("webp", "image/webp"),
            ("svg", "image/svg+xml"),
            ("gif", "image/gif"),
            ("ico", "image/x-icon"),
        ],
        "背景图不存在",
    )
    .await
}

pub(crate) async fn upload_site_icon(
    user: AuthUser,
    State(core): State<CoreState>,
    body: Bytes,
) -> Result<Json<serde_json::Value>, AppError> {
    if !user.is_admin() {
        return Err(AppError::Forbidden("需要管理员权限".into()));
    }
    let cfg_guard = super::config_write_lock().lock().await;
    write_ui_asset(
        &core,
        "site_icon",
        &["png", "jpg", "webp", "svg", "gif", "ico"],
        &body,
        10 * 1024 * 1024,
        "图标大小需在 10MB 以内",
        "仅支持 PNG / JPG / WebP / SVG / ICO 图标格式",
    )
    .await?;
    let url = format!("/api/v1/public/icon?v={}", chrono::Utc::now().timestamp());
    let mut cfg = core.live_config.read().await.clone();
    cfg.ui.site_icon_url = url.clone();
    save_live_config(&core, cfg, &cfg_guard).await?;
    drop(cfg_guard);
    Ok(Json(serde_json::json!({ "url": url })))
}

pub(crate) async fn serve_site_icon(State(core): State<CoreState>) -> Result<Response, AppError> {
    serve_ui_asset(
        &core,
        "site_icon",
        &[
            ("png", "image/png"),
            ("ico", "image/x-icon"),
            ("svg", "image/svg+xml"),
            ("webp", "image/webp"),
            ("jpg", "image/jpeg"),
            ("gif", "image/gif"),
        ],
        "站点图标不存在",
    )
    .await
}
