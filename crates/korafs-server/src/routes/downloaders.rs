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
}

#[derive(Deserialize)]
pub(crate) struct UpdateDownloadersReq {
    pub qbittorrent: Option<UpdateQbReq>,
    pub aria2: Option<UpdateAria2Req>,
    pub transmission: Option<UpdateTransmissionReq>,
    pub xunlei: Option<UpdateXunleiReq>,
}

#[derive(Deserialize, Default)]
pub(crate) struct DownloaderStatusQuery {
    pub engine: Option<String>,
}

fn primary_root_str(core: &CoreState, fallback: &str) -> String {
    core.mounts
        .primary_root_path()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|| fallback.to_string())
}

async fn save_downloaders_config(
    core: &CoreState,
    hub: &DownloaderHub,
    dl_next: &korafs_core::config::DownloadersConfig,
) -> Result<(), AppError> {
    let _cfg_guard = super::config_write_lock().lock().await;
    let mut to_save = core.live_config.read().await.clone();
    to_save.downloaders = dl_next.clone();
    let cfg_path = core.config_path.clone();
    tokio::task::spawn_blocking(move || to_save.save(&cfg_path))
        .await
        .map_err(|e| AppError::Internal(format!("保存配置任务异常: {e}")))?
        .map_err(AppError::Internal)?;
    let mut cfg = core.live_config.write().await;
    cfg.downloaders = dl_next.clone();
    hub.reload(&cfg.downloaders);
    Ok(())
}

fn same_http_origin(a: &str, b: &str) -> bool {
    let parse_origin = |raw: &str| -> Option<(String, String, u16)> {
        let t = raw.trim();
        let (scheme, rest) = if let Some(r) = t.strip_prefix("https://") {
            ("https", r)
        } else {
            ("http", t.strip_prefix("http://")?)
        };
        let authority = rest.split(['/', '?', '#']).next()?;
        if authority.is_empty() || authority.contains('@') {
            return None;
        }
        let default_port = if scheme == "https" { 443 } else { 80 };
        let (host, port) = if let Some(inner) = authority.strip_prefix('[') {
            let (h, after) = inner.split_once(']')?;
            let p = if let Some(ps) = after.strip_prefix(':') {
                ps.parse::<u16>().ok()?
            } else if after.is_empty() {
                default_port
            } else {
                return None;
            };
            (h.to_ascii_lowercase(), p)
        } else if let Some((h, ps)) = authority.rsplit_once(':') {
            (h.to_ascii_lowercase(), ps.parse::<u16>().ok()?)
        } else {
            (authority.to_ascii_lowercase(), default_port)
        };
        Some((scheme.to_string(), host, port))
    };
    matches!((parse_origin(a), parse_origin(b)), (Some(x), Some(y)) if x == y)
}

fn is_valid_engine_http_url(raw: &str) -> bool {
    let t = raw.trim();
    if t.is_empty() {
        return true;
    }
    let Some(rest) = t.strip_prefix("http://").or_else(|| t.strip_prefix("https://")) else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    !authority.is_empty() && !authority.contains('@') && !t.chars().any(|c| c.is_control() || c.is_whitespace())
}

pub(crate) fn apply_downloader_req_fields(
    target: &mut korafs_core::config::DownloadersConfig,
    dl: UpdateDownloadersReq,
) -> Result<(), AppError> {
    if let Some(qb) = dl.qbittorrent {
        let url = qb.url.trim().trim_end_matches('/').to_string();
        if !is_valid_engine_http_url(&url) {
            return Err(AppError::BadRequest("qBittorrent URL 格式无效".into()));
        }
        target.qbittorrent.enabled = qb.enabled;
        target.qbittorrent.url = url;
        target.qbittorrent.username = qb.username.trim().to_string();
        if let Some(pw) = qb.password.as_deref().filter(|s| !s.is_empty()) {
            target.qbittorrent.password = pw.to_string();
        }
        if let Some(sp) = qb.save_path {
            target.qbittorrent.save_path = sp.trim().to_string();
        }
        if let Some(at) = qb.auto_trackers {
            target.qbittorrent.auto_trackers = at;
        }
    }
    if let Some(a2) = dl.aria2 {
        let url = a2.rpc_url.trim().to_string();
        if !is_valid_engine_http_url(&url) {
            return Err(AppError::BadRequest("aria2 RPC URL 格式无效".into()));
        }
        target.aria2.enabled = a2.enabled;
        target.aria2.rpc_url = url;
        if let Some(sec) = a2.secret.as_deref().filter(|s| !s.is_empty()) {
            target.aria2.secret = sec.to_string();
        }
        if let Some(sp) = a2.save_path {
            target.aria2.save_path = sp.trim().to_string();
        }
        if let Some(at) = a2.auto_trackers {
            target.aria2.auto_trackers = at;
        }
    }
    if let Some(tr) = dl.transmission {
        let url = tr.rpc_url.trim().to_string();
        if !is_valid_engine_http_url(&url) {
            return Err(AppError::BadRequest("Transmission RPC URL 格式无效".into()));
        }
        target.transmission.enabled = tr.enabled;
        target.transmission.rpc_url = url;
        target.transmission.username = tr.username.trim().to_string();
        if let Some(pw) = tr.password.as_deref().filter(|s| !s.is_empty()) {
            target.transmission.password = pw.to_string();
        }
        if let Some(sp) = tr.save_path {
            target.transmission.save_path = sp.trim().to_string();
        }
        if let Some(at) = tr.auto_trackers {
            target.transmission.auto_trackers = at;
        }
    }
    if let Some(xl) = dl.xunlei {
        let url = xl.url.trim().trim_end_matches('/').to_string();
        if !url.is_empty() && !korafs_core::net::is_loopback_http_url(&url) {
            return Err(AppError::Forbidden("迅雷地址仅允许本机回环地址".into()));
        }
        target.xunlei.enabled = xl.enabled;
        target.xunlei.url = url;
        target.xunlei.username = xl.username.trim().to_string();
        if let Some(pw) = xl.password.as_deref().filter(|s| !s.is_empty()) {
            target.xunlei.password = pw.to_string();
        }
        if let Some(sp) = xl.save_path {
            target.xunlei.save_path = sp.trim().to_string();
        }
    }
    Ok(())
}

pub(crate) async fn test_downloaders(
    user: AuthUser,
    State(core): State<CoreState>,
    Json(req): Json<UpdateDownloadersReq>,
) -> Result<Json<serde_json::Value>, AppError> {
    if !user.is_admin() {
        return Err(AppError::Forbidden("需要管理员权限".into()));
    }
    let saved = core.live_config.read().await.downloaders.clone();

    let qb_fut = async {
        if let Some(q) = req.qbittorrent {
            let mut qb_cfg = saved.qbittorrent.clone();
            let next_url = q.url.trim().trim_end_matches('/').to_string();
            if !is_valid_engine_http_url(&next_url) {
                return serde_json::json!({ "ok": false, "message": "URL 格式无效" });
            }
            if !same_http_origin(&next_url, &saved.qbittorrent.url) {
                qb_cfg.password.clear();
            }
            qb_cfg.url = next_url;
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
        }
    };

    let a2_fut = async {
        if let Some(a) = req.aria2 {
            let mut a2_cfg = saved.aria2.clone();
            let next_url = a.rpc_url.trim().to_string();
            if !is_valid_engine_http_url(&next_url) {
                return serde_json::json!({ "ok": false, "message": "RPC URL 格式无效" });
            }
            if !same_http_origin(&next_url, &saved.aria2.rpc_url) {
                a2_cfg.secret.clear();
            }
            a2_cfg.rpc_url = next_url;
            if let Some(sec) = a.secret.as_deref().filter(|s| !s.is_empty()) {
                a2_cfg.secret = sec.to_string();
            }
            match Aria2Engine::new(a2_cfg).test_connection().await {
                Ok(msg) => serde_json::json!({ "ok": true, "message": msg }),
                Err(e) => serde_json::json!({ "ok": false, "message": e }),
            }
        } else {
            serde_json::json!(null)
        }
    };

    let tr_fut = async {
        if let Some(tr) = req.transmission {
            let mut tr_cfg = saved.transmission.clone();
            if !tr.rpc_url.trim().is_empty() {
                let next_url = tr.rpc_url.trim().to_string();
                if !is_valid_engine_http_url(&next_url) {
                    return serde_json::json!({ "ok": false, "message": "RPC URL 格式无效" });
                }
                if !same_http_origin(&next_url, &saved.transmission.rpc_url) {
                    tr_cfg.password.clear();
                }
                tr_cfg.rpc_url = next_url;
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
        }
    };

    let xl_fut = async {
        if let Some(xl) = req.xunlei {
            let mut xl_cfg = saved.xunlei.clone();
            if !xl.url.trim().is_empty() {
                let next_url = xl.url.trim().trim_end_matches('/').to_string();
                if !korafs_core::net::is_loopback_http_url(&next_url) {
                    return serde_json::json!({ "ok": false, "message": "迅雷测试仅允许连接本机回环地址" });
                }
                if !same_http_origin(&next_url, &saved.xunlei.url) {
                    xl_cfg.password.clear();
                }
                xl_cfg.url = next_url;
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
        }
    };

    let (qb_res, a2_res, tr_res, xl_res) = tokio::join!(qb_fut, a2_fut, tr_fut, xl_fut);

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
    let dl = core.live_config.read().await.downloaders.clone();
    let root_dir = primary_root_str(&core, "");
    if let Some(eng) = q.engine.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        let Some(status) =
            korafs_downloader::provision::inspect_single_status(eng, &dl, &root_dir)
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
    let statuses = korafs_downloader::provision::inspect_statuses(&dl, &root_dir).await;
    Ok(Json(serde_json::json!({
        "root_dir": root_dir,
        "statuses": statuses,
    })))
}

/// 独立串行化下载器启停/安装/更新/卸载操作，杜绝持 `live_config.write()` 跨长耗时网络下载导致全站 HTTP 阻塞
static DOWNLOADER_OP_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

pub(crate) fn downloader_op_lock() -> &'static tokio::sync::Mutex<()> {
    &DOWNLOADER_OP_LOCK
}

pub(crate) async fn apply_downloaders_settings(
    user: AuthUser,
    State(core): State<CoreState>,
    State(hub): State<Arc<DownloaderHub>>,
    Json(req): Json<UpdateDownloadersReq>,
) -> Result<Json<serde_json::Value>, AppError> {
    if !user.is_admin() {
        return Err(AppError::Forbidden("需要管理员权限".into()));
    }
    let root_dir = primary_root_str(&core, "./data/files");

    let _op_guard = DOWNLOADER_OP_LOCK.lock().await;
    let mut dl_next = core.live_config.read().await.downloaders.clone();
    apply_downloader_req_fields(&mut dl_next, req)?;
    let provision = korafs_downloader::provision::apply_and_provision_enabled(
        &mut dl_next,
        &root_dir,
    )
    .await;
    save_downloaders_config(&core, &hub, &dl_next).await?;

    // 稍作等待让刚拉起的本机守护进程完成端口监听
    tokio::time::sleep(std::time::Duration::from_millis(450)).await;
    let statuses = korafs_downloader::provision::inspect_statuses(&dl_next, &root_dir).await;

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
    let dl = core.live_config.read().await.downloaders.clone();
    let root_dir = primary_root_str(&core, "");
    let versions =
        korafs_downloader::provision::fetch_latest_versions(&dl, &root_dir).await;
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
    let root_dir = primary_root_str(&core, "./data/files");

    let _op_guard = DOWNLOADER_OP_LOCK.lock().await;
    let mut dl_next = core.live_config.read().await.downloaders.clone();
    let res = korafs_downloader::provision::install_and_enable_engine(
        &mut dl_next,
        &root_dir,
        &engine,
    )
    .await;
    save_downloaders_config(&core, &hub, &dl_next).await?;

    tokio::time::sleep(std::time::Duration::from_millis(400)).await;
    let statuses = korafs_downloader::provision::inspect_statuses(&dl_next, &root_dir).await;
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
    let root_dir = primary_root_str(&core, "./data/files");

    let _op_guard = DOWNLOADER_OP_LOCK.lock().await;
    let mut dl_next = core.live_config.read().await.downloaders.clone();
    let res =
        korafs_downloader::provision::update_engine(&mut dl_next, &root_dir, &engine)
            .await;
    save_downloaders_config(&core, &hub, &dl_next).await?;

    let statuses = korafs_downloader::provision::inspect_statuses(&dl_next, &root_dir).await;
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
    let root_dir = primary_root_str(&core, "./data/files");

    let _op_guard = DOWNLOADER_OP_LOCK.lock().await;
    let mut dl_next = core.live_config.read().await.downloaders.clone();
    let res = korafs_downloader::provision::uninstall_engine(&mut dl_next, &engine).await;
    save_downloaders_config(&core, &hub, &dl_next).await?;

    let statuses = korafs_downloader::provision::inspect_statuses(&dl_next, &root_dir).await;
    Ok(Json(serde_json::json!({
        "ok": res.ok,
        "result": res,
        "statuses": statuses,
    })))
}
