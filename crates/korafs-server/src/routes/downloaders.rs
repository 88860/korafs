use axum::{
    extract::{Path, Query, State},
    Json,
};
use korafs_auth::jwt::AuthUser;
use korafs_core::{context::CoreState, error::AppError};
use korafs_downloader::{
    aria2::Aria2Engine,
    hub::DownloaderHub,
    qb::QbEngine,
    transmission::TransmissionClient,
    xunlei::XunleiClient,
};
use serde::Deserialize;
use std::sync::Arc;

#[derive(Deserialize)]
pub(crate) struct UpdateQbReq {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub username: String,
    pub password: Option<String>,
    pub save_path: Option<String>,
    pub auto_trackers: Option<bool>,
}

#[derive(Deserialize)]
pub(crate) struct UpdateAria2Req {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub rpc_url: String,
    pub secret: Option<String>,
    pub save_path: Option<String>,
    pub auto_trackers: Option<bool>,
}

#[derive(Deserialize)]
pub(crate) struct UpdateTransmissionReq {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub rpc_url: String,
    #[serde(default)]
    pub username: String,
    pub password: Option<String>,
    pub save_path: Option<String>,
    pub auto_trackers: Option<bool>,
}

#[derive(Deserialize)]
pub(crate) struct UpdateXunleiReq {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub username: String,
    pub password: Option<String>,
    pub save_path: Option<String>,
    pub account: Option<String>,
}

#[derive(Deserialize)]
pub(crate) struct UpdateDownloadersReq {
    pub qbittorrent: Option<UpdateQbReq>,
    pub aria2: Option<UpdateAria2Req>,
    pub transmission: Option<UpdateTransmissionReq>,
    pub xunlei: Option<UpdateXunleiReq>,
}

#[derive(Deserialize)]
pub(crate) struct TestDownloadersReq {
    pub qbittorrent: Option<UpdateQbReq>,
    pub aria2: Option<UpdateAria2Req>,
    pub transmission: Option<UpdateTransmissionReq>,
    pub xunlei: Option<UpdateXunleiReq>,
}

#[derive(Deserialize, Default)]
pub(crate) struct DownloaderStatusQuery {
    pub engine: Option<String>,
}

pub(crate) fn apply_downloader_req_fields(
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

pub(crate) async fn test_downloaders(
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

pub(crate) async fn get_downloaders_status(
    user: AuthUser,
    State(core): State<CoreState>,
    Query(q): Query<DownloaderStatusQuery>,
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
    if let Some(eng) = q.engine.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        let Some(status) =
            korafs_downloader::provision::inspect_single_status(eng, &cfg.downloaders, &root_dir)
                .await
        else {
            return Err(AppError::BadRequest(format!("不支持的下载器引擎: {eng}")));
        };
        return Ok(Json(serde_json::json!({
            "root_dir": root_dir,
            "status": status,
            "statuses": [status],
        })));
    }
    let statuses = korafs_downloader::provision::inspect_statuses(&cfg.downloaders, &root_dir).await;
    Ok(Json(serde_json::json!({
        "root_dir": root_dir,
        "statuses": statuses,
    })))
}

/// 独立串行化下载器启停/安装/更新/卸载操作，杜绝持 `live_config.write()` 跨长耗时网络下载导致全站 HTTP 阻塞
static DOWNLOADER_OP_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

pub(crate) async fn apply_downloaders_settings(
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

    let _op_guard = DOWNLOADER_OP_LOCK.lock().await;
    let mut dl_next = core.live_config.read().await.downloaders.clone();
    apply_downloader_req_fields(&mut dl_next, req);
    let provision = korafs_downloader::provision::apply_and_provision_enabled(
        &mut dl_next,
        &root_dir,
    )
    .await;
    {
        let mut cfg = core.live_config.write().await;
        cfg.downloaders = dl_next.clone();
        hub.reload(&cfg.downloaders);
        cfg.save(&core.config_path).map_err(AppError::Internal)?;
    }
    let dl_snapshot = dl_next;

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

pub(crate) async fn get_downloaders_versions(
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
    let versions =
        korafs_downloader::provision::fetch_latest_versions(&cfg.downloaders, &root_dir).await;
    Ok(Json(serde_json::json!({ "versions": versions })))
}

pub(crate) async fn install_single_downloader(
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

    let _op_guard = DOWNLOADER_OP_LOCK.lock().await;
    let mut dl_next = core.live_config.read().await.downloaders.clone();
    let res = korafs_downloader::provision::install_and_enable_engine(
        &mut dl_next,
        &root_dir,
        &engine,
    )
    .await;
    {
        let mut cfg = core.live_config.write().await;
        cfg.downloaders = dl_next.clone();
        hub.reload(&cfg.downloaders);
        cfg.save(&core.config_path).map_err(AppError::Internal)?;
    }
    let dl_snapshot = dl_next;

    tokio::time::sleep(std::time::Duration::from_millis(400)).await;
    let statuses = korafs_downloader::provision::inspect_statuses(&dl_snapshot, &root_dir).await;
    Ok(Json(serde_json::json!({
        "ok": res.ok || res.installed,
        "result": res,
        "statuses": statuses,
    })))
}

pub(crate) async fn update_single_downloader(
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

    let _op_guard = DOWNLOADER_OP_LOCK.lock().await;
    let mut dl_next = core.live_config.read().await.downloaders.clone();
    let res =
        korafs_downloader::provision::update_engine(&mut dl_next, &root_dir, &engine)
            .await;
    {
        let mut cfg = core.live_config.write().await;
        cfg.downloaders = dl_next.clone();
        hub.reload(&cfg.downloaders);
        let _ = cfg.save(&core.config_path);
    }
    let dl_snapshot = dl_next;

    let statuses = korafs_downloader::provision::inspect_statuses(&dl_snapshot, &root_dir).await;
    Ok(Json(serde_json::json!({
        "ok": res.ok,
        "result": res,
        "statuses": statuses,
    })))
}

pub(crate) async fn uninstall_single_downloader(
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

    let _op_guard = DOWNLOADER_OP_LOCK.lock().await;
    let mut dl_next = core.live_config.read().await.downloaders.clone();
    let res = korafs_downloader::provision::uninstall_engine(&mut dl_next, &engine).await;
    {
        let mut cfg = core.live_config.write().await;
        cfg.downloaders = dl_next.clone();
        hub.reload(&cfg.downloaders);
        let _ = cfg.save(&core.config_path);
    }
    let dl_snapshot = dl_next;

    let statuses = korafs_downloader::provision::inspect_statuses(&dl_snapshot, &root_dir).await;
    Ok(Json(serde_json::json!({
        "ok": res.ok,
        "result": res,
        "statuses": statuses,
    })))
}
