use super::{
    DiskQuery, FileEntry, ListQuery, PathPayload, RenamePayload, SaveTextPayload,
    ToggleHiddenPayload,
};
use axum::{
    extract::{Query, State},
    Json,
};
use dashmap::DashMap;
use korafs_auth::jwt::AuthUser;
use korafs_core::context::{check_disk_space, CoreState};
use korafs_core::error::AppError;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use tokio::sync::Semaphore;
use tokio::task::JoinSet;
use std::time::{Instant, UNIX_EPOCH};

const DIR_CACHE_TTL_SECS: u64 = 60;
type DirSummaryCache = DashMap<(PathBuf, bool), (Instant, i64, u64, u64)>;

fn dir_count_cache() -> &'static DirSummaryCache {
    static CACHE: OnceLock<DirSummaryCache> = OnceLock::new();
    CACHE.get_or_init(DashMap::new)
}

/// 使指定路径及其所有上级目录的项数/大小缓存失效（防止深层子目录增删改导致上层目录大小陈旧）
pub fn invalidate_dir_cache_for(path: &Path) {
    let cache = dir_count_cache();
    let mut cur = Some(path);
    while let Some(p) = cur {
        cache.remove(&(p.to_path_buf(), false));
        cache.remove(&(p.to_path_buf(), true));
        cur = p.parent();
    }
}

fn dir_summary_sync(dir: &Path, mtime: i64, show_hidden: bool) -> (u64, u64) {
    let cache = dir_count_cache();
    let cache_key = (dir.to_path_buf(), show_hidden);
    if let Some(hit) = cache.get(&cache_key)
        && hit.0.elapsed().as_secs() < DIR_CACHE_TTL_SECS
        && hit.1 == mtime
    {
        return (hit.2, hit.3);
    }
    let Ok(rd) = std::fs::read_dir(dir) else { return (0, 0) };
    let mut direct_cnt = 0u64;
    let mut total_size = 0u64;
    let mut stack: Vec<PathBuf> = Vec::new();
    let mut visited = 0usize;
    const MAX_ENTRIES: usize = 10_000;

    for ent in rd.flatten() {
        if visited >= MAX_ENTRIES {
            break;
        }
        let name = ent.file_name().to_string_lossy().into_owned();
        if korafs_core::sandbox::is_forbidden_segment(&name) {
            continue;
        }
        if !show_hidden && name.starts_with('.') {
            continue;
        }
        let Ok(ft) = ent.file_type() else { continue };
        if ft.is_symlink() {
            continue;
        }
        direct_cnt += 1;
        visited += 1;
        if ft.is_dir() {
            stack.push(ent.path());
        } else if let Ok(md) = ent.metadata() {
            total_size = total_size.saturating_add(md.len());
        }
    }

    while let Some(sub) = stack.pop() {
        if visited >= MAX_ENTRIES {
            break;
        }
        let Ok(srd) = std::fs::read_dir(&sub) else { continue };
        for ent in srd.flatten() {
            if visited >= MAX_ENTRIES {
                break;
            }
            let name = ent.file_name().to_string_lossy().into_owned();
            if korafs_core::sandbox::is_forbidden_segment(&name) {
                continue;
            }
            if !show_hidden && name.starts_with('.') {
                continue;
            }
            let Ok(ft) = ent.file_type() else { continue };
            if ft.is_symlink() {
                continue;
            }
            visited += 1;
            if ft.is_dir() {
                stack.push(ent.path());
            } else if let Ok(md) = ent.metadata() {
                total_size = total_size.saturating_add(md.len());
            }
        }
    }

    if cache.len() >= 2048 {
        cache.clear();
    }
    cache.insert(cache_key, (Instant::now(), mtime, direct_cnt, total_size));
    (direct_cnt, total_size)
}

pub async fn list_dir(
    user: AuthUser,
    State(core): State<CoreState>,
    Query(q): Query<ListQuery>,
) -> Result<Json<Vec<FileEntry>>, AppError> {
    let can_hidden = user.can_access_hidden();
    let (mount, full_path, clean_rel) = core.mounts.resolve_for_user(&q.mount, &q.path, &user.root_dir, user.readonly, can_hidden)?;
    let canon_root = tokio::fs::canonicalize(&mount.path)
        .await
        .unwrap_or_else(|_| mount.path.clone());
    let mut rd = tokio::fs::read_dir(&full_path).await?;
    let mut entries: Vec<(FileEntry, Option<PathBuf>)> = Vec::new();

    let show_hidden = q.show_hidden && can_hidden;
    while let Some(item) = rd.next_entry().await? {
        let name = item.file_name().to_string_lossy().into_owned();
        if korafs_core::sandbox::is_forbidden_segment(&name) {
            continue;
        }
        let is_hidden = name.starts_with('.');
        if !show_hidden && is_hidden {
            continue;
        }
        let Ok(ft) = item.file_type().await else { continue };
        let item_path = item.path();
        if ft.is_symlink() {
            let Ok(canon_target) = tokio::fs::canonicalize(&item_path).await else { continue };
            if korafs_core::sandbox::verify_canonical_inside(&canon_target, &canon_root, show_hidden).is_err() {
                continue;
            }
        }
        let Ok(meta) = item.metadata().await else { continue };
        let rel = if clean_rel.is_empty() { name.clone() } else { format!("{clean_rel}/{name}") };
        let mtime = meta.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_secs() as i64).unwrap_or(0);
        let is_dir = meta.is_dir();
        let mime = if is_dir {
            "inode/directory".into()
        } else {
            mime_guess::from_path(&name).first_or_octet_stream().to_string()
        };
        entries.push((
            FileEntry {
                name,
                path: rel,
                is_dir,
                is_hidden,
                size: meta.len(),
                mtime,
                mime,
                item_count: None,
            },
            is_dir.then_some(item_path),
        ));
    }

    entries.sort_by_cached_key(|(e, _)| (!e.is_dir, e.name.to_lowercase()));
    let mut dir_jobs: Vec<(usize, PathBuf, i64)> = Vec::new();
    for (idx, (e, p_opt)) in entries.iter().enumerate() {
        if dir_jobs.len() >= 48 {
            break;
        }
        if let Some(dir_p) = p_opt {
            dir_jobs.push((idx, dir_p.clone(), e.mtime));
        }
    }

    // 多核并行统计子目录项数（先按展示顺序排序再取前 48 个目录）
    if !dir_jobs.is_empty() {
        let workers = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4).clamp(2, 16);
        let sem = Arc::new(Semaphore::new(workers));
        let mut set = JoinSet::new();
        for (idx, dir_p, dir_mtime) in dir_jobs {
            let sem_c = sem.clone();
            set.spawn(async move {
                let _permit = sem_c.acquire_owned().await.ok();
                let (cnt, total_sz) = tokio::task::spawn_blocking(move || dir_summary_sync(&dir_p, dir_mtime, show_hidden)).await.unwrap_or((0, 0));
                (idx, cnt, total_sz)
            });
        }
        while let Some(res) = set.join_next().await {
            if let Ok((idx, cnt, total_sz)) = res
                && let Some((ent, _)) = entries.get_mut(idx)
            {
                ent.item_count = Some(cnt);
                ent.size = total_sz;
            }
        }
    }

    let out: Vec<FileEntry> = entries.into_iter().map(|(e, _)| e).collect();
    Ok(Json(out))
}


pub async fn get_disk_usage(
    user: AuthUser,
    State(core): State<CoreState>,
    Query(q): Query<DiskQuery>,
) -> Result<Json<serde_json::Value>, AppError> {
    let (mount, _, _) = core.mounts.resolve_for_user(&q.mount, "", &user.root_dir, user.readonly, user.can_access_hidden())?;
    let (total, used, avail) = check_disk_space(&mount.path).unwrap_or((0, 0, 0));
    let pct = if total > 0 {
        ((used as f64 / total as f64) * 100.0).clamp(0.0, 100.0)
    } else {
        0.0
    };
    Ok(Json(serde_json::json!({
        "total_bytes": total,
        "used_bytes": used,
        "avail_bytes": avail,
        "used_percent": (pct * 10.0).round() / 10.0,
    })))
}


pub async fn mkdir(user: AuthUser, State(core): State<CoreState>, Json(req): Json<PathPayload>) -> Result<Json<serde_json::Value>, AppError> {
    let (mount, full, clean_rel) = core.mounts.resolve_for_user(&req.mount, &req.path, &user.root_dir, user.readonly, user.can_access_hidden())?;
    if mount.readonly { return Err(AppError::Forbidden("当前账号仅有只读权限".into())); }
    if clean_rel.is_empty() { return Err(AppError::BadRequest("目录名称不能为空".into())); }
    tokio::fs::create_dir_all(&full).await?;
    invalidate_dir_cache_for(&full);
    core.emit_fs_change(&full);
    Ok(Json(serde_json::json!({ "ok": true })))
}

pub async fn rename(user: AuthUser, State(core): State<CoreState>, Json(req): Json<RenamePayload>) -> Result<Json<serde_json::Value>, AppError> {
    let (mount, _, from, from_rel) = core.mounts.resolve_logical_leaf_for_user(
        &req.mount,
        &req.from,
        &user.root_dir,
        user.readonly,
        user.can_access_hidden(),
    )?;
    if mount.readonly { return Err(AppError::Forbidden("当前账号仅有只读权限".into())); }
    let (_, to, to_rel) = core.mounts.resolve_for_user(&req.mount, &req.to, &user.root_dir, user.readonly, user.can_access_hidden())?;
    if from_rel.is_empty() || to_rel.is_empty() {
        return Err(AppError::Forbidden("禁止重命名根目录".into()));
    }
    if tokio::fs::symlink_metadata(&from).await.map(|m| m.file_type().is_symlink()).unwrap_or(false) {
        return Err(AppError::Forbidden("禁止重命名软链接".into()));
    }
    if from == to {
        return Ok(Json(serde_json::json!({ "ok": true })));
    }
    if tokio::fs::symlink_metadata(&to).await.is_ok() {
        return Err(AppError::Conflict("目标文件或文件夹已存在".into()));
    }
    tokio::fs::rename(&from, &to).await?;
    crate::stream::purge_shares_for_path(&core.db, &mount.name, &from_rel, &user.root_dir).await;
    crate::stream::purge_shares_for_path(&core.db, &mount.name, &to_rel, &user.root_dir).await;
    korafs_core::db::purge_thumbs_for_path(&core.db, &core.config.media.thumbs_dir, &from).await;
    korafs_core::db::purge_thumbs_for_path(&core.db, &core.config.media.thumbs_dir, &to).await;
    invalidate_dir_cache_for(&from);
    invalidate_dir_cache_for(&to);
    core.emit_fs_change(&from);
    core.emit_fs_change(&to);
    Ok(Json(serde_json::json!({ "ok": true })))
}


pub async fn toggle_hidden(
    user: AuthUser,
    State(core): State<CoreState>,
    Json(req): Json<ToggleHiddenPayload>,
) -> Result<Json<serde_json::Value>, AppError> {
    if req.paths.is_empty() {
        return Ok(Json(serde_json::json!({ "ok": true, "updated": 0, "skipped": 0 })));
    }
    if !user.can_access_hidden() {
        return Err(AppError::Forbidden("当前账号无权管理隐藏文件".into()));
    }
    let (mount, _, _) = core.mounts.resolve_for_user(&req.mount, "", &user.root_dir, user.readonly, user.can_access_hidden())?;
    if mount.readonly {
        return Err(AppError::Forbidden("当前账号仅有只读权限".into()));
    }

    let mut updated = 0usize;
    let mut skipped = 0usize;
    for raw_path in &req.paths {
        let (_, _, from, from_rel) = core.mounts.resolve_logical_leaf_for_user(
            &req.mount,
            raw_path,
            &user.root_dir,
            user.readonly,
            user.can_access_hidden(),
        )?;
        if from_rel.is_empty() {
            return Err(AppError::Forbidden("禁止隐藏根目录".into()));
        }
        let Ok(meta) = tokio::fs::symlink_metadata(&from).await else {
            skipped += 1;
            continue;
        };
        if meta.file_type().is_symlink() {
            return Err(AppError::Forbidden("禁止修改软链接的隐藏属性".into()));
        }
        let Some(fname) = from.file_name().and_then(|n| n.to_str()) else {
            return Err(AppError::BadRequest("无效的文件名".into()));
        };
        if korafs_core::sandbox::is_forbidden_segment(fname) {
            return Err(AppError::Forbidden("禁止修改系统保留文件".into()));
        }

        let target_name = if req.hidden {
            if fname.starts_with('.') {
                skipped += 1;
                continue;
            }
            format!(".{fname}")
        } else {
            if !fname.starts_with('.') {
                skipped += 1;
                continue;
            }
            let trimmed = fname.trim_start_matches('.');
            if trimmed.is_empty() {
                return Err(AppError::BadRequest("无法取消隐藏该文件名".into()));
            }
            trimmed.to_string()
        };

        if korafs_core::sandbox::is_forbidden_segment(&target_name) {
            return Err(AppError::Forbidden(format!("目标名称 '{target_name}' 为系统保留名称")));
        }

        let to_rel = if let Some(slash) = from_rel.rfind('/') {
            format!("{}/{}", &from_rel[..slash], target_name)
        } else {
            target_name.clone()
        };
        let (_, to, to_rel_clean) = core.mounts.resolve_for_user(&req.mount, &to_rel, &user.root_dir, user.readonly, user.can_access_hidden())?;
        if to.exists() {
            return Err(AppError::BadRequest(format!("目标 '{target_name}' 已存在，无法切换隐藏状态")));
        }

        if let Err(e) = tokio::fs::rename(&from, &to).await {
            if e.kind() == std::io::ErrorKind::PermissionDenied {
                return Err(AppError::Forbidden(
                    "操作系统拒绝重命名：当前运行用户对该文件或所在目录缺少写权限，请检查目录属主与权限".into(),
                ));
            }
            return Err(e.into());
        }
        crate::stream::purge_shares_for_path(&core.db, &mount.name, &from_rel, &user.root_dir).await;
        crate::stream::purge_shares_for_path(&core.db, &mount.name, &to_rel_clean, &user.root_dir).await;
        korafs_core::db::purge_thumbs_for_path(&core.db, &core.config.media.thumbs_dir, &from).await;
        korafs_core::db::purge_thumbs_for_path(&core.db, &core.config.media.thumbs_dir, &to).await;
        invalidate_dir_cache_for(&from);
        invalidate_dir_cache_for(&to);
        core.emit_fs_change(&from);
        core.emit_fs_change(&to);
        updated += 1;
    }

    Ok(Json(serde_json::json!({
        "ok": true,
        "updated": updated,
        "skipped": skipped,
    })))
}


/// 在线保存乐观锁校验：核对毫秒级版本令牌或秒级修改时间，外部变更/删除时返回结构化 409 STALE_VERSION
pub(crate) async fn verify_optimistic_lock(
    full: &std::path::Path,
    expected_version: Option<&str>,
    expected_mtime: Option<i64>,
) -> Result<(), AppError> {
    let exp_ver = expected_version
        .map(|s| s.trim().trim_matches('"'))
        .filter(|s| !s.is_empty());
    if exp_ver.is_none() && expected_mtime.is_none() {
        return Ok(());
    }
    match tokio::fs::metadata(full).await {
        Ok(meta) => {
            let (cur_ver, cur_mtime, cur_size) = korafs_core::http_stream::file_version_info(&meta);
            let stale = if let Some(ev) = exp_ver {
                cur_ver != ev
            } else if let Some(em) = expected_mtime {
                cur_mtime != em
            } else {
                false
            };
            if stale {
                return Err(AppError::StaleVersion {
                    message: "文件已在其他终端被修改，已拦截保存以防止覆盖".into(),
                    current_version: Some(cur_ver),
                    current_mtime: Some(cur_mtime),
                    current_size: Some(cur_size),
                    deleted: false,
                });
            }
            Ok(())
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Err(AppError::StaleVersion {
            message: "原文件已被其他终端删除，已拦截保存以防止误覆盖".into(),
            current_version: None,
            current_mtime: None,
            current_size: None,
            deleted: true,
        }),
        Err(e) => Err(e.into()),
    }
}

pub async fn read_text(user: AuthUser, State(core): State<CoreState>, Query(q): Query<ListQuery>) -> Result<Json<serde_json::Value>, AppError> {
    let (_, full, _clean_rel) = core.mounts.resolve_for_user(&q.mount, &q.path, &user.root_dir, user.readonly, user.can_access_hidden())?;
    let meta = tokio::fs::metadata(&full).await?;
    if meta.len() > 15 * 1024 * 1024 {
        return Err(AppError::BadRequest("文本文件超过 15MB 在线预览限制".into()));
    }
    let bytes = tokio::fs::read(&full).await?;
    let content = String::from_utf8(bytes).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned());
    let (version, mtime, size) = korafs_core::http_stream::file_version_info(&meta);
    Ok(Json(serde_json::json!({ "content": content, "mtime": mtime, "size": size, "version": version })))
}

pub async fn save_text(user: AuthUser, State(core): State<CoreState>, Json(req): Json<SaveTextPayload>) -> Result<Json<serde_json::Value>, AppError> {
    let (mount, full, clean_rel) = core.mounts.resolve_for_user(&req.mount, &req.path, &user.root_dir, user.readonly, user.can_access_hidden())?;
    if mount.readonly {
        return Err(AppError::Forbidden("当前账号仅有只读权限".into()));
    }
    if clean_rel.is_empty() || full.is_dir() {
        return Err(AppError::BadRequest("保存目标必须是有效文件路径".into()));
    }
    if !req.force {
        verify_optimistic_lock(&full, req.expected_version.as_deref(), req.expected_mtime).await?;
    }
    let tmp = full.with_file_name(format!(".korafs_tmp_txt_{}", uuid::Uuid::new_v4().simple()));
    if let Err(e) = tokio::fs::write(&tmp, req.content.as_bytes()).await {
        let _ = tokio::fs::remove_file(&tmp).await;
        return Err(e.into());
    }
    if let Err(e) = tokio::fs::rename(&tmp, &full).await {
        let _ = tokio::fs::remove_file(&tmp).await;
        return Err(e.into());
    }
    invalidate_dir_cache_for(&full);
    core.emit_fs_change(&full);
    crate::stream::purge_shares_for_path(&core.db, &mount.name, &clean_rel, &user.root_dir).await;
    let meta = tokio::fs::metadata(&full).await?;
    let (version, new_mtime, size) = korafs_core::http_stream::file_version_info(&meta);
    Ok(Json(serde_json::json!({
        "ok": true,
        "mtime": new_mtime,
        "size": size,
        "version": version,
    })))
}

#[cfg(test)]
mod optimistic_lock_tests {
    use super::*;

    #[tokio::test]
    async fn optimistic_lock_detects_concurrent_modification_and_deletion() {
        let dir = std::env::temp_dir().join(format!("korafs_optlock_{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("note.txt");
        std::fs::write(&file, "v1").unwrap();
        let (v1, m1, _) = korafs_core::http_stream::file_version_info(&std::fs::metadata(&file).unwrap());

        assert!(verify_optimistic_lock(&file, Some(&v1), Some(m1)).await.is_ok());

        std::fs::write(&file, "v2-updated-content").unwrap();
        let err = verify_optimistic_lock(&file, Some(&v1), None).await.unwrap_err();
        match err {
            AppError::StaleVersion { deleted, current_version, current_size, .. } => {
                assert!(!deleted);
                assert_ne!(current_version.as_deref(), Some(v1.as_str()));
                assert_eq!(current_size, Some(18));
            }
            other => panic!("expected StaleVersion, got {other:?}"),
        }

        std::fs::remove_file(&file).unwrap();
        let err_del = verify_optimistic_lock(&file, Some(&v1), None).await.unwrap_err();
        match err_del {
            AppError::StaleVersion { deleted, .. } => assert!(deleted),
            other => panic!("expected StaleVersion(deleted=true), got {other:?}"),
        }

        let _ = std::fs::remove_dir_all(&dir);
    }
}
