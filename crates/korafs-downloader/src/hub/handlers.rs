use super::access::{
    check_not_readonly_mount, is_user_meta_stage_path, path_accessible_for_user,
    resolve_user_save_path, sanitize_single_segment, strip_root_display, user_scope,
    verify_task_access, UserScope,
};
use super::naming::{
    append_engine_suffix_for_dir, append_engine_suffix_for_file, extract_candidate_name,
    extract_infohash, has_cross_engine_conflict, has_engine_suffix, is_public_probe_url,
    normalize_download_url, normalize_infohash, percent_decode_utf8, pick_best_engine_for_url,
    resolve_collision_rename, resolve_collision_rename_with_snapshot, shared_probe_client,
    snapshot_other_engine_tasks, validate_download_url_for_user, validate_torrent_urls_for_user,
    xunlei_conflict_save_dir,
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

fn ensure_dl_writable(core: &CoreState, user: &AuthUser) -> Result<(), AppError> {
    if user.readonly
        || (!user.is_admin()
            && core.mounts.effective_readonly_for_user(&user.root_dir, user.readonly))
    {
        return Err(AppError::Forbidden("只读账号无权访问离线下载".into()));
    }
    Ok(())
}

pub async fn list_engines(
    user: AuthUser,
    State(core): State<CoreState>,
    State(hub): State<Arc<DownloaderHub>>,
) -> Result<Json<Vec<&'static str>>, AppError> {
    ensure_dl_writable(&core, &user)?;
    Ok(Json(hub.enabled_engines()))
}

pub async fn get_defaults(user: AuthUser, State(core): State<CoreState>, State(hub): State<Arc<DownloaderHub>>) -> Result<Json<serde_json::Value>, AppError> {
    ensure_dl_writable(&core, &user)?;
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
    ensure_dl_writable(&core, &user)?;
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
    if let UserScope::Scoped(root) = user_scope(&core, &user)? {
        let allow_hidden = user.can_access_hidden();
        out = tokio::task::spawn_blocking(move || {
            let mut dir_cache: std::collections::HashMap<String, Option<String>> =
                std::collections::HashMap::new();
            let mut filtered = Vec::with_capacity(out.len());
            for mut t in out {
                let sp = t.save_path.trim().to_string();
                if sp.is_empty() {
                    continue;
                }
                let display = dir_cache
                    .entry(sp.clone())
                    .or_insert_with(|| {
                        let p = std::path::Path::new(&sp);
                        if path_accessible_for_user(p, &root, allow_hidden) {
                            Some(strip_root_display(p, &root))
                        } else if is_user_meta_stage_path(p, &root, allow_hidden) {
                            p.parent()
                                .and_then(|meta| meta.parent())
                                .map(|base| strip_root_display(base, &root))
                        } else {
                            None
                        }
                    })
                    .clone();
                if let Some(rel) = display {
                    t.save_path = rel;
                    filtered.push(t);
                }
            }
            filtered
        })
        .await
        .unwrap_or_default();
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

async fn resolve_effective_save_path(
    core: &CoreState,
    hub: &DownloaderHub,
    user: &AuthUser,
    target_engine: &str,
    req_save_path: Option<&str>,
    verify_writable: bool,
) -> Result<String, AppError> {
    let core_c = core.clone();
    let user_c = user.clone();
    let req_sp = req_save_path.map(String::from);
    let (qb_d, a2_d, tr_d, xl_d) = hub.save_defaults();
    let target_owned = target_engine.to_string();
    tokio::task::spawn_blocking(move || -> Result<String, AppError> {
        let scope = user_scope(&core_c, &user_c)?;
        let resolved = resolve_user_save_path(&core_c, &user_c, req_sp.as_deref())?;
        let root_fallback = core_c
            .mounts
            .list_mounts()
            .into_iter()
            .next()
            .map(|m| m.path.to_string_lossy().into_owned())
            .unwrap_or_default();
        let eng_def = match target_owned.as_str() {
            "qb" => qb_d,
            "aria2" => a2_d,
            "transmission" => tr_d,
            "xunlei" => xl_d,
            _ => root_fallback.clone(),
        };
        let final_path = if let Some(sp) = resolved {
            if !verify_writable || crate::provision::is_dir_writable(std::path::Path::new(&sp)) {
                sp
            } else if matches!(scope, UserScope::Scoped(_)) {
                return Err(AppError::Forbidden("当前账号授权的下载目录不可写，请联系管理员检查权限".into()));
            } else {
                crate::provision::resolve_writable_save_path(&eng_def, &root_fallback)
            }
        } else if verify_writable {
            crate::provision::resolve_writable_save_path(&eng_def, &root_fallback)
        } else {
            let trimmed = eng_def.trim();
            if trimmed.is_empty() { root_fallback } else { trimmed.to_string() }
        };
        check_not_readonly_mount(&core_c, std::path::Path::new(&final_path))?;
        Ok(final_path)
    })
    .await
    .map_err(|e| AppError::Internal(e.to_string()))?
}

pub async fn add_task(
    user: AuthUser,
    State(core): State<CoreState>,
    State(hub): State<Arc<DownloaderHub>>,
    Json(req): Json<AddDownloadReq>,
) -> Result<Json<serde_json::Value>, AppError> {
    hub.notify_activity();
    ensure_dl_writable(&core, &user)?;
    let url = normalize_download_url(&req.url);
    validate_download_url_for_user(&url, user.is_admin()).await?;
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

    let effective_dir = resolve_effective_save_path(&core, &hub, &user, target_engine, req.save_path.as_deref(), true).await?;
    let save_path = Some(effective_dir.clone());

    let sub_hash = extract_infohash(&url);
    let sub_cand = extract_candidate_name(&url, clean_name.as_deref());
    let (final_name, auto_renamed) =
        resolve_collision_rename(&hub, target_engine, &url, &effective_dir, clean_name).await;
    let is_magnet = url.len() >= 7 && url[..7].eq_ignore_ascii_case("magnet:");
    let xl_save_override = if target_engine == "xunlei" && is_magnet {
        auto_renamed
            .as_deref()
            .map(|r| xunlei_conflict_save_dir(&effective_dir, r))
    } else {
        None
    };
    let effective_xl_save = xl_save_override.as_deref().or(save_path.as_deref());

    match target_engine {
        "qb" => {
            hub.qb()?.add(&url, save_path.as_deref(), final_name.as_deref()).await?;
            hub.record_submission(target_engine, sub_hash.as_deref(), sub_cand.as_deref());
        }
        "aria2" => {
            hub.aria2()?.add(&url, save_path.as_deref(), final_name.as_deref()).await?;
            hub.record_submission(target_engine, sub_hash.as_deref(), sub_cand.as_deref());
        }
        "transmission" => {
            hub.transmission()?.add_with_name(&url, save_path.as_deref(), final_name.as_deref()).await?;
            hub.record_submission(target_engine, sub_hash.as_deref(), sub_cand.as_deref());
        }
        "xunlei" => {
            let (xl_hash, xl_name) =
                hub.xunlei()?.add_with_name(&url, effective_xl_save, final_name.as_deref()).await?;
            hub.record_submission(
                target_engine,
                xl_hash.as_deref().or(sub_hash.as_deref()),
                Some(xl_name.as_str()).filter(|s| !s.is_empty()).or(sub_cand.as_deref()),
            );
        }
        _ => return Err(AppError::BadRequest("不支持的下载引擎".into())),
    }
    hub.invalidate_engine_cache(target_engine);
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
    ensure_dl_writable(&core, &user)?;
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
    if hub.enabled_engines().is_empty() {
        return Err(AppError::BadRequest("未安装或未启用下载器，请先前往设置配置下载器".into()));
    }
    let add_group = |eng: &'static str, group: Vec<String>| {
        let core = core.clone();
        let hub = hub.clone();
        let user = user.clone();
        let req_sp = req.save_path.clone();
        async move {
            let eff_dir = resolve_effective_save_path(&core, &hub, &user, eng, req_sp.as_deref(), true).await?;
            let mut ok = 0usize;
            let mut fail = 0usize;
            let mut non_conflict = Vec::new();
            if group.len() <= 20 {
                // 批量添加仅拉取一次其他引擎任务快照，避免 N×3 次重复 RPC
                let other_tasks = snapshot_other_engine_tasks(&hub, eng).await;
                for u in group {
                    let h = extract_infohash(&u);
                    let cand = extract_candidate_name(&u, None);
                    let (final_name, renamed) = resolve_collision_rename_with_snapshot(&hub, eng, &u, &eff_dir, None, &other_tasks).await;
                    if let Some(ref renamed_name) = renamed {
                        let is_mag = u.len() >= 7 && u[..7].eq_ignore_ascii_case("magnet:");
                        let xl_dir = if eng == "xunlei" && is_mag {
                            xunlei_conflict_save_dir(&eff_dir, renamed_name)
                        } else {
                            eff_dir.clone()
                        };
                        let single_res = match eng {
                            "qb" => hub.qb()?.add(&u, Some(&eff_dir), final_name.as_deref()).await.map(|_| (h.clone(), cand.clone())),
                            "aria2" => hub.aria2()?.add(&u, Some(&eff_dir), final_name.as_deref()).await.map(|_| (h.clone(), cand.clone())),
                            "transmission" => hub.transmission()?.add_with_name(&u, Some(&eff_dir), final_name.as_deref()).await.map(|_| (h.clone(), cand.clone())),
                            "xunlei" => hub.xunlei()?.add_with_name(&u, Some(&xl_dir), final_name.as_deref()).await.map(|(xh, xn)| (xh.or(h.clone()), Some(xn).filter(|s| !s.is_empty()).or(cand.clone()))),
                            _ => Err(AppError::BadRequest("不支持的下载引擎".into())),
                        };
                        match single_res {
                            Ok((rh, rn)) => {
                                hub.record_submission(eng, rh.as_deref(), rn.as_deref());
                                ok += 1;
                            }
                            Err(_) => fail += 1,
                        }
                    } else {
                        non_conflict.push(u);
                    }
                }
            } else {
                non_conflict = group;
            }
            if !non_conflict.is_empty() {
                let (a, f) = match eng {
                    "qb" => hub.qb()?.add_batch(&non_conflict, Some(&eff_dir)).await?,
                    "aria2" => hub.aria2()?.add_batch(&non_conflict, Some(&eff_dir)).await?,
                    "transmission" => hub.transmission()?.add_batch(&non_conflict, Some(&eff_dir)).await?,
                    "xunlei" => hub.xunlei()?.add_batch(&non_conflict, Some(&eff_dir)).await?,
                    _ => (0, non_conflict.len()),
                };
                if a > 0 {
                    for u in &non_conflict {
                        hub.record_submission(eng, extract_infohash(u).as_deref(), extract_candidate_name(u, None).as_deref());
                    }
                }
                ok += a;
                fail += f;
            }
            hub.invalidate_engine_cache(eng);
            Ok::<(usize, usize), AppError>((ok, fail))
        }
    };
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
            let group_len = group.len();
            match add_group(eng, group).await {
                Ok((a, f)) => {
                    tot_ok += a;
                    tot_fail += f;
                }
                Err(_) => tot_fail += group_len,
            }
        }
        (tot_ok, tot_fail)
    } else {
        let eng = match req.engine.as_str() {
            "qb" => "qb",
            "aria2" => "aria2",
            "transmission" => "transmission",
            "xunlei" => "xunlei",
            _ => return Err(AppError::BadRequest("不支持的下载引擎".into())),
        };
        add_group(eng, normalized).await?
    };
    if added > 0 {
        hub.notify_activity();
    }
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
    ensure_dl_writable(&core, &user)?;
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
    } else {
        hub.invalidate_engine_cache(&engine);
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
    ensure_dl_writable(&core, &user)?;
    let user_root = match user_scope(&core, &user)? {
        UserScope::Admin => None,
        UserScope::Scoped(p) => Some(p),
    };
    let allow_hidden = user.can_access_hidden();
    let timeout = std::time::Duration::from_secs(5);
    let allowed_for = |engine: &'static str| {
        let user_root_c = user_root.clone();
        let hub_c = hub.clone();
        async move {
            let root = user_root_c?;
            let list = hub_c.list_engine_resilient(engine, timeout).await;
            Some(
                tokio::task::spawn_blocking(move || {
                    list.into_iter()
                        .filter(|t| {
                            let p = std::path::Path::new(&t.save_path);
                            path_accessible_for_user(p, &root, allow_hidden)
                                || is_user_meta_stage_path(p, &root, allow_hidden)
                        })
                        .map(|t| t.id)
                        .collect::<std::collections::HashSet<String>>()
                })
                .await
                .unwrap_or_default(),
            )
        }
    };
    let (allowed_qb, allowed_a2, allowed_tr, allowed_xl) = tokio::join!(
        allowed_for("qb"),
        allowed_for("aria2"),
        allowed_for("transmission"),
        allowed_for("xunlei"),
    );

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
            "xunlei"
                if allowed_xl.as_ref().is_none_or(|s| s.contains(&item.id)) =>
            {
                xl_ids.push(item.id);
            }
            _ => {
                failed += 1;
            }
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
        if q_f == 0 { hub.evict_cached_tasks("qb", &qb_ids); } else { hub.invalidate_engine_cache("qb"); }
        if a_f == 0 { hub.evict_cached_tasks("aria2", &aria2_ids); } else { hub.invalidate_engine_cache("aria2"); }
        if t_f == 0 { hub.evict_cached_tasks("transmission", &tr_ids); } else { hub.invalidate_engine_cache("transmission"); }
        if x_f == 0 { hub.evict_cached_tasks("xunlei", &xl_ids); } else { hub.invalidate_engine_cache("xunlei"); }
    } else {
        if !qb_ids.is_empty() { hub.invalidate_engine_cache("qb"); }
        if !aria2_ids.is_empty() { hub.invalidate_engine_cache("aria2"); }
        if !tr_ids.is_empty() { hub.invalidate_engine_cache("transmission"); }
        if !xl_ids.is_empty() { hub.invalidate_engine_cache("xunlei"); }
    }
    Ok(Json(serde_json::json!({
        "ok": true,
        "succeeded": succeeded,
        "failed": failed,
    })))
}

fn resolve_conflict_title(title: &str, engine: &str, is_single: bool) -> String {
    if is_single {
        append_engine_suffix_for_file(title, engine)
    } else {
        append_engine_suffix_for_dir(title, engine)
    }
}

fn decode_torrent_b64(raw: &str) -> Result<(&str, Vec<u8>), AppError> {
    use base64::Engine as _;
    let b64 = raw.trim();
    if b64.is_empty() {
        return Err(AppError::BadRequest("种子文件内容为空".into()));
    }
    const MAX_TORRENT_BYTES: usize = 12 * 1024 * 1024;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(b64)
        .map_err(|_| AppError::BadRequest("种子文件 Base64 编码无效".into()))?;
    if bytes.len() > MAX_TORRENT_BYTES {
        return Err(AppError::BadRequest("种子文件体积超过 12MB 上限".into()));
    }
    Ok((b64, bytes))
}

#[derive(Deserialize)]
pub struct InspectLinkReq {
    pub engine: String,
    pub url: String,
    #[serde(default)]
    pub save_path: Option<String>,
}

/// 迅雷同款第一步：粘贴磁力或直链后解析全部文件列表，自动识别视频与广告并保留所有资源
pub async fn inspect_link(
    user: AuthUser,
    State(core): State<CoreState>,
    State(hub): State<Arc<DownloaderHub>>,
    Json(req): Json<InspectLinkReq>,
) -> Result<Json<crate::model::InspectResult>, AppError> {
    ensure_dl_writable(&core, &user)?;
    let url = normalize_download_url(&req.url);
    validate_download_url_for_user(&url, user.is_admin()).await?;
    let is_magnet = url.len() >= 7 && url[..7].eq_ignore_ascii_case("magnet:");
    let save_dir_check = resolve_effective_save_path(&core, &hub, &user, &req.engine, req.save_path.as_deref(), is_magnet).await?;
    let mag_hash = extract_infohash(&url);
    if req.engine == "xunlei" {
        let (task_id, mut title, raw_files) = hub.xunlei()?.inspect_url(&url, user.user_id).await?;
        if has_cross_engine_conflict(&hub, "xunlei", mag_hash.as_deref(), Some(&title), &save_dir_check).await {
            let is_single = raw_files.len() == 1 && !raw_files[0].name.contains('/');
            title = resolve_conflict_title(&title, "xunlei", is_single);
        }
        let has_multi = is_magnet || raw_files.len() > 1;
        return Ok(Json(crate::model::InspectResult {
            engine: req.engine,
            task_id,
            title,
            is_magnet: has_multi,
            files: crate::filter::classify_and_filter(raw_files),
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
            let dec = percent_decode_utf8(raw_seg);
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
        let files = crate::filter::classify_and_filter(vec![crate::model::InspectFile::new(1, fname.clone(), size)]);
        let title = if has_cross_engine_conflict(&hub, &req.engine, None, Some(&fname), &save_dir_check).await {
            append_engine_suffix_for_file(&fname, &req.engine)
        } else {
            fname
        };
        return Ok(Json(crate::model::InspectResult {
            engine: req.engine, task_id: "direct".into(), title, is_magnet: false, files,
        }));
    }

    let save_path = Some(save_dir_check.clone());
    let (task_id, mut title, raw_files) = match req.engine.as_str() {
        "qb" => hub.qb()?.inspect_magnet(&url, save_path.as_deref()).await?,
        "aria2" => hub.aria2()?.inspect_magnet(&url, save_path.as_deref()).await?,
        "transmission" => hub.transmission()?.inspect_magnet(&url, save_path.as_deref()).await?,
        _ => return Err(AppError::BadRequest("不支持的下载引擎".into())),
    };
    hub.invalidate_engine_cache(&req.engine);
    let check_hash = mag_hash.or_else(|| normalize_infohash(&task_id));
    if has_cross_engine_conflict(&hub, &req.engine, check_hash.as_deref(), Some(&title), &save_dir_check).await {
        let is_single = raw_files.len() == 1 && !raw_files[0].name.contains('/');
        title = resolve_conflict_title(&title, &req.engine, is_single);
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
    ensure_dl_writable(&core, &user)?;
    let (b64, bytes) = decode_torrent_b64(&req.torrent_base64)?;
    let fname = req.filename.as_deref().unwrap_or("upload.torrent");
    let stem = fname.strip_suffix(".torrent").unwrap_or(fname);
    let parsed_torrent = crate::torrent::parse_torrent_metadata(&bytes, fname).ok();
    if let Some(ref pt) = parsed_torrent {
        validate_torrent_urls_for_user(&pt.external_urls, user.is_admin()).await?;
    }
    let torrent_hash = parsed_torrent
        .as_ref()
        .filter(|p| p.info_hash.len() >= 32)
        .map(|p| p.info_hash.as_str());
    let torrent_title = parsed_torrent
        .as_ref()
        .map(|p| p.title.as_str())
        .unwrap_or(stem);
    let eff_dir = resolve_effective_save_path(&core, &hub, &user, &req.engine, req.save_path.as_deref(), true).await?;
    let save_path = Some(eff_dir.clone());
    let conflict_renamed = if matches!(req.engine.as_str(), "qb" | "aria2" | "transmission" | "xunlei")
        && has_cross_engine_conflict(&hub, req.engine.as_str(), torrent_hash, Some(torrent_title), &eff_dir).await
    {
        let is_single = parsed_torrent
            .as_ref()
            .is_some_and(|p| p.files.len() == 1 && !p.files[0].name.contains('/'));
        Some(resolve_conflict_title(torrent_title, req.engine.as_str(), is_single))
    } else {
        None
    };
    match req.engine.as_str() {
        "qb" => {
            hub.qb()?.add_torrent_bytes(&bytes, fname, save_path.as_deref(), conflict_renamed.as_deref()).await?;
            hub.record_submission(&req.engine, torrent_hash, Some(torrent_title));
        }
        "aria2" => {
            hub.aria2()?.add_torrent_base64(b64, save_path.as_deref(), conflict_renamed.as_deref()).await?;
            hub.record_submission(&req.engine, torrent_hash, Some(torrent_title));
        }
        "transmission" => {
            hub.transmission()?.add_torrent_bytes(&bytes, save_path.as_deref(), conflict_renamed.as_deref()).await?;
            hub.record_submission(&req.engine, torrent_hash, Some(torrent_title));
        }
        "xunlei" => {
            let xl_iso_dir = conflict_renamed
                .as_deref()
                .map(|r| xunlei_conflict_save_dir(&eff_dir, r));
            let xl_save_path = xl_iso_dir.as_deref().or(save_path.as_deref());
            let (xl_hash, xl_name) =
                hub.xunlei()?.add_torrent_bytes(&bytes, fname, xl_save_path, conflict_renamed.as_deref()).await?;
            hub.record_submission(
                &req.engine,
                xl_hash.as_deref().or(torrent_hash),
                Some(xl_name.as_str()).filter(|s| !s.is_empty()).or(Some(torrent_title)),
            );
        }
        _ => return Err(AppError::BadRequest("不支持的下载引擎".into())),
    }
    hub.invalidate_engine_cache(&req.engine);
    Ok(Json(serde_json::json!({ "ok": true, "auto_renamed": conflict_renamed })))
}

/// 上传 .torrent 种子文件并解析全部文件列表供选片改名
pub async fn inspect_torrent(
    user: AuthUser,
    State(core): State<CoreState>,
    State(hub): State<Arc<DownloaderHub>>,
    Json(req): Json<TorrentDownloadReq>,
) -> Result<Json<crate::model::InspectResult>, AppError> {
    ensure_dl_writable(&core, &user)?;
    let (b64, bytes) = decode_torrent_b64(&req.torrent_base64)?;
    let fname = req.filename.as_deref().unwrap_or("upload.torrent");
    let parsed_full = crate::torrent::parse_torrent_metadata(&bytes, fname).ok();
    if let Some(ref pt) = parsed_full {
        validate_torrent_urls_for_user(&pt.external_urls, user.is_admin()).await?;
    }
    let parsed_info = parsed_full
        .filter(|p| p.info_hash.len() >= 32)
        .map(|p| (p.info_hash, p.title));
    let eff_dir = resolve_effective_save_path(&core, &hub, &user, &req.engine, req.save_path.as_deref(), true).await?;
    let save_path = Some(eff_dir.clone());
    let (task_id, mut title, raw_files) = match req.engine.as_str() {
        "qb" => hub.qb()?.inspect_torrent_bytes(&bytes, fname, save_path.as_deref()).await?,
        "aria2" => hub.aria2()?.inspect_torrent_base64(b64, fname, save_path.as_deref()).await?,
        "transmission" => hub.transmission()?.inspect_torrent_bytes(&bytes, save_path.as_deref()).await?,
        "xunlei" => hub.xunlei()?.inspect_torrent_bytes(&bytes, fname, user.user_id).await?,
        _ => return Err(AppError::BadRequest("不支持的下载引擎".into())),
    };
    if matches!(req.engine.as_str(), "qb" | "aria2" | "transmission") {
        hub.invalidate_engine_cache(&req.engine);
    }
    let check_hash = parsed_info
        .as_ref()
        .map(|(h, _)| h.clone())
        .or_else(|| normalize_infohash(&task_id));
    if has_cross_engine_conflict(&hub, &req.engine, check_hash.as_deref(), Some(&title), &eff_dir).await {
        let is_single = raw_files.len() == 1 && !raw_files[0].name.contains('/');
        title = resolve_conflict_title(&title, &req.engine, is_single);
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
    hub.notify_activity();
    ensure_dl_writable(&core, &user)?;
    let eff_dir = resolve_effective_save_path(&core, &hub, &user, &req.engine, req.save_path.as_deref(), true).await?;
    let save_path = Some(eff_dir.clone());
    let commit_hash = if let Some(h) = req.url.as_deref().and_then(extract_infohash) {
        Some(h)
    } else if req.engine == "xunlei" && req.task_id.starts_with("xl_res_") {
        if let Ok(xl) = hub.xunlei() {
            xl.inspected_info_hash(&req.task_id).await
        } else {
            None
        }
    } else if req.engine == "aria2" {
        hub.aria2().ok().and_then(|a2| a2.inspected_info_hash(&req.task_id))
    } else {
        normalize_infohash(&req.task_id)
    };
    let mut final_title = req.title.clone();
    let commit_conflict = has_cross_engine_conflict(
        &hub,
        &req.engine,
        commit_hash.as_deref(),
        final_title.as_deref(),
        &eff_dir,
    )
    .await;
    let already_suffixed = final_title
        .as_deref()
        .is_some_and(|t| has_engine_suffix(t, &req.engine));
    let conflict_isolate = commit_conflict || already_suffixed;
    if req.engine == "xunlei"
        && commit_conflict
        && let Some(ref t) = final_title
        && !t.trim().is_empty()
    {
        let is_single = req.all_indices.len() <= 1;
        final_title = Some(if is_single {
            append_engine_suffix_for_file(t, "xunlei")
        } else {
            append_engine_suffix_for_dir(t, "xunlei")
        });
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
        let is_bt = commit_hash.is_some()
            || req
                .url
                .as_deref()
                .is_some_and(|u| u.len() >= 7 && u[..7].eq_ignore_ascii_case("magnet:"));
        let xl_iso_dir = if conflict_isolate && is_bt {
            Some(xunlei_conflict_save_dir(
                &eff_dir,
                custom_title.as_deref().unwrap_or("download"),
            ))
        } else {
            None
        };
        let xl_save_path = xl_iso_dir.as_deref().or(save_path.as_deref());
        let (xl_hash, xl_name) = hub.xunlei()?.commit_selected(
            &req.task_id,
            &req.selected_indices,
            xl_save_path,
            custom_title.as_deref(),
            user.user_id,
            user.is_admin(),
        ).await?;
        hub.record_submission(
            "xunlei",
            xl_hash.as_deref().or(commit_hash.as_deref()),
            Some(xl_name.as_str()).filter(|s| !s.is_empty()).or(custom_title.as_deref()).or(final_title.as_deref()),
        );
        hub.invalidate_engine_cache("xunlei");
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
    hub.invalidate_engine_cache(&req.engine);
    Ok(Json(serde_json::json!({ "ok": true })))
}

pub async fn list_task_files(
    user: AuthUser,
    State(core): State<CoreState>,
    State(hub): State<Arc<DownloaderHub>>,
    Path((engine, id)): Path<(String, String)>,
) -> Result<Json<Vec<crate::model::TaskFileEntry>>, AppError> {
    ensure_dl_writable(&core, &user)?;
    verify_task_access(&core, &hub, &user, &engine, &id).await?;
    let mut files = match engine.as_str() {
        "qb" => hub.qb()?.list_files(&id).await?,
        "aria2" => hub.aria2()?.list_files(&id).await?,
        "transmission" => hub.transmission()?.list_files(&id).await?,
        "xunlei" => hub.xunlei()?.list_files(&id).await?,
        _ => return Err(AppError::BadRequest("未知下载引擎".into())),
    };

    let user_canon_root = match user_scope(&core, &user)? {
        UserScope::Admin => None,
        UserScope::Scoped(p) => Some(p),
    };
    let mount_roots: Vec<(String, std::path::PathBuf)> = core
        .mounts
        .list_mounts()
        .into_iter()
        .filter_map(|m| {
            core.mounts
                .canonical_path(&m.name)
                .or_else(|| m.path.canonicalize().ok())
                .map(|p| (m.name, p))
        })
        .collect();

    let files = tokio::task::spawn_blocking(move || {
        let mut dir_cache: std::collections::HashMap<std::path::PathBuf, Option<std::path::PathBuf>> =
            std::collections::HashMap::new();
        for entry in &mut files {
            let Some(ref dp) = entry.disk_path else {
                continue;
            };
            let canon_file = if let Some(parent) = dp.parent()
                && let Some(name) = dp.file_name()
            {
                let cp = dir_cache
                    .entry(parent.to_path_buf())
                    .or_insert_with(|| parent.canonicalize().ok());
                match cp.as_ref().map(|p| p.join(name)) {
                    Some(joined) => joined,
                    None => continue,
                }
            } else {
                let Ok(c) = dp.canonicalize() else { continue };
                c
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
        files
    })
    .await
    .map_err(|e| AppError::Internal(e.to_string()))?;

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

