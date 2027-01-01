pub(crate) mod downloaders;
mod events;
mod settings;
pub(crate) mod static_assets;
mod tls;
mod update;
mod xunlei_proxy;

use crate::security::security_middleware;
use crate::state::AppState;
use axum::{
    extract::{DefaultBodyLimit, State},
    http::{header, StatusCode},
    middleware,
    routing::{delete, get, post, put},
    Json, Router,
};
use korafs_auth::jwt::AuthUser;
use korafs_core::{build_info::app_version, context::CoreState, error::AppError};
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
        if let Some(cc) = response
            .headers()
            .get(header::CACHE_CONTROL)
            .and_then(|v| v.to_str().ok())
            && cc.contains("no-transform")
        {
            return false;
        }
        if response.body().size_hint().exact().is_some_and(|n| n < 256) {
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
            || ct.starts_with("font/woff2")
            || ct.starts_with("text/event-stream")
            || ct.starts_with("application/pdf")
            || ct.contains("zip")
            || ct.contains("gzip")
            || ct.contains("rar")
            || ct.contains("x-xz")
            || ct.contains("bzip2")
            || ct.contains("zstd")
            || ct.contains("7z")
            || ct.contains("octet-stream")
            || ct.contains("mp2t")
        {
            return false;
        }
        NotForContentType::GRPC.should_compress(response)
    }
}

pub(crate) fn config_write_lock() -> &'static tokio::sync::Mutex<()> {
    static LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    &LOCK
}

async fn api_fallback(_user: AuthUser) -> AppError {
    AppError::NotFound("接口不存在".into())
}

pub(crate) fn build_router(state: AppState) -> Router {
    let api = Router::new()
        .route(
            "/health",
            get(|_user: AuthUser| async {
                Json(serde_json::json!({
                    "status": "ok",
                    "service": "korafs",
                    "version": app_version(),
                    "commit": korafs_core::build_info::git_sha(),
                    "built_at": korafs_core::build_info::build_time(),
                    "target": korafs_core::build_info::build_target(),
                }))
            }),
        )
        // 1. 认证与多账号权限管理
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
        // 2. 系统设置、公共 UI 外观、自定义背景/图标、WebDAV、TLS 与版本更新检测
        .route("/public/ui", get(settings::get_public_ui))
        .route("/public/bg", get(settings::serve_custom_bg))
        .route("/public/icon", get(settings::serve_site_icon))
        .route(
            "/settings",
            get(settings::get_settings).put(settings::update_settings),
        )
        .route(
            "/settings/webdav",
            get(settings::get_webdav_settings).put(settings::update_webdav_settings),
        )
        .route(
            "/settings/tls",
            get(tls::get_tls_settings).put(tls::update_tls_settings),
        )
        .route(
            "/settings/tls/upload",
            post(tls::upload_tls_cert).layer(DefaultBodyLimit::max(2 * 1024 * 1024)),
        )
        .route(
            "/settings/tls/self-signed",
            post(tls::generate_self_signed_tls_cert),
        )
        .route("/settings/tls/reload", post(tls::reload_tls_cert))
        .route("/settings/tls/cert", delete(tls::delete_tls_cert))
        .route("/settings/dirs", get(settings::list_host_dirs))
        .route(
            "/settings/bg",
            post(settings::upload_custom_bg).layer(DefaultBodyLimit::max(25 * 1024 * 1024)),
        )
        .route(
            "/settings/icon",
            post(settings::upload_site_icon).layer(DefaultBodyLimit::max(10 * 1024 * 1024)),
        )
        .route(
            "/settings/downloaders/test",
            post(downloaders::test_downloaders),
        )
        .route(
            "/settings/downloaders/status",
            get(downloaders::get_downloaders_status),
        )
        .route(
            "/settings/downloaders/apply",
            post(downloaders::apply_downloaders_settings),
        )
        .route(
            "/settings/downloaders/versions",
            get(downloaders::get_downloaders_versions),
        )
        .route(
            "/settings/downloaders/{engine}/install",
            post(downloaders::install_single_downloader),
        )
        .route(
            "/settings/downloaders/{engine}/update",
            post(downloaders::update_single_downloader),
        )
        .route(
            "/settings/downloaders/{engine}/uninstall",
            post(downloaders::uninstall_single_downloader),
        )
        .route("/system/update", get(update::check_update))
        .route("/system/update/apply", post(update::apply_update))
        // 3. 挂载点、磁盘容量与文件管理（含可取消任务与零残留回退）
        .route(
            "/mounts",
            get(|user: AuthUser, State(core): State<CoreState>| async move {
                if !user.is_admin() {
                    let eff_ro = core
                        .mounts
                        .effective_readonly_for_user(&user.root_dir, user.readonly);
                    return Json(vec![serde_json::json!({
                        "name": "root",
                        "path": "",
                        "readonly": eff_ro,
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
        .route("/fs/events", get(events::fs_events_sse))
        .route("/fs/search", get(korafs_fs::search::search_files))
        .route("/fs/mkdir", post(korafs_fs::ops::mkdir))
        .route("/fs/rename", post(korafs_fs::ops::rename))
        .route("/fs/toggle-hidden", post(korafs_fs::ops::toggle_hidden))
        .route("/fs/properties", post(korafs_fs::ops::get_properties))
        .route("/fs/copy", post(korafs_fs::ops::copy_item))
        .route("/fs/move", post(korafs_fs::ops::move_item))
        .route("/fs/transfer-batch", post(korafs_fs::ops::transfer_batch))
        .route("/fs/delete", post(korafs_fs::ops::delete_item))
        .route("/fs/delete-batch", post(korafs_fs::ops::delete_batch))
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
        .route(
            "/fs/direct-ticket",
            post(korafs_fs::stream::create_direct_ticket),
        )
        // 4. 小文件 1-RTT 直传 + 大文件分片断点续传上传
        .route(
            "/fs/upload/direct",
            put(korafs_fs::upload::direct_upload)
                .layer(DefaultBodyLimit::max(16 * 1024 * 1024)),
        )
        .route("/fs/upload/init", post(korafs_fs::upload::init_upload))
        .route(
            "/fs/upload/{id}",
            get(korafs_fs::upload::get_upload_status).delete(korafs_fs::upload::abort_upload),
        )
        .route(
            "/fs/upload/{id}/abort",
            post(korafs_fs::upload::abort_upload),
        )
        .route(
            "/fs/upload/{id}/{chunk}",
            put(korafs_fs::upload::put_chunk).layer(DefaultBodyLimit::max(64 * 1024 * 1024)),
        )
        .route(
            "/fs/upload/{id}/complete",
            post(korafs_fs::upload::complete_upload),
        )
        // 5. 压缩包目录查看 + 异步解压/压缩 + 任务进度与取消回退
        .route("/fs/archive/list", get(korafs_fs::archive::list_archive))
        .route(
            "/fs/archive/extract",
            post(korafs_fs::archive::extract_archive),
        )
        .route(
            "/fs/archive/compress",
            post(korafs_fs::archive::compress_archive),
        )
        .route("/tasks", get(korafs_fs::tasks::list_tasks))
        .route("/tasks/{id}", get(korafs_fs::tasks::get_task))
        .route("/tasks/{id}/cancel", post(korafs_fs::tasks::cancel_task))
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
        .route("/media/preview", get(korafs_media::hls::preview_frame_handler))
        .route("/media/hls/start", post(korafs_media::hls::start_hls))
        .route(
            "/media/hls/{id}/heartbeat",
            post(korafs_media::hls::heartbeat_hls),
        )
        .route("/media/hls/{id}/stop", post(korafs_media::hls::stop_hls))
        .route("/media/hls/{id}", delete(korafs_media::hls::stop_hls))
        .route(
            "/media/hls/{id}/{file}",
            get(korafs_media::hls::serve_hls_file),
        )
        .route(
            "/media/subtitle/search",
            get(korafs_media::subtitle::search_subtitles),
        )
        .route(
            "/media/subtitle/apply",
            post(korafs_media::subtitle::apply_subtitle),
        )
        .route(
            "/media/subtitle/extract",
            get(korafs_media::subtitle::extract_embedded_subtitle),
        )
        .route(
            "/media/subtitle/file",
            get(korafs_media::subtitle::serve_external_subtitle),
        )
        // 8. 在线办公（OnlyOffice 可选集成 + 内置浏览器预览/编辑）
        .route(
            "/office/config",
            get(korafs_office::onlyoffice::get_editor_config),
        )
        .route(
            "/office/raw",
            get(korafs_office::onlyoffice::serve_office_raw)
                .head(korafs_office::onlyoffice::serve_office_raw),
        )
        .route(
            "/office/callback",
            post(korafs_office::onlyoffice::office_callback),
        )
        // 9. 统一下载管理（qBittorrent / aria2 / Transmission / 迅雷）
        .route("/downloads/engines", get(korafs_downloader::hub::list_engines))
        .route("/downloads/defaults", get(korafs_downloader::hub::get_defaults))
        .route("/downloads", get(korafs_downloader::hub::list_tasks))
        .route("/downloads/inspect", post(korafs_downloader::hub::inspect_link))
        .route(
            "/downloads/torrent/inspect",
            post(korafs_downloader::hub::inspect_torrent)
                .layer(DefaultBodyLimit::max(16 * 1024 * 1024)),
        )
        .route(
            "/downloads/torrent/add",
            post(korafs_downloader::hub::add_torrent)
                .layer(DefaultBodyLimit::max(16 * 1024 * 1024)),
        )
        .route(
            "/downloads/commit",
            post(korafs_downloader::hub::commit_download),
        )
        .route("/downloads/add", post(korafs_downloader::hub::add_task))
        .route(
            "/downloads/batch-add",
            post(korafs_downloader::hub::batch_add_tasks),
        )
        .route(
            "/downloads/batch-control",
            post(korafs_downloader::hub::batch_control_tasks),
        )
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
            axum::routing::any(xunlei_proxy::proxy_xunlei_ui_root),
        )
        .route(
            "/downloads/xunlei/ui/",
            axum::routing::any(xunlei_proxy::proxy_xunlei_ui_root),
        )
        .route(
            "/downloads/xunlei/ui/{*rest}",
            axum::routing::any(xunlei_proxy::proxy_xunlei_ui),
        )
        .route(
            "/downloads/{engine}/{id}/{action}",
            post(korafs_downloader::hub::control_task),
        )
        .fallback(api_fallback);

    Router::new()
        .nest("/api/v1", api)
        .route(
            "/webman/{*rest}",
            axum::routing::any(xunlei_proxy::proxy_xunlei_webman),
        )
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
        .layer(middleware::from_fn_with_state(
            state.clone(),
            tls::https_redirect_middleware,
        ))
        .layer(middleware::from_fn_with_state(
            state.core.clone(),
            crate::security::csrf_middleware,
        ))
        .layer(middleware::from_fn(security_middleware))
        .layer(TraceLayer::new_for_http())
        .with_state(state)
}
