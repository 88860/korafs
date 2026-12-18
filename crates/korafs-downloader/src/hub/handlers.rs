use super::access::{
    is_user_meta_stage_path, path_accessible_for_user, resolve_user_save_path,
    sanitize_single_segment, strip_root_display, user_effective_root, verify_task_access,
};
use super::naming::{
    append_engine_suffix, append_engine_suffix_for_dir, append_engine_suffix_for_file,
    decode_percent, extract_candidate_name, extract_infohash, has_cross_engine_conflict,
    has_engine_suffix, is_public_probe_url, normalize_download_url, pick_best_engine_for_url,
    resolve_collision_rename, shared_probe_client, validate_download_url_for_user,
};
use super::DownloaderHub;
use crate::model::DownloadTask;
use axum::{
    extract::{Path, Query, State},
    Json,
};
use korafs_auth::jwt::AuthUser;
use korafs_core::context::CoreState;
use korafs_core::error::AppError;
use serde::Deserialize;
use std::sync::Arc;

pub async fn list_engines(user: AuthUser, State(hub): State<Arc<DownloaderHub>>) -> Result<Json<Vec<&'static str>>, AppError> {
    if user.readonly {
        return Err(AppError::Forbidden("只读账号无权访问离线下载".into()));
    }
    Ok(Json(hub.enabled_engines()))
}

pub async fn get_defaults(user: AuthUser, State(core): State<CoreState>, State(hub): State<Arc<DownloaderHub>>) -> Result<Json<serde_json::Value>, AppError> {
    if user.readonly {
        return Err(AppError::Forbidden("只读账号无权访问离线下载".into()));
    }
    if !user.is_admin() {
        return Ok(Json(serde_json::json!({
            "qb_save_path": "",
            "aria2_save_path": "",
            "transmission_save_path": "",
            "xunlei_save_path": "",
            "root_dir": "",
        })));
    }
    let (qb_dir, aria2_dir, tr_dir, xl_dir) = hub.save_defaults();
    let root_dir = core
        .mounts
        .list_mounts()
        .into_iter()
        .next()
        .map(|m| m.path.to_string_lossy().into_owned())
        .unwrap_or_default();
    Ok(Json(serde_json::json!({
        "qb_save_path": if qb_dir.is_empty() { &root_dir } else { &qb_dir },
        "aria2_save_path": if aria2_dir.is_empty() { &root_dir } else { &aria2_dir },
        "transmission_save_path": if tr_dir.is_empty() { &root_dir } else { &tr_dir },
        "xunlei_save_path": if xl_dir.is_empty() { &root_dir } else { &xl_dir },
        "root_dir": root_dir,
    })))
}

#[derive(Deserialize)]
pub struct ListDownloadsQuery { #[serde(default = "default_all")] pub engine: String }
fn default_all() -> String { "all".into() }

pub async fn list_tasks(
    user: AuthUser,
    State(core): State<CoreState>,
    State(hub): State<Arc<DownloaderHub>>,
    Query(q): Query<ListDownloadsQuery>,
) -> Result<Json<Vec<DownloadTask>>, AppError> {
    if user.readonly {
        return Err(AppError::Forbidden("只读账号无权使用离线下载".into()));
    }
    let want_qb = q.engine == "all" || q.engine == "qb";
    let want_a2 = q.engine == "all" || q.engine == "aria2";
    let want_tr = q.engine == "all" || q.engine == "transmission";
    let want_xl = q.engine == "all" || q.engine == "xunlei";
    let list_timeout = std::time::Duration::from_secs(4);
    let qb_fut = async {
        if want_qb { hub.list_engine_resilient("qb", list_timeout).await } else { Vec::new() }
    };
    let a2_fut = async {
        if want_a2 { hub.list_engine_resilient("aria2", list_timeout).await } else { Vec::new() }
    };
    let tr_fut = async {
        if want_tr { hub.list_engine_resilient("transmission", list_timeout).await } else { Vec::new() }
    };
    let xl_fut = async {
        if want_xl { hub.list_engine_resilient("xunlei", list_timeout).await } else { Vec::new() }
    };
    let (mut qb_list, mut a2_list, mut tr_list, mut xl_list) = tokio::join!(qb_fut, a2_fut, tr_fut, xl_fut);
    let mut out = Vec::with_capacity(qb_list.len() + a2_list.len() + tr_list.len() + xl_list.len());
    out.append(&mut qb_list);
    out.append(&mut a2_list);
    out.append(&mut tr_list);
    out.append(&mut xl_list);
    if let Some(root) = user_effective_root(&core, &user) {
        let allow_hidden = user.can_access_hidden();
        out.retain(|t| {
            !t.save_path.trim().is_empty()
                && super::access::path_accessible_for_user(std::path::Path::new(&t.save_path), &root, allow_hidden)
        });
        for t in &mut out {
            t.save_path = strip_root_display(std::path::Path::new(&t.save_path), &root);
        }
    }
    out.sort_by(|a, b| b.created_at.cmp(&a.created_at).then_with(|| a.id.cmp(&b.id)));
    Ok(Json(out))
}

#[derive(Deserialize)]
pub struct AddDownloadReq {
    pub engine: String,
    pub url: String,
    pub save_path: Option<String>,
    #[serde(default)]
    pub filename: Option<String>,
}



pub async fn add_task(
    user: AuthUser,
    State(core): State<CoreState>,
    State(hub): State<Arc<DownloaderHub>>,
    Json(req): Json<AddDownloadReq>,
) -> Result<Json<serde_json::Value>, AppError> {
    hub.notify_activity();
    if user.readonly {
        return Err(AppError::Forbidden("只读账号无权使用离线下载".into()));
    }
    let url = normalize_download_url(&req.url);
    validate_download_url_for_user(&url, user.is_admin()).await?;
    let mut save_path = resolve_user_save_path(&core, &user, req.save_path.as_deref())?;
    let root_fallback = core
        .mounts
        .list_mounts()
        .into_iter()
        .next()
        .map(|m| m.path.to_string_lossy().into_owned())
        .unwrap_or_default();
    if let Some(ref sp) = save_path {
        if !crate::provision::is_dir_writable(std::path::Path::new(sp)) {
            // 非管理员/隔离目录用户严禁静默回退到全局主目录，直接拒绝防止跨目录逃逸
            if user_effective_root(&core, &user).is_some() {
                return Err(AppError::Forbidden("当前账号授权的下载目录不可写，请联系管理员检查权限".into()));
            }
            save_path = Some(crate::provision::resolve_writable_save_path("", &root_fallback));
        }
    } else {
        let (qb_d, a2_d, tr_d, xl_d) = hub.save_defaults();
        let eng_def = match req.engine.as_str() {
            "qb" => qb_d,
            "aria2" => a2_d,
            "transmission" => tr_d,
            "xunlei" => xl_d,
            _ => root_fallback.clone(),
        };
        save_path = Some(crate::provision::resolve_writable_save_path(&eng_def, &root_fallback));
    }
    let clean_name = req.filename.as_deref().and_then(sanitize_single_segment);
    let enabled = hub.enabled_engines();
    if enabled.is_empty() {
        return Err(AppError::BadRequest("未安装或未启用下载器，请先前往设置配置下载器".into()));
    }
    let raw_trimmed = req.url.trim();
    let target_engine = if req.engine.trim().is_empty() || req.engine == "auto" {
        pick_best_engine_for_url(raw_trimmed, &enabled)
            .or_else(|_| pick_best_engine_for_url(&url, &enabled))?
    } else {
        match req.engine.as_str() {
            "qb" => "qb",
            "aria2" => "aria2",
            "transmission" => "transmission",
            "xunlei" => "xunlei",
            _ => return Err(AppError::BadRequest("不支持的下载引擎".into())),
        }
    };

    let (qb_def, a2_def, tr_def, xl_def) = hub.save_defaults();
    let effective_dir = save_path
        .as_deref()
        .filter(|s| !s.is_empty())
        .unwrap_or(match target_engine {
            "qb" => qb_def.as_str(),
            "aria2" => a2_def.as_str(),
            "transmission" => tr_def.as_str(),
            "xunlei" => xl_def.as_str(),
            _ => "",
        });

    let sub_hash = extract_infohash(&url);
    let sub_cand = extract_candidate_name(&url, clean_name.as_deref());
    let (final_name, auto_renamed) =
        resolve_collision_rename(&hub, target_engine, &url, effective_dir, clean_name).await;

    match target_engine {
        "qb" => hub.qb()?.add(&url, save_path.as_deref(), final_name.as_deref()).await?,
        "aria2" => hub.aria2()?.add(&url, save_path.as_deref(), final_name.as_deref()).await?,
        "transmission" => hub.transmission()?.add_with_name(&url, save_path.as_deref(), final_name.as_deref()).await?,
        "xunlei" => hub.xunlei()?.add_with_name(&url, save_path.as_deref(), final_name.as_deref()).await?,
        _ => return Err(AppError::BadRequest("不支持的下载引擎".into())),
    }
    hub.record_submission(target_engine, sub_hash.as_deref(), sub_cand.as_deref());
    Ok(Json(serde_json::json!({
        "ok": true,
        "engine": target_engine,
        "auto_renamed": auto_renamed,
    })))
}

#[derive(Deserialize)]
pub struct BatchAddDownloadReq {
    pub engine: String,
    pub urls: Vec<String>,
    pub save_path: Option<String>,
}

/// 批量高速添加数千条下载链接（qB 分块换行批量提交 / aria2 system.multicall）
pub async fn batch_add_tasks(
    user: AuthUser,
    State(core): State<CoreState>,
    State(hub): State<Arc<DownloaderHub>>,
    Json(req): Json<BatchAddDownloadReq>,
) -> Result<Json<serde_json::Value>, AppError> {
    if user.readonly {
        return Err(AppError::Forbidden("只读账号无权使用离线下载".into()));
    }
    let pairs: Vec<(String, String)> = req
        .urls
        .iter()
        .map(|u| (u.trim().to_string(), normalize_download_url(u)))
        .filter(|(_, norm)| !norm.is_empty())
        .collect();
    let normalized: Vec<String> = pairs.iter().map(|(_, n)| n.clone()).collect();
    if normalized.is_empty() {
        return Err(AppError::BadRequest("未检测到有效下载链接".into()));
    }
    for u in &normalized {
        validate_download_url_for_user(u, user.is_admin()).await?;
    }
    let save_path = resolve_user_save_path(&core, &user, req.save_path.as_deref())?;
    if hub.enabled_engines().is_empty() {
        return Err(AppError::BadRequest("未安装或未启用下载器，请先前往设置配置下载器".into()));
    }
    let (added, failed) = if req.engine.trim().is_empty() || req.engine == "auto" {
        let enabled = hub.enabled_engines();
        let mut by_eng: std::collections::HashMap<&'static str, Vec<String>> = std::collections::HashMap::new();
        let mut routed_fail = 0usize;
        for (raw, norm) in &pairs {
            match pick_best_engine_for_url(raw, &enabled).or_else(|_| pick_best_engine_for_url(norm, &enabled)) {
                Ok(eng) => by_eng.entry(eng).or_default().push(norm.clone()),
                Err(_) => routed_fail += 1,
            }
        }
        let mut tot_ok = 0usize;
        let mut tot_fail = routed_fail;
        for (eng, group) in by_eng {
            let res = match eng {
                "qb" => hub.qb()?.add_batch(&group, save_path.as_deref()).await,
                "aria2" => hub.aria2()?.add_batch(&group, save_path.as_deref()).await,
                "transmission" => hub.transmission()?.add_batch(&group, save_path.as_deref()).await,
                "xunlei" => hub.xunlei()?.add_batch(&group, save_path.as_deref()).await,
                _ => Ok((0, group.len())),
            };
            match res {
                Ok((a, f)) => {
                    for u in &group {
                        hub.record_submission(eng, extract_infohash(u).as_deref(), None);
                    }
                    tot_ok += a;
                    tot_fail += f;
                }
                Err(_) => tot_fail += group.len(),
            }
        }
        (tot_ok, tot_fail)
    } else {
        let eng = req.engine.as_str();
        let out = match eng {
            "qb" => hub.qb()?.add_batch(&normalized, save_path.as_deref()).await?,
            "aria2" => hub.aria2()?.add_batch(&normalized, save_path.as_deref()).await?,
            "transmission" => hub.transmission()?.add_batch(&normalized, save_path.as_deref()).await?,
            "xunlei" => hub.xunlei()?.add_batch(&normalized, save_path.as_deref()).await?,
            _ => return Err(AppError::BadRequest("不支持的下载引擎".into())),
        };
        for u in &normalized {
            hub.record_submission(eng, extract_infohash(u).as_deref(), None);
        }
        out
    };
    Ok(Json(serde_json::json!({ "ok": true, "added": added, "failed": failed })))
}

#[derive(Deserialize, Default)]
pub struct ControlQuery {
    #[serde(default)]
    pub delete_files: bool,
}

pub async fn control_task(
    user: AuthUser,
    State(core): State<CoreState>,
    State(hub): State<Arc<DownloaderHub>>,
    Path((engine, id, action)): Path<(String, String, String)>,
    Query(q): Query<ControlQuery>,
) -> Result<Json<serde_json::Value>, AppError> {
    if user.readonly {
        return Err(AppError::Forbidden("只读账号无权使用离线下载".into()));
    }
    verify_task_access(&core, &hub, &user, &engine, &id).await?;
    match engine.as_str() {
        "qb" => hub.qb()?.action_with_opts(&id, &action, q.delete_files).await?,
        "aria2" => hub.aria2()?.action_with_opts(&id, &action, q.delete_files).await?,
        "transmission" => hub.transmission()?.action_with_opts(&id, &action, q.delete_files).await?,
        "xunlei" => hub.xunlei()?.action_with_opts(&id, &action, q.delete_files).await?,
        _ => return Err(AppError::BadRequest("未知下载引擎".into())),
    }
    if action == "delete" {
        hub.evict_cached_tasks(&engine, &[id]);
    }
    Ok(Json(serde_json::json!({ "ok": true })))
}

#[derive(Deserialize)]
pub struct BatchTaskItem {
    pub engine: String,
    pub id: String,
}

#[derive(Deserialize)]
pub struct BatchControlReq {
    pub items: Vec<BatchTaskItem>,
    pub action: String,
    #[serde(default)]
    pub delete_files: bool,
}

/// 批量控制/删除任务（支持多选、全选与一键全部删除，异常状态任务亦可幂等清理）
pub async fn batch_control_tasks(
    user: AuthUser,
    State(core): State<CoreState>,
    State(hub): State<Arc<DownloaderHub>>,
    Json(req): Json<BatchControlReq>,
) -> Result<Json<serde_json::Value>, AppError> {
    if user.readonly {
        return Err(AppError::Forbidden("只读账号无权使用离线下载".into()));
    }
    let user_root = user_effective_root(&core, &user);
    let allow_hidden = user.can_access_hidden();
    let task_allowed = |save_path: &str, root: &std::path::Path| {
        let p = std::path::Path::new(save_path);
        path_accessible_for_user(p, root, allow_hidden) || is_user_meta_stage_path(p, root, allow_hidden)
    };
    let allowed_qb: Option<std::collections::HashSet<String>> = if let Some(ref root) = user_root {
        let list = if let Ok(qb) = hub.qb() { qb.list().await.unwrap_or_default() } else { Vec::new() };
        Some(list.into_iter().filter(|t| task_allowed(&t.save_path, root)).map(|t| t.id).collect())
    } else {
        None
    };
    let allowed_a2: Option<std::collections::HashSet<String>> = if let Some(ref root) = user_root {
        let list = if let Ok(a2) = hub.aria2() { a2.list().await.unwrap_or_default() } else { Vec::new() };
        Some(list.into_iter().filter(|t| task_allowed(&t.save_path, root)).map(|t| t.id).collect())
    } else {
        None
    };

    let allowed_tr: Option<std::collections::HashSet<String>> = if let Some(ref root) = user_root {
        let list = if let Ok(tr) = hub.transmission() { tr.list().await.unwrap_or_default() } else { Vec::new() };
        Some(list.into_iter().filter(|t| task_allowed(&t.save_path, root)).map(|t| t.id).collect())
    } else {
        None
    };
    let allowed_xl: Option<std::collections::HashSet<String>> = if let Some(ref root) = user_root {
        let list = if let Ok(xl) = hub.xunlei() { xl.list().await.unwrap_or_default() } else { Vec::new() };
        Some(list.into_iter().filter(|t| task_allowed(&t.save_path, root)).map(|t| t.id).collect())
    } else {
        None
    };

    let mut qb_ids = Vec::new();
    let mut aria2_ids = Vec::new();
    let mut tr_ids = Vec::new();
    let mut xl_ids = Vec::new();
    let mut succeeded = 0usize;
    let mut failed = 0usize;
    for item in req.items {
        if item.id.trim().is_empty() {
            continue;
        }
        match item.engine.as_str() {
            "qb" => {
                if allowed_qb.as_ref().is_none_or(|s| s.contains(&item.id)) {
                    qb_ids.push(item.id);
                } else {
                    failed += 1;
                }
            }
            "aria2" => {
                if allowed_a2.as_ref().is_none_or(|s| s.contains(&item.id)) {
                    aria2_ids.push(item.id);
                } else {
                    failed += 1;
                }
            }
            "transmission" => {
                if allowed_tr.as_ref().is_none_or(|s| s.contains(&item.id)) {
                    tr_ids.push(item.id);
                } else {
                    failed += 1;
                }
            }
            "xunlei" => {
                if allowed_xl.as_ref().is_none_or(|s| s.contains(&item.id)) {
                    xl_ids.push(item.id);
                } else {
                    failed += 1;
                }
            }
            _ => {}
        }
    }

    let act = req.action.as_str();
    let del_files = req.delete_files;
    let qb_fut = async {
        let mut ok_n = 0usize;
        let mut fail_n = 0usize;
        if !qb_ids.is_empty()
            && let Ok(qb) = hub.qb()
        {
            for chunk in qb_ids.chunks(100) {
                let joined = chunk.join("|");
                match qb.action_with_opts(&joined, act, del_files).await {
                    Ok(()) => ok_n += chunk.len(),
                    Err(_) => fail_n += chunk.len(),
                }
            }
        }
        (ok_n, fail_n)
    };
    let a2_fut = async {
        if !aria2_ids.is_empty()
            && let Ok(a2) = hub.aria2()
        {
            a2.batch_action(&aria2_ids, act, del_files).await
        } else {
            (0, 0)
        }
    };
    let tr_fut = async {
        if !tr_ids.is_empty()
            && let Ok(tr) = hub.transmission()
        {
            tr.batch_action(&tr_ids, act, del_files).await
        } else {
            (0, 0)
        }
    };
    let xl_fut = async {
        if !xl_ids.is_empty()
            && let Ok(xl) = hub.xunlei()
        {
            xl.batch_action(&xl_ids, act, del_files).await
        } else {
            (0, 0)
        }
    };
    let ((q_ok, q_f), (a_ok, a_f), (t_ok, t_f), (x_ok, x_f)) =
        tokio::join!(qb_fut, a2_fut, tr_fut, xl_fut);
    succeeded += q_ok + a_ok + t_ok + x_ok;
    failed += q_f + a_f + t_f + x_f;

    if req.action == "delete" {
        hub.evict_cached_tasks("qb", &qb_ids);
        hub.evict_cached_tasks("aria2", &aria2_ids);
        hub.evict_cached_tasks("transmission", &tr_ids);
        hub.evict_cached_tasks("xunlei", &xl_ids);
    }
    Ok(Json(serde_json::json!({
        "ok": true,
        "succeeded": succeeded,
        "failed": failed,
    })))
}

#[derive(Deserialize)]
pub struct InspectLinkReq {
    pub engine: String,
    pub url: String,
}

/// 迅雷同款第一步：粘贴磁力或直链后解析全部文件列表，自动识别视频与广告并保留所有资源
pub async fn inspect_link(
    user: AuthUser,
    State(core): State<CoreState>,
    State(hub): State<Arc<DownloaderHub>>,
    Json(req): Json<InspectLinkReq>,
) -> Result<Json<crate::model::InspectResult>, AppError> {
    if user.readonly {
        return Err(AppError::Forbidden("只读账号无权使用离线下载".into()));
    }
    let url = normalize_download_url(&req.url);
    validate_download_url_for_user(&url, user.is_admin()).await?;
    let is_magnet = url.len() >= 7 && url[..7].eq_ignore_ascii_case("magnet:");
    let save_dir_check = resolve_user_save_path(&core, &user, None)?.unwrap_or_default();
    let mag_hash = extract_infohash(&url);
    if req.engine == "xunlei" {
        let (task_id, mut title, raw_files) = hub.xunlei()?.inspect_url(&url).await?;
        if has_cross_engine_conflict(&hub, "xunlei", mag_hash.as_deref(), Some(&title), &save_dir_check).await {
            let is_single = raw_files.len() == 1 && !raw_files[0].name.contains('/');
            title = if is_single {
                append_engine_suffix_for_file(&title, "xunlei")
            } else {
                append_engine_suffix_for_dir(&title, "xunlei")
            };
        }
        let has_multi = is_magnet || raw_files.len() > 1;
        return Ok(Json(crate::model::InspectResult {
            engine: req.engine,
            task_id,
            title,
            is_magnet: has_multi,
            files: raw_files,
        }));
    }
    if !is_magnet {
        let raw_seg = url
            .split(['?', '#'])
            .next()
            .unwrap_or(&url)
            .rsplit('/')
            .next()
            .unwrap_or("download");
        let fname = {
            let dec = decode_percent(raw_seg);
            if dec.trim().is_empty() { "download".into() } else { dec }
        };
        let size = if is_public_probe_url(&url) {
            shared_probe_client()
                .head(&url)
                .send()
                .await
                .ok()
                .and_then(|r| {
                    r.headers()
                        .get(reqwest::header::CONTENT_LENGTH)
                        .and_then(|v| v.to_str().ok())
                        .and_then(|s| s.parse().ok())
                })
                .unwrap_or(0)
        } else {
            0
        };
        let files = crate::filter::classify_and_filter(vec![crate::model::InspectFile {
            index: 1, name: fname.clone(), size, category: "other".into(), is_ad: false, recommended: true,
        }]);
        return Ok(Json(crate::model::InspectResult {
            engine: req.engine, task_id: "direct".into(), title: fname, is_magnet: false, files,
        }));
    }

    let save_path = resolve_user_save_path(&core, &user, None)?;
    let (task_id, mut title, raw_files) = match req.engine.as_str() {
        "qb" => hub.qb()?.inspect_magnet(&url, save_path.as_deref()).await?,
        "aria2" => hub.aria2()?.inspect_magnet(&url, save_path.as_deref()).await?,
        "transmission" => hub.transmission()?.inspect_magnet(&url, save_path.as_deref()).await?,
        _ => return Err(AppError::BadRequest("不支持的下载引擎".into())),
    };
    let check_hash = mag_hash.as_deref().or(if task_id.len() >= 32 { Some(task_id.as_str()) } else { None });
    if has_cross_engine_conflict(&hub, &req.engine, check_hash, Some(&title), save_path.as_deref().unwrap_or(&save_dir_check)).await {
        let is_single = raw_files.len() == 1 && !raw_files[0].name.contains('/');
        title = if is_single {
            append_engine_suffix_for_file(&title, &req.engine)
        } else {
            append_engine_suffix_for_dir(&title, &req.engine)
        };
    }

    Ok(Json(crate::model::InspectResult {
        engine: req.engine,
        task_id,
        title,
        is_magnet: true,
        files: crate::filter::classify_and_filter(raw_files),
    }))
}

#[derive(Deserialize)]
pub struct TorrentDownloadReq {
    pub engine: String,
    pub torrent_base64: String,
    #[serde(default)]
    pub filename: Option<String>,
    pub save_path: Option<String>,
}

/// 上传 .torrent 种子文件直接开始下载
pub async fn add_torrent(
    user: AuthUser,
    State(core): State<CoreState>,
    State(hub): State<Arc<DownloaderHub>>,
    Json(req): Json<TorrentDownloadReq>,
) -> Result<Json<serde_json::Value>, AppError> {
    hub.notify_activity();
    if user.readonly {
        return Err(AppError::Forbidden("只读账号无权使用离线下载".into()));
    }
    let b64 = req.torrent_base64.trim();
    if b64.is_empty() {
        return Err(AppError::BadRequest("种子文件内容为空".into()));
    }
    use base64::Engine as _;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(b64)
        .map_err(|_| AppError::BadRequest("种子文件 Base64 编码无效".into()))?;
    let fname = req.filename.as_deref().unwrap_or("upload.torrent");
    let stem = fname.strip_suffix(".torrent").unwrap_or(fname);
    let parsed_info = crate::xunlei::extract_torrent_info(&bytes, fname);
    let torrent_hash = parsed_info.as_ref().map(|(h, _)| h.as_str());
    let torrent_title = parsed_info.as_ref().map(|(_, t)| t.as_str()).unwrap_or(stem);
    let save_path = resolve_user_save_path(&core, &user, req.save_path.as_deref())?;
    let eff_dir = save_path.as_deref().unwrap_or("");
    let conflict_renamed = if matches!(req.engine.as_str(), "qb" | "aria2" | "transmission" | "xunlei")
        && has_cross_engine_conflict(&hub, req.engine.as_str(), torrent_hash, Some(torrent_title), eff_dir).await
    {
        Some(append_engine_suffix(torrent_title, req.engine.as_str()))
    } else {
        None
    };
    match req.engine.as_str() {
        "qb" => hub.qb()?.add_torrent_bytes(&bytes, fname, save_path.as_deref(), conflict_renamed.as_deref()).await?,
        "aria2" => hub.aria2()?.add_torrent_base64(b64, save_path.as_deref(), conflict_renamed.as_deref()).await?,
        "transmission" => hub.transmission()?.add_torrent_bytes(&bytes, save_path.as_deref(), conflict_renamed.as_deref()).await?,
        "xunlei" => hub.xunlei()?.add_torrent_bytes(&bytes, fname, save_path.as_deref(), conflict_renamed.as_deref()).await?,
        _ => return Err(AppError::BadRequest("不支持的下载引擎".into())),
    }
    hub.record_submission(&req.engine, torrent_hash, Some(torrent_title));
    Ok(Json(serde_json::json!({ "ok": true, "auto_renamed": conflict_renamed })))
}

/// 上传 .torrent 种子文件并解析全部文件列表供选片改名
pub async fn inspect_torrent(
    user: AuthUser,
    State(core): State<CoreState>,
    State(hub): State<Arc<DownloaderHub>>,
    Json(req): Json<TorrentDownloadReq>,
) -> Result<Json<crate::model::InspectResult>, AppError> {
    if user.readonly {
        return Err(AppError::Forbidden("只读账号无权使用离线下载".into()));
    }
    let b64 = req.torrent_base64.trim();
    if b64.is_empty() {
        return Err(AppError::BadRequest("种子文件内容为空".into()));
    }
    use base64::Engine as _;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(b64)
        .map_err(|_| AppError::BadRequest("种子文件 Base64 编码无效".into()))?;
    let fname = req.filename.as_deref().unwrap_or("upload.torrent");
    let save_path = resolve_user_save_path(&core, &user, req.save_path.as_deref())?;
    let (task_id, mut title, raw_files) = match req.engine.as_str() {
        "qb" => hub.qb()?.inspect_torrent_bytes(&bytes, fname, save_path.as_deref()).await?,
        "aria2" => hub.aria2()?.inspect_torrent_base64(b64, fname, save_path.as_deref()).await?,
        "transmission" => hub.transmission()?.inspect_torrent_bytes(&bytes, save_path.as_deref()).await?,
        "xunlei" => hub.xunlei()?.inspect_torrent_bytes(&bytes, fname).await?,
        _ => return Err(AppError::BadRequest("不支持的下载引擎".into())),
    };
    let check_hash = if task_id.len() >= 32 { Some(task_id.as_str()) } else { None };
    if has_cross_engine_conflict(&hub, &req.engine, check_hash, Some(&title), save_path.as_deref().unwrap_or("")).await {
        let is_single = raw_files.len() == 1 && !raw_files[0].name.contains('/');
        title = if is_single {
            append_engine_suffix_for_file(&title, &req.engine)
        } else {
            append_engine_suffix_for_dir(&title, &req.engine)
        };
    }
    Ok(Json(crate::model::InspectResult {
        engine: req.engine,
        task_id,
        title,
        is_magnet: true,
        files: crate::filter::classify_and_filter(raw_files),
    }))
}

#[derive(Debug, Deserialize, Clone)]
pub struct FileRenameItem {
    pub index: usize,
    #[serde(default)]
    pub old_path: String,
    pub new_path: String,
}

#[derive(Deserialize)]
pub struct CommitDownloadReq {
    pub engine: String,
    pub task_id: String,
    pub url: Option<String>,
    pub save_path: Option<String>,
    pub selected_indices: Vec<usize>,
    #[serde(default)]
    pub all_indices: Vec<usize>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub renames: Vec<FileRenameItem>,
}

/// 迅雷同款第二步：按用户勾选与重命名的文件配置启动下载
pub async fn commit_download(
    user: AuthUser,
    State(core): State<CoreState>,
    State(hub): State<Arc<DownloaderHub>>,
    Json(req): Json<CommitDownloadReq>,
) -> Result<Json<serde_json::Value>, AppError> {
    if user.readonly {
        return Err(AppError::Forbidden("只读账号无权使用离线下载".into()));
    }
    let mut save_path = resolve_user_save_path(&core, &user, req.save_path.as_deref())?;
    let root_fallback = core
        .mounts
        .list_mounts()
        .into_iter()
        .next()
        .map(|m| m.path.to_string_lossy().into_owned())
        .unwrap_or_default();
    if let Some(ref sp) = save_path {
        if !crate::provision::is_dir_writable(std::path::Path::new(sp)) {
            if user_effective_root(&core, &user).is_some() {
                return Err(AppError::Forbidden("当前账号授权的下载目录不可写，请联系管理员检查权限".into()));
            }
            save_path = Some(crate::provision::resolve_writable_save_path("", &root_fallback));
        }
    } else {
        save_path = Some(crate::provision::resolve_writable_save_path("", &root_fallback));
    }
    let commit_hash = req
        .url
        .as_deref()
        .and_then(extract_infohash)
        .or_else(|| if req.task_id.len() >= 32 { Some(req.task_id.to_ascii_lowercase()) } else { None });
    let mut final_title = req.title.clone();
    let commit_conflict = has_cross_engine_conflict(
        &hub,
        &req.engine,
        commit_hash.as_deref(),
        final_title.as_deref(),
        save_path.as_deref().unwrap_or(""),
    )
    .await;
    let already_suffixed = final_title
        .as_deref()
        .is_some_and(|t| has_engine_suffix(t, &req.engine));
    let conflict_isolate = commit_conflict || already_suffixed;
    if commit_conflict
        && let Some(ref t) = final_title
        && !t.trim().is_empty()
    {
        final_title = Some(append_engine_suffix(t, &req.engine));
    }
    if req.task_id == "direct" {
        let u = req.url.ok_or_else(|| AppError::BadRequest("缺少直链地址".into()))?;
        let filename = req.renames.first()
            .and_then(|r| sanitize_single_segment(&r.new_path))
            .or_else(|| req.title.as_deref().and_then(sanitize_single_segment));
        return add_task(user, State(core), State(hub), Json(AddDownloadReq {
            engine: req.engine,
            url: u,
            save_path: save_path.clone(),
            filename,
        })).await;
    }
    if req.engine == "xunlei" && req.task_id.starts_with("xl_res_") {
        let custom_title = req.renames.first()
            .and_then(|r| sanitize_single_segment(&r.new_path))
            .or_else(|| final_title.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(String::from));
        hub.xunlei()?.commit_selected(
            &req.task_id,
            &req.selected_indices,
            save_path.as_deref(),
            custom_title.as_deref(),
        ).await?;
        hub.record_submission("xunlei", commit_hash.as_deref(), custom_title.as_deref().or(final_title.as_deref()));
        return Ok(Json(serde_json::json!({ "ok": true })));
    }
    verify_task_access(&core, &hub, &user, &req.engine, &req.task_id).await?;
    match req.engine.as_str() {
        "qb" => hub.qb()?.commit_selected(
            &req.task_id,
            &req.selected_indices,
            &req.all_indices,
            save_path.as_deref(),
            final_title.as_deref(),
            conflict_isolate,
            &req.renames,
        ).await?,
        "aria2" => hub.aria2()?.commit_selected(
            &req.task_id,
            &req.selected_indices,
            save_path.as_deref(),
            final_title.as_deref(),
            conflict_isolate,
            &req.renames,
        ).await?,
        "transmission" => hub.transmission()?.commit_selected(
            &req.task_id,
            &req.selected_indices,
            &req.all_indices,
            save_path.as_deref(),
            final_title.as_deref(),
            conflict_isolate,
            &req.renames,
        ).await?,
        _ => return Err(AppError::BadRequest("未知下载引擎".into())),
    }
    hub.record_submission(&req.engine, commit_hash.as_deref(), final_title.as_deref());
    Ok(Json(serde_json::json!({ "ok": true })))
}


pub async fn list_task_files(
    user: AuthUser,
    State(core): State<CoreState>,
    State(hub): State<Arc<DownloaderHub>>,
    Path((engine, id)): Path<(String, String)>,
) -> Result<Json<Vec<crate::model::TaskFileEntry>>, AppError> {
    if user.readonly {
        return Err(AppError::Forbidden("只读账号无权查看离线下载".into()));
    }
    verify_task_access(&core, &hub, &user, &engine, &id).await?;
    let mut files = match engine.as_str() {
        "qb" => hub.qb()?.list_files(&id).await?,
        "aria2" => hub.aria2()?.list_files(&id).await?,
        "transmission" => hub.transmission()?.list_files(&id).await?,
        "xunlei" => hub.xunlei()?.list_files(&id).await?,
        _ => return Err(AppError::BadRequest("未知下载引擎".into())),
    };

    let user_canon_root = user_effective_root(&core, &user);
    let mount_roots: Vec<(String, std::path::PathBuf)> = core
        .mounts
        .list_mounts()
        .into_iter()
        .filter_map(|m| m.path.canonicalize().ok().map(|p| (m.name, p)))
        .collect();

    for entry in &mut files {
        let Some(ref dp) = entry.disk_path else {
            continue;
        };
        let Ok(canon_file) = dp.canonicalize() else {
            continue;
        };
        if let Some(ref uroot) = user_canon_root {
            if let Ok(rel) = canon_file.strip_prefix(uroot) {
                entry.local_mount = Some("root".into());
                entry.local_path = Some(rel.to_string_lossy().replace('\\', "/"));
            }
        } else {
            for (m_name, m_root) in &mount_roots {
                if let Ok(rel) = canon_file.strip_prefix(m_root) {
                    entry.local_mount = Some(m_name.clone());
                    entry.local_path = Some(rel.to_string_lossy().replace('\\', "/"));
                    break;
                }
            }
        }
    }

    Ok(Json(files))
}

/// 获取迅雷登录状态（供设置页迅雷账号登录窗口轮询）
pub async fn xunlei_auth_status(
    user: AuthUser,
    State(hub): State<Arc<DownloaderHub>>,
) -> Result<Json<crate::xunlei::XunleiAuthStatus>, AppError> {
    if !user.is_admin() {
        return Err(AppError::Forbidden("仅管理员可查看迅雷登录状态".into()));
    }
    let xl = hub.xunlei()?;
    Ok(Json(xl.auth_status().await))
}

pub async fn xunlei_logout(
    user: AuthUser,
    State(hub): State<Arc<DownloaderHub>>,
) -> Result<Json<crate::xunlei::XunleiAuthStatus>, AppError> {
    if !user.is_admin() {
        return Err(AppError::Forbidden("仅管理员可注销迅雷账号".into()));
    }
    let xl = hub.xunlei()?;
    let st = xl.logout().await?;
    Ok(Json(st))
}

