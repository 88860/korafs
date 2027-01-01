use super::{
    invalidate_dir_cache_for, BatchDeletePayload, BatchTransferPayload, PathPayload,
    TransferPayload,
};
use axum::{extract::State, Json};
use korafs_auth::jwt::AuthUser;
use korafs_core::context::CoreState;
use korafs_core::error::AppError;
use std::path::{Path, PathBuf};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_util::sync::CancellationToken;

pub(crate) fn unique_non_conflicting_path(dst: &Path, is_dir: bool) -> PathBuf {
    if std::fs::symlink_metadata(dst).is_err() {
        return dst.to_path_buf();
    }
    let parent = dst.parent().unwrap_or_else(|| Path::new(""));
    let fname = dst.file_name().and_then(|s| s.to_str()).unwrap_or("item");
    let (stem, ext) = if is_dir {
        (fname.to_string(), String::new())
    } else if let Some(dot) = fname.rfind('.') {
        if dot > 0 {
            (fname[..dot].to_string(), fname[dot..].to_string())
        } else {
            (fname.to_string(), String::new())
        }
    } else {
        (fname.to_string(), String::new())
    };
    for idx in 1..=9999u32 {
        let candidate = parent.join(format!("{stem} ({idx}){ext}"));
        if std::fs::symlink_metadata(&candidate).is_err() {
            return candidate;
        }
    }
    parent.join(format!("{} ({}){}", stem, chrono::Utc::now().timestamp(), ext))
}


pub(crate) async fn remove_any(p: &Path) -> std::io::Result<()> {
    let meta = tokio::fs::symlink_metadata(p).await?;
    if meta.is_dir() && !meta.file_type().is_symlink() {
        tokio::fs::remove_dir_all(p).await
    } else {
        tokio::fs::remove_file(p).await
    }
}

/// 零数据丢失原子覆盖提交：文件对文件直接 POSIX rename 覆盖；涉及目录或异构类型时先将旧目标移至同目录备份槽，
/// 仅在新目标 rename 成功后清除备份，若 rename 失败（含 EXDEV/权限错误）则自动回滚恢复旧目标。
pub(crate) async fn replace_path_safely(src: &Path, dst: &Path) -> std::io::Result<()> {
    let dst_meta = match tokio::fs::symlink_metadata(dst).await {
        Ok(m) => Some(m),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(e),
    };
    let Some(dst_m) = dst_meta else {
        return tokio::fs::rename(src, dst).await;
    };
    let src_is_dir = tokio::fs::symlink_metadata(src)
        .await
        .map(|m| m.is_dir() && !m.file_type().is_symlink())
        .unwrap_or(false);
    let dst_is_dir = dst_m.is_dir() && !dst_m.file_type().is_symlink();
    if !src_is_dir && !dst_is_dir {
        return tokio::fs::rename(src, dst).await;
    }
    let bak = dst.with_file_name(format!(
        ".korafs_tmp_bak_{}",
        &uuid::Uuid::new_v4().simple().to_string()[..8]
    ));
    tokio::fs::rename(dst, &bak).await?;
    match tokio::fs::rename(src, dst).await {
        Ok(()) => {
            let _ = remove_any(&bak).await;
            Ok(())
        }
        Err(e) => {
            let _ = tokio::fs::rename(&bak, dst).await;
            Err(e)
        }
    }
}

pub async fn delete_item(user: AuthUser, State(core): State<CoreState>, Json(req): Json<PathPayload>) -> Result<Json<serde_json::Value>, AppError> {
    delete_batch(
        user,
        State(core),
        Json(BatchDeletePayload {
            mount: req.mount,
            paths: vec![req.path],
        }),
    )
    .await
}

/// 批量/单项删除：优先原子移入挂载根 .korafs_trash_<id> 后异步物理清除（秒级响应），
/// 跨文件系统或无法暂存时自动回退直接删除；任何权限/系统错误均显式返回，绝不静默假成功。
pub async fn delete_batch(
    user: AuthUser,
    State(core): State<CoreState>,
    Json(req): Json<BatchDeletePayload>,
) -> Result<Json<serde_json::Value>, AppError> {
    if req.paths.is_empty() {
        return Ok(Json(serde_json::json!({ "ok": true })));
    }
    if req.paths.len() > 5000 {
        return Err(AppError::BadRequest("单次批量删除数量超出上限（5000）".into()));
    }
    let (mount, _, _) = core.mounts.resolve_for_user(&req.mount, "", &user.root_dir, user.readonly, user.can_access_hidden())?;
    if mount.readonly {
        return Err(AppError::Forbidden("当前账号仅有只读权限".into()));
    }

    // 先全量解析并校验所有逻辑叶路径（绝不跟随叶软链，彻底阻断 self -> . 等仓内软链误删挂载根）
    let mut validated: Vec<(PathBuf, String, bool)> = Vec::with_capacity(req.paths.len());
    for rel in &req.paths {
        let (_, canon_root, logical, clean_rel) = core.mounts.resolve_logical_leaf_for_user(
            &req.mount,
            rel,
            &user.root_dir,
            user.readonly,
            user.can_access_hidden(),
        )?;
        if clean_rel.is_empty() || logical == canon_root {
            return Err(AppError::Forbidden("禁止删除根目录".into()));
        }
        // 使用 symlink_metadata，确保失效软链与仓内软链都能仅解除软链本身，绝不跟随删除目标
        if let Ok(meta) = tokio::fs::symlink_metadata(&logical).await {
            validated.push((logical, clean_rel, meta.file_type().is_symlink()));
        }
    }
    if validated.is_empty() {
        return Ok(Json(serde_json::json!({ "ok": true })));
    }
    // 对父子嵌套路径 O(N log N) 去重（按路径组件排序并仅与最近保留前缀比较，零临时字符串分配）
    validated.sort_by(|a, b| Path::new(&a.1).components().cmp(Path::new(&b.1).components()));
    let mut kept_validated: Vec<(PathBuf, String, bool)> = Vec::with_capacity(validated.len());
    for item in validated {
        let shadowed = kept_validated
            .last()
            .is_some_and(|(_, p, _)| Path::new(&item.1).starts_with(Path::new(p)));
        if !shadowed {
            kept_validated.push(item);
        }
    }
    let validated = kept_validated;

    let full_tid = uuid::Uuid::new_v4().to_string();
    let trash_dir = mount.path.join(format!(".korafs_trash_{}", &full_tid[..8]));
    let has_non_symlink = validated.iter().any(|(_, _, is_sym)| !*is_sym);
    let trash_ready = has_non_symlink && tokio::fs::create_dir_all(&trash_dir).await.is_ok();

    let mut deleted: Vec<(Option<PathBuf>, PathBuf, String, bool)> = Vec::new();
    let mut staged_in_trash = false;
    let mut failures: Vec<(String, std::io::Error)> = Vec::new();

    for (idx, (orig, clean_rel, is_symlink)) in validated.into_iter().enumerate() {
        let item_name = orig
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| clean_rel.clone());
        let is_dir = !is_symlink
            && tokio::fs::symlink_metadata(&orig)
                .await
                .is_ok_and(|m| m.is_dir());
        let mut removed = false;
        let mut slot_used: Option<PathBuf> = None;
        let mut last_err: Option<std::io::Error> = None;

        if is_symlink {
            match tokio::fs::remove_file(&orig).await {
                Ok(()) => removed = true,
                Err(e) => last_err = Some(e),
            }
        } else {
            if trash_ready {
                let trash_slot = trash_dir.join(format!("item_{idx}"));
                match tokio::fs::rename(&orig, &trash_slot).await {
                    Ok(()) => {
                        removed = true;
                        staged_in_trash = true;
                        slot_used = Some(trash_slot);
                    }
                    Err(e) => {
                        last_err = Some(e);
                    }
                }
            }

            if !removed {
                match remove_any(&orig).await {
                    Ok(()) => {
                        removed = true;
                    }
                    Err(e) => {
                        last_err = Some(e);
                    }
                }
            }
        }

        if removed {
            deleted.push((slot_used, orig, clean_rel, is_dir));
        } else if let Some(err) = last_err {
            failures.push((item_name, err));
        }
    }

    if !staged_in_trash && trash_ready {
        let _ = tokio::fs::remove_dir_all(&trash_dir).await;
    }

    let total_count = deleted.len();
    if total_count > 0 {
        let mut notified_parents = std::collections::HashSet::new();
        for (_, orig, _, _) in &deleted {
            if let Some(parent) = orig.parent()
                && notified_parents.insert(parent.to_path_buf())
            {
                invalidate_dir_cache_for(orig);
                core.emit_fs_change(orig);
            }
        }
    }
    let mut returned_task_id: Option<String> = None;
    if total_count > 0 {
        let track_progress = staged_in_trash && (total_count > 32 || deleted.iter().any(|(_, _, _, d)| *d));
        let single_name = if total_count == 1 {
            deleted[0].1.file_name().map(|n| n.to_string_lossy().into_owned())
        } else {
            None
        };
        let label_target = single_name.unwrap_or_else(|| format!("{total_count} 项"));

        let bg_task_id = if track_progress {
            let tid = full_tid.clone();
            let msg = format!("正在删除 {label_target}...");
            let _ = crate::tasks::create_task_with_id(&core, &tid, user.user_id, "delete", &msg).await;
            let cancel = CancellationToken::new();
            core.task_tokens.insert(tid.clone(), cancel.clone());
            returned_task_id = Some(tid.clone());
            Some((tid, cancel))
        } else {
            None
        };

        let core_bg = core.clone();
        tokio::spawn(async move {
            if staged_in_trash {
                if let Some((tid, cancel)) = bg_task_id {
                    let mut guard = crate::tasks::TaskCleanupGuard::new(core_bg.clone(), tid.clone());
                    let mut purge_started = vec![false; deleted.len()];
                    let mut last_flush = std::time::Instant::now() - std::time::Duration::from_secs(2);
                    let total_slots = deleted.len().max(1);
                    for (slot_idx, (slot_opt, _, _, _)) in deleted.iter().enumerate() {
                        if cancel.is_cancelled() {
                            break;
                        }
                        if let Some(slot) = slot_opt {
                            purge_started[slot_idx] = true;
                            let slot_c = slot.clone();
                            let entries = tokio::task::spawn_blocking(move || collect_entries_bottom_up(&slot_c))
                                .await
                                .unwrap_or_default();
                            for (entry_path, is_dir) in entries {
                                if cancel.is_cancelled() {
                                    break;
                                }
                                if is_dir {
                                    let _ = tokio::fs::remove_dir(&entry_path).await;
                                } else {
                                    let _ = tokio::fs::remove_file(&entry_path).await;
                                }
                                if last_flush.elapsed().as_millis() >= 350 {
                                    last_flush = std::time::Instant::now();
                                    let pct = ((slot_idx as u128 * 100 / total_slots as u128) as i64).clamp(0, 99);
                                    crate::tasks::update_task(&core_bg.db, &tid, "running", pct, &format!("正在删除 {label_target} ({pct}%)")).await;
                                }
                            }
                            if !cancel.is_cancelled() {
                                let _ = remove_any(slot).await;
                            }
                        }
                    }
                    let was_cancelled = cancel.is_cancelled();
                    if !was_cancelled {
                        let _ = tokio::fs::remove_dir_all(&trash_dir).await;
                    } else {
                        for (slot_idx, (slot_opt, orig, _, _)) in deleted.iter().enumerate() {
                            if let Some(slot) = slot_opt {
                                if !purge_started[slot_idx]
                                    && tokio::fs::symlink_metadata(slot).await.is_ok()
                                    && tokio::fs::symlink_metadata(orig).await.is_err()
                                {
                                    let _ = tokio::fs::rename(slot, orig).await;
                                    invalidate_dir_cache_for(orig);
                                    core_bg.emit_fs_change(orig);
                                } else if purge_started[slot_idx] {
                                    // 绝不把已部分删除的目录恢复回原位，改为彻底清理残留垃圾槽
                                    let _ = remove_any(slot).await;
                                }
                            }
                        }
                        let _ = tokio::fs::remove_dir(&trash_dir).await;
                    }
                    let (final_st, final_prog, final_msg) = if was_cancelled {
                        ("cancelled", 0, format!("已取消删除任务：{label_target}"))
                    } else {
                        ("done", 100, format!("已删除 {label_target}"))
                    };
                    crate::tasks::update_task(&core_bg.db, &tid, final_st, final_prog, &final_msg).await;
                    guard.finish();
                    if was_cancelled {
                        for (slot_idx, (slot_opt, orig, _, _)) in deleted.into_iter().enumerate() {
                            if slot_opt.is_none()
                                || purge_started[slot_idx]
                                || tokio::fs::symlink_metadata(&orig).await.is_err()
                            {
                                invalidate_dir_cache_for(&orig);
                                core_bg.emit_fs_change(&orig);
                                korafs_core::db::purge_shares_for_canonical_path(&core_bg.db, &core_bg.mounts, &orig).await;
                                korafs_core::db::purge_thumbs_for_path(&core_bg.db, &core_bg.config.media.thumbs_dir, &orig).await;
                            }
                        }
                        return;
                    }
                } else if let Err(e) = tokio::fs::remove_dir_all(&trash_dir).await {
                    tracing::warn!(path = %trash_dir.display(), error = %e, "Failed to purge staged trash directory");
                }
            }
            for (_, orig, _, _) in deleted {
                invalidate_dir_cache_for(&orig);
                core_bg.emit_fs_change(&orig);
                korafs_core::db::purge_shares_for_canonical_path(&core_bg.db, &core_bg.mounts, &orig).await;
                korafs_core::db::purge_thumbs_for_path(&core_bg.db, &core_bg.config.media.thumbs_dir, &orig).await;
            }
        });
    }

    if !failures.is_empty() {
        let all_perm = failures.iter().all(|(_, e)| e.kind() == std::io::ErrorKind::PermissionDenied);
        let detail = failures
            .iter()
            .take(3)
            .map(|(name, e)| format!("{name}: {e}"))
            .collect::<Vec<_>>()
            .join("; ");
        let msg = if total_count > 0 {
            format!("部分删除失败（已删 {} 项，失败 {} 项）：{}", total_count, failures.len(), detail)
        } else {
            format!("删除失败：{detail}")
        };
        return Err(if all_perm {
            AppError::Forbidden(msg)
        } else {
            AppError::Internal(msg)
        });
    }

    if let Some(tid) = returned_task_id {
        Ok(Json(serde_json::json!({ "ok": true, "task_id": tid })))
    } else {
        Ok(Json(serde_json::json!({ "ok": true })))
    }
}


fn collect_entries_bottom_up(root: &Path) -> Vec<(PathBuf, bool)> {
    let mut dirs_to_visit = vec![root.to_path_buf()];
    let mut dir_order = Vec::new();
    let mut files = Vec::new();
    while let Some(dir) = dirs_to_visit.pop() {
        dir_order.push(dir.clone());
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        for ent in rd.flatten() {
            let p = ent.path();
            let is_dir = ent.file_type().map(|ft| ft.is_dir() && !ft.is_symlink()).unwrap_or(false);
            if is_dir {
                dirs_to_visit.push(p);
            } else {
                files.push((p, false));
            }
        }
    }
    for d in dir_order.into_iter().rev() {
        files.push((d, true));
    }
    files
}

async fn calc_total_bytes(src: &Path, allow_hidden: bool) -> u64 {
    let src_owned = src.to_path_buf();
    tokio::task::spawn_blocking(move || {
        let Ok(meta) = std::fs::symlink_metadata(&src_owned) else { return 0 };
        if meta.file_type().is_symlink() {
            return 0;
        }
        if meta.is_file() {
            return meta.len();
        }
        let mut total = 0u64;
        let mut stack = vec![src_owned];
        while let Some(dir) = stack.pop() {
            if let Ok(rd) = std::fs::read_dir(&dir) {
                for ent in rd.flatten() {
                    let name_os = ent.file_name();
                    let name = name_os.to_string_lossy();
                    if korafs_core::sandbox::is_forbidden_segment(&name)
                        || (!allow_hidden && name.starts_with('.'))
                    {
                        continue;
                    }
                    let Ok(ft) = ent.file_type() else { continue };
                    if ft.is_symlink() {
                        continue;
                    }
                    if let Ok(m) = ent.metadata() {
                        if m.is_dir() {
                            stack.push(ent.path());
                        } else {
                            total = total.saturating_add(m.len());
                        }
                    }
                }
            }
        }
        total
    })
    .await
    .unwrap_or(0)
}

struct CopyTracker<'a> {
    done: u64,
    total: u64,
    db: &'a sqlx::SqlitePool,
    tid: &'a str,
    label: &'a str,
    cancel: &'a CancellationToken,
    last_flush: std::time::Instant,
    buf: Vec<u8>,
    report_progress: bool,
}

async fn copy_file_tracked(
    from: &Path,
    to: &Path,
    tr: &mut CopyTracker<'_>,
) -> std::io::Result<()> {
    let mut src = tokio::fs::File::open(from).await?;
    let mut dst = tokio::fs::File::create(to).await?;
    loop {
        if tr.cancel.is_cancelled() {
            return Err(std::io::Error::new(std::io::ErrorKind::Interrupted, "CANCELLED"));
        }
        let n = src.read(&mut tr.buf).await?;
        if n == 0 {
            break;
        }
        dst.write_all(&tr.buf[..n]).await?;
        tr.done = tr.done.saturating_add(n as u64);
        if tr.report_progress && tr.total > 0 && tr.last_flush.elapsed().as_millis() >= 350 {
            tr.last_flush = std::time::Instant::now();
            let pct = ((tr.done as u128 * 100 / tr.total as u128) as i64).clamp(0, 99);
            crate::tasks::update_task(tr.db, tr.tid, "running", pct, &format!("{} ({}%)", tr.label, pct)).await;
        }
    }
    dst.flush().await?;
    Ok(())
}

#[expect(clippy::too_many_arguments)]
async fn copy_recursive_staged(
    src: PathBuf,
    staging_dst: PathBuf,
    db: &sqlx::SqlitePool,
    tid: &str,
    label: &str,
    cancel: &CancellationToken,
    allow_hidden: bool,
    report_progress: bool,
) -> std::io::Result<bool> {
    let mut tr = CopyTracker {
        done: 0,
        total: if report_progress { calc_total_bytes(&src, allow_hidden).await } else { 0 },
        db,
        tid,
        label,
        cancel,
        last_flush: std::time::Instant::now() - std::time::Duration::from_secs(2),
        buf: vec![0u8; 1024 * 1024],
        report_progress,
    };
    let meta = tokio::fs::metadata(&src).await?;
    if meta.is_file() {
        if let Some(p) = staging_dst.parent() {
            tokio::fs::create_dir_all(p).await?;
        }
        copy_file_tracked(&src, &staging_dst, &mut tr).await?;
        return Ok(false);
    }
    tokio::fs::create_dir_all(&staging_dst).await?;
    let mut had_skipped = false;
    let mut stack = vec![(src, staging_dst)];
    while let Some((cs, cd)) = stack.pop() {
        if cancel.is_cancelled() {
            return Err(std::io::Error::new(std::io::ErrorKind::Interrupted, "CANCELLED"));
        }
        let mut rd = tokio::fs::read_dir(&cs).await?;
        while let Some(ent) = rd.next_entry().await? {
            if cancel.is_cancelled() {
                return Err(std::io::Error::new(std::io::ErrorKind::Interrupted, "CANCELLED"));
            }
            let name = ent.file_name().to_string_lossy().into_owned();
            if korafs_core::sandbox::is_forbidden_segment(&name)
                || (!allow_hidden && name.starts_with('.'))
            {
                had_skipped = true;
                continue;
            }
            let Ok(ft) = ent.file_type().await else {
                had_skipped = true;
                continue;
            };
            if ft.is_symlink() {
                had_skipped = true;
                continue;
            }
            let from = ent.path();
            let to = cd.join(ent.file_name());
            if ft.is_dir() {
                tokio::fs::create_dir_all(&to).await?;
                stack.push((from, to));
            } else if ft.is_file() {
                copy_file_tracked(&from, &to, &mut tr).await?;
            }
        }
    }
    Ok(had_skipped)
}

pub async fn copy_item(user: AuthUser, State(core): State<CoreState>, Json(req): Json<TransferPayload>) -> Result<Json<serde_json::Value>, AppError> {
    let (_, src_full, src_rel) = core.mounts.resolve_for_user(&req.src_mount, &req.src_path, &user.root_dir, user.readonly, user.can_access_hidden())?;
    let (dst_mount, _, raw_dst_full, dst_rel) = core.mounts.resolve_logical_leaf_for_user(&req.dst_mount, &req.dst_path, &user.root_dir, user.readonly, user.can_access_hidden())?;
    if dst_mount.readonly {
        return Err(AppError::Forbidden("当前账号仅有只读权限".into()));
    }
    if src_rel.is_empty() || dst_rel.is_empty() {
        return Err(AppError::BadRequest("源路径和目标路径不能为空".into()));
    }
    let src_meta = tokio::fs::symlink_metadata(&src_full)
        .await
        .map_err(|_| AppError::NotFound("源文件不存在".into()))?;
    if src_meta.file_type().is_symlink() {
        return Err(AppError::Forbidden("禁止复制软链接".into()));
    }
    if raw_dst_full.starts_with(&src_full) && raw_dst_full != src_full {
        return Err(AppError::BadRequest("不能将文件夹复制到其子目录中".into()));
    }
    let conflict = req.conflict.as_str();
    let raw_dst_meta = tokio::fs::symlink_metadata(&raw_dst_full).await.ok();
    let raw_dst_exists = raw_dst_meta.is_some();
    let (dst_full, overwrote_dst) = if raw_dst_exists {
        if raw_dst_full == src_full {
            (unique_non_conflicting_path(&raw_dst_full, src_meta.is_dir()), false)
        } else {
            match conflict {
                "skip" => return Ok(Json(serde_json::json!({ "ok": true, "mode": "skipped" }))),
                "rename" => (unique_non_conflicting_path(&raw_dst_full, src_meta.is_dir()), false),
                _ => {
                    if raw_dst_meta.is_some_and(|m| m.file_type().is_symlink()) {
                        return Err(AppError::Forbidden("禁止覆盖软链接目标".into()));
                    }
                    (raw_dst_full, true)
                }
            }
        }
    } else {
        (raw_dst_full, false)
    };

    // 秒完成快路径：单文件 <= 16MB 直接原子复制落盘，不弹假进度条
    if src_meta.is_file() && src_meta.len() <= 16 * 1024 * 1024 {
        let staging = dst_full.with_file_name(format!(".korafs_tmp_cp_{}", &uuid::Uuid::new_v4().simple().to_string()[..8]));
        if let Some(p) = staging.parent() {
            tokio::fs::create_dir_all(p).await?;
        }
        if let Err(e) = tokio::fs::copy(&src_full, &staging).await {
            let _ = tokio::fs::remove_file(&staging).await;
            return Err(e.into());
        }
        if let Err(e) = replace_path_safely(&staging, &dst_full).await {
            let _ = tokio::fs::remove_file(&staging).await;
            return Err(e.into());
        }
        invalidate_dir_cache_for(&dst_full);
        core.emit_fs_change(&dst_full);
        if overwrote_dst {
            korafs_core::db::purge_shares_for_canonical_path(&core.db, &core.mounts, &dst_full).await;
            korafs_core::db::purge_thumbs_for_path(&core.db, &core.config.media.thumbs_dir, &dst_full).await;
        }
        return Ok(Json(serde_json::json!({ "ok": true, "mode": "instant" })));
    }

    let name = src_full.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "文件".into());
    let label = format!("正在复制 {name}");
    let task_id = uuid::Uuid::new_v4().to_string();
    let staging = dst_full.with_file_name(format!(".korafs_tmp_cp_{}", &task_id[..8]));
    crate::tasks::create_task_with_id(&core, &task_id, user.user_id, "copy", &format!("{label} (0%)")).await?;

    let cancel = CancellationToken::new();
    core.task_tokens.insert(task_id.clone(), cancel.clone());
    let core_bg = core.clone();
    let allow_hidden = user.can_access_hidden();
    let tid = task_id.clone();

    tokio::spawn(async move {
        let mut guard = crate::tasks::TaskCleanupGuard::new(core_bg.clone(), tid.clone());
        let res = copy_recursive_staged(src_full, staging.clone(), &core_bg.db, &tid, &label, &cancel, allow_hidden, true).await;
        let (st, prog, msg) = match res {
            Ok(_) if !cancel.is_cancelled() => {
                match replace_path_safely(&staging, &dst_full).await {
                    Ok(()) => {
                        invalidate_dir_cache_for(&dst_full);
                        core_bg.emit_fs_change(&dst_full);
                        if overwrote_dst {
                            korafs_core::db::purge_shares_for_canonical_path(&core_bg.db, &core_bg.mounts, &dst_full).await;
                            korafs_core::db::purge_thumbs_for_path(&core_bg.db, &core_bg.config.media.thumbs_dir, &dst_full).await;
                        }
                        ("done", 100, format!("复制完成：{name}"))
                    }
                    Err(_) => {
                        let _ = remove_any(&staging).await;
                        ("failed", 0, format!("复制提交失败：{name}"))
                    }
                }
            }
            _ => {
                let _ = remove_any(&staging).await;
                if cancel.is_cancelled() {
                    ("cancelled", 0, format!("已取消复制并清理临时文件：{name}"))
                } else {
                    ("failed", 0, format!("复制失败：{name}"))
                }
            }
        };
        crate::tasks::update_task(&core_bg.db, &tid, st, prog, &msg).await;
        guard.finish();
    });
    Ok(Json(serde_json::json!({ "task_id": task_id })))
}

pub(crate) fn is_cross_device_err(err: &std::io::Error) -> bool {
    #[cfg(unix)]
    { err.raw_os_error() == Some(18) } // EXDEV
    #[cfg(windows)]
    { err.raw_os_error() == Some(17) } // ERROR_NOT_SAME_DEVICE
    #[cfg(not(any(unix, windows)))]
    { false }
}

pub async fn move_item(user: AuthUser, State(core): State<CoreState>, Json(req): Json<TransferPayload>) -> Result<Json<serde_json::Value>, AppError> {
    let (src_mount, _, src_full, src_rel) = core.mounts.resolve_logical_leaf_for_user(
        &req.src_mount,
        &req.src_path,
        &user.root_dir,
        user.readonly,
        user.can_access_hidden(),
    )?;
    let (dst_mount, _, raw_dst_full, dst_rel) = core.mounts.resolve_logical_leaf_for_user(&req.dst_mount, &req.dst_path, &user.root_dir, user.readonly, user.can_access_hidden())?;
    if src_mount.readonly || dst_mount.readonly {
        return Err(AppError::Forbidden("当前账号仅有只读权限".into()));
    }
    if src_rel.is_empty() || dst_rel.is_empty() {
        return Err(AppError::BadRequest("源路径和目标路径不能为空".into()));
    }
    let src_meta = tokio::fs::symlink_metadata(&src_full)
        .await
        .map_err(|_| AppError::NotFound("源文件不存在或已被移动".into()))?;
    if src_meta.file_type().is_symlink() {
        return Err(AppError::Forbidden("禁止移动软链接".into()));
    }
    if raw_dst_full == src_full {
        return Ok(Json(serde_json::json!({ "ok": true, "mode": "noop" })));
    }
    if raw_dst_full.starts_with(&src_full) {
        return Err(AppError::BadRequest("不能将文件夹移动到自身或其子目录中".into()));
    }
    let conflict = req.conflict.as_str();
    let raw_dst_meta = tokio::fs::symlink_metadata(&raw_dst_full).await.ok();
    let raw_dst_exists = raw_dst_meta.is_some();
    let (dst_full, overwrote_dst) = if raw_dst_exists {
        match conflict {
            "skip" => return Ok(Json(serde_json::json!({ "ok": true, "mode": "skipped" }))),
            "rename" => (unique_non_conflicting_path(&raw_dst_full, src_meta.is_dir()), false),
            _ => {
                if raw_dst_meta.is_some_and(|m| m.file_type().is_symlink()) {
                    return Err(AppError::Forbidden("禁止覆盖软链接目标".into()));
                }
                (raw_dst_full, true)
            }
        }
    } else {
        (raw_dst_full, false)
    };
    if let Some(parent) = dst_full.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    let same_mount = src_mount.name == dst_mount.name && src_mount.path == dst_mount.path;
    if same_mount {
        match replace_path_safely(&src_full, &dst_full).await {
            Ok(()) => {
                invalidate_dir_cache_for(&src_full);
                invalidate_dir_cache_for(&dst_full);
                core.emit_fs_change(&src_full);
                core.emit_fs_change(&dst_full);
                let final_name = dst_full.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
                let bg_db = core.db.clone();
                let bg_mounts = core.mounts.clone();
                let bg_thumbs = core.config.media.thumbs_dir.clone();
                tokio::spawn(async move {
                    korafs_core::db::purge_shares_for_canonical_path(&bg_db, &bg_mounts, &src_full).await;
                    if overwrote_dst {
                        korafs_core::db::purge_shares_for_canonical_path(&bg_db, &bg_mounts, &dst_full).await;
                        korafs_core::db::purge_thumbs_for_path(&bg_db, &bg_thumbs, &dst_full).await;
                    }
                    korafs_core::db::purge_thumbs_for_path(&bg_db, &bg_thumbs, &src_full).await;
                });
                return Ok(Json(serde_json::json!({ "ok": true, "mode": "atomic_rename", "name": final_name })));
            }
            Err(e) if !is_cross_device_err(&e) => {
                return Err(e.into());
            }
            Err(_) => {}
        }
    }
    let name = src_full.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "文件".into());
    let label = format!("正在移动 {name}");
    let task_id = uuid::Uuid::new_v4().to_string();
    let staging = dst_full.with_file_name(format!(".korafs_tmp_mv_{}", &task_id[..8]));
    crate::tasks::create_task_with_id(&core, &task_id, user.user_id, "move", &format!("{label} (0%)")).await?;

    let cancel = CancellationToken::new();
    core.task_tokens.insert(task_id.clone(), cancel.clone());
    let core_bg = core.clone();
    let tid = task_id.clone();
    let allow_hidden = user.can_access_hidden();

    tokio::spawn(async move {
        let mut guard = crate::tasks::TaskCleanupGuard::new(core_bg.clone(), tid.clone());
        let res = copy_recursive_staged(src_full.clone(), staging.clone(), &core_bg.db, &tid, &label, &cancel, allow_hidden, true).await;
        let (st, prog, msg) = match res {
            Ok(true) => {
                let _ = remove_any(&staging).await;
                ("failed", 0, format!("跨分区移动已中止：{name} 含软链接、隐藏或受保护项目"))
            }
            Ok(false) if !cancel.is_cancelled() => {
                match replace_path_safely(&staging, &dst_full).await {
                    Ok(()) => {
                        let rm_err = remove_any(&src_full).await.err();
                        invalidate_dir_cache_for(&src_full);
                        invalidate_dir_cache_for(&dst_full);
                        core_bg.emit_fs_change(&src_full);
                        core_bg.emit_fs_change(&dst_full);
                        korafs_core::db::purge_shares_for_canonical_path(&core_bg.db, &core_bg.mounts, &src_full).await;
                        if overwrote_dst {
                            korafs_core::db::purge_shares_for_canonical_path(&core_bg.db, &core_bg.mounts, &dst_full).await;
                            korafs_core::db::purge_thumbs_for_path(&core_bg.db, &core_bg.config.media.thumbs_dir, &dst_full).await;
                        }
                        korafs_core::db::purge_thumbs_for_path(&core_bg.db, &core_bg.config.media.thumbs_dir, &src_full).await;
                        if let Some(e) = rm_err {
                            tracing::warn!(path = %src_full.display(), error = %e, "Cross-mount move failed to delete source");
                            ("failed", 0, format!("已复制到目标但删除源文件失败：{name}"))
                        } else {
                            ("done", 100, format!("移动完成：{name}"))
                        }
                    }
                    Err(_) => {
                        let _ = remove_any(&staging).await;
                        ("failed", 0, format!("移动提交失败：{name}"))
                    }
                }
            }
            _ => {
                let _ = remove_any(&staging).await;
                if cancel.is_cancelled() {
                    ("cancelled", 0, format!("已取消移动，原文件完好无损：{name}"))
                } else {
                    ("failed", 0, format!("移动失败：{name}"))
                }
            }
        };
        crate::tasks::update_task(&core_bg.db, &tid, st, prog, &msg).await;
        guard.finish();
    });
    Ok(Json(serde_json::json!({ "task_id": task_id, "mode": "cross_mount_async" })))
}

pub async fn transfer_batch(
    user: AuthUser,
    State(core): State<CoreState>,
    Json(req): Json<BatchTransferPayload>,
) -> Result<Json<serde_json::Value>, AppError> {
    if req.items.is_empty() {
        return Ok(Json(serde_json::json!({ "ok": true })));
    }
    if req.items.len() > 5000 {
        return Err(AppError::BadRequest("单次批量传输数量超出上限（5000）".into()));
    }
    let is_copy = match req.mode.as_str() {
        "copy" => true,
        "move" => false,
        _ => return Err(AppError::BadRequest("无效的操作模式，仅支持 copy 或 move".into())),
    };
    let kind = if is_copy { "copy" } else { "move" };
    let verb = if is_copy { "复制" } else { "移动" };

    let mut resolved = Vec::with_capacity(req.items.len());
    let mut same_mount = false;
    let mut seen_mount = false;
    for item in &req.items {
        let (src_mount, _, src_full, src_rel) = core.mounts.resolve_logical_leaf_for_user(
            &req.src_mount,
            &item.src_path,
            &user.root_dir,
            user.readonly,
            user.can_access_hidden(),
        )?;
        if tokio::fs::symlink_metadata(&src_full)
            .await
            .is_ok_and(|md| md.file_type().is_symlink())
        {
            return Err(AppError::Forbidden(format!("禁止{verb}软链接")));
        }
        let (dst_mount, _, dst_full, dst_rel) = core.mounts.resolve_logical_leaf_for_user(&req.dst_mount, &item.dst_path, &user.root_dir, user.readonly, user.can_access_hidden())?;
        if dst_mount.readonly || (!is_copy && src_mount.readonly) {
            return Err(AppError::Forbidden("当前账号仅有只读权限".into()));
        }
        if src_rel.is_empty() || dst_rel.is_empty() {
            return Err(AppError::BadRequest("源路径和目标路径不能为空".into()));
        }
        if dst_full.starts_with(&src_full) && dst_full != src_full {
            return Err(AppError::BadRequest(format!("不能将文件夹{verb}到其子目录中")));
        }
        if !seen_mount {
            seen_mount = true;
            same_mount = src_mount.name == dst_mount.name && src_mount.path == dst_mount.path;
        }
        if !is_copy && dst_full == src_full {
            continue;
        }
        resolved.push((src_full, dst_full));
    }

    let total = resolved.len();
    if total == 0 {
        return Ok(Json(serde_json::json!({ "ok": true, "mode": "noop" })));
    }

    // 秒完成快路径：同盘批量移动 <= 32 项直接原子 rename 完成，不弹多余进度条
    if !is_copy && same_mount && total <= 32 {
        let mut remaining = Vec::new();
        let mut moved_cleanup: Vec<(PathBuf, PathBuf, bool)> = Vec::new();
        let mut fallback_to_async = false;
        let mut fast_err: Option<AppError> = None;
        for (src_full, raw_dst_full) in resolved {
            if fallback_to_async {
                remaining.push((src_full, raw_dst_full));
                continue;
            }
            let raw_meta = tokio::fs::symlink_metadata(&raw_dst_full).await.ok();
            let (dst_full, overwrote_dst) = if let Some(dm) = raw_meta {
                match req.conflict.as_str() {
                    "skip" => continue,
                    "rename" => (unique_non_conflicting_path(&raw_dst_full, tokio::fs::symlink_metadata(&src_full).await.is_ok_and(|m| m.is_dir())), false),
                    _ => {
                        if dm.file_type().is_symlink() {
                            fast_err = Some(AppError::Forbidden("禁止覆盖软链接目标".into()));
                            break;
                        }
                        (raw_dst_full, true)
                    }
                }
            } else {
                (raw_dst_full, false)
            };
            if let Some(p) = dst_full.parent() {
                let _ = tokio::fs::create_dir_all(p).await;
            }
            match replace_path_safely(&src_full, &dst_full).await {
                Ok(()) => {
                    invalidate_dir_cache_for(&src_full);
                    invalidate_dir_cache_for(&dst_full);
                    core.emit_fs_change(&src_full);
                    core.emit_fs_change(&dst_full);
                    moved_cleanup.push((src_full, dst_full, overwrote_dst));
                }
                Err(e) if is_cross_device_err(&e) => {
                    fallback_to_async = true;
                    remaining.push((src_full, dst_full));
                }
                Err(e) => {
                    fast_err = Some(e.into());
                    break;
                }
            }
        }
        if !moved_cleanup.is_empty() {
            let bg_db = core.db.clone();
            let bg_mounts = core.mounts.clone();
            let bg_thumbs = core.config.media.thumbs_dir.clone();
            tokio::spawn(async move {
                for (sf, df, overwrote) in moved_cleanup {
                    korafs_core::db::purge_shares_for_canonical_path(&bg_db, &bg_mounts, &sf).await;
                    korafs_core::db::purge_thumbs_for_path(&bg_db, &bg_thumbs, &sf).await;
                    if overwrote {
                        korafs_core::db::purge_shares_for_canonical_path(&bg_db, &bg_mounts, &df).await;
                        korafs_core::db::purge_thumbs_for_path(&bg_db, &bg_thumbs, &df).await;
                    }
                }
            });
        }
        if let Some(err) = fast_err {
            return Err(err);
        }
        if remaining.is_empty() {
            return Ok(Json(serde_json::json!({ "ok": true, "mode": "instant" })));
        }
        resolved = remaining;
    }

    let total = resolved.len();
    let label = format!("正在{verb} {total} 项");
    let task_id = crate::tasks::create_task(&core, user.user_id, kind, &format!("{label} (0%)")).await?;

    let cancel = CancellationToken::new();
    core.task_tokens.insert(task_id.clone(), cancel.clone());
    let core_bg = core.clone();
    let tid = task_id.clone();
    let conflict = req.conflict.clone();
    let allow_hidden = user.can_access_hidden();

    tokio::spawn(async move {
        let mut guard = crate::tasks::TaskCleanupGuard::new(core_bg.clone(), tid.clone());
        let mut done_count = 0usize;
        let mut failed_count = 0usize;
        let mut last_progress_flush = std::time::Instant::now() - std::time::Duration::from_secs(2);
        let mut pending_cleanups: Vec<(PathBuf, PathBuf, bool)> = Vec::new();
        for (idx, (src_full, raw_dst_full)) in resolved.into_iter().enumerate() {
            if cancel.is_cancelled() {
                break;
            }
            let src_is_dir = tokio::fs::symlink_metadata(&src_full).await.is_ok_and(|m| m.is_dir());
            let raw_meta = tokio::fs::symlink_metadata(&raw_dst_full).await.ok();
            let (dst_full, overwrote_dst) = if let Some(dm) = raw_meta {
                if is_copy && raw_dst_full == src_full {
                    (unique_non_conflicting_path(&raw_dst_full, src_is_dir), false)
                } else {
                    match conflict.as_str() {
                        "skip" => {
                            done_count += 1;
                            if last_progress_flush.elapsed().as_millis() >= 350 || idx + 1 == total {
                                last_progress_flush = std::time::Instant::now();
                                let pct = (((idx + 1) * 100) / total).min(99) as i64;
                                crate::tasks::update_task(&core_bg.db, &tid, "running", pct, &format!("{label} ({pct}%)")).await;
                            }
                            continue;
                        }
                        "rename" => (unique_non_conflicting_path(&raw_dst_full, src_is_dir), false),
                        _ => {
                            if dm.file_type().is_symlink() {
                                failed_count += 1;
                                continue;
                            }
                            (raw_dst_full, true)
                        }
                    }
                }
            } else {
                (raw_dst_full, false)
            };

            if let Some(parent) = dst_full.parent() {
                let _ = tokio::fs::create_dir_all(parent).await;
            }

            let mut need_copy_fallback = is_copy || !same_mount;
            let mut step_ok = false;
            if !need_copy_fallback {
                match replace_path_safely(&src_full, &dst_full).await {
                    Ok(()) => {
                        invalidate_dir_cache_for(&src_full);
                        invalidate_dir_cache_for(&dst_full);
                        core_bg.emit_fs_change(&src_full);
                        core_bg.emit_fs_change(&dst_full);
                        pending_cleanups.push((src_full.clone(), dst_full.clone(), overwrote_dst));
                        step_ok = true;
                    }
                    Err(e) if is_cross_device_err(&e) => {
                        need_copy_fallback = true;
                    }
                    Err(_) => {
                        step_ok = false;
                    }
                }
            }
            if need_copy_fallback {
                let staging = dst_full.with_file_name(format!(".korafs_tmp_bt_{}_{}", &tid[..8], idx));
                step_ok = match copy_recursive_staged(src_full.clone(), staging.clone(), &core_bg.db, &tid, &label, &cancel, allow_hidden, false).await {
                    Ok(had_skipped) if (!is_copy && had_skipped) => {
                        let _ = remove_any(&staging).await;
                        false
                    }
                    Ok(_) if !cancel.is_cancelled() && replace_path_safely(&staging, &dst_full).await.is_ok() => {
                        invalidate_dir_cache_for(&dst_full);
                        core_bg.emit_fs_change(&dst_full);
                        if !is_copy {
                            let rm_ok = match remove_any(&src_full).await {
                                Ok(()) => true,
                                Err(e) => {
                                    tracing::warn!(path = %src_full.display(), error = %e, "Cross-mount batch move failed to delete source");
                                    false
                                }
                            };
                            invalidate_dir_cache_for(&src_full);
                            core_bg.emit_fs_change(&src_full);
                            pending_cleanups.push((src_full.clone(), dst_full.clone(), overwrote_dst));
                            rm_ok
                        } else {
                            if overwrote_dst {
                                pending_cleanups.push((dst_full.clone(), dst_full.clone(), false));
                            }
                            true
                        }
                    }
                    _ => {
                        let _ = remove_any(&staging).await;
                        false
                    }
                };
            }

            if step_ok {
                done_count += 1;
            } else {
                failed_count += 1;
            }
            if last_progress_flush.elapsed().as_millis() >= 350 || idx + 1 == total {
                last_progress_flush = std::time::Instant::now();
                let pct = (((idx + 1) * 100) / total).min(99) as i64;
                crate::tasks::update_task(&core_bg.db, &tid, "running", pct, &format!("{label} ({pct}%)")).await;
            }
        }
        if !pending_cleanups.is_empty() {
            let bg_db = core_bg.db.clone();
            let bg_mounts = core_bg.mounts.clone();
            let bg_thumbs = core_bg.config.media.thumbs_dir.clone();
            tokio::spawn(async move {
                for (sf, df, overwrote) in pending_cleanups {
                    korafs_core::db::purge_shares_for_canonical_path(&bg_db, &bg_mounts, &sf).await;
                    korafs_core::db::purge_thumbs_for_path(&bg_db, &bg_thumbs, &sf).await;
                    if overwrote {
                        korafs_core::db::purge_shares_for_canonical_path(&bg_db, &bg_mounts, &df).await;
                        korafs_core::db::purge_thumbs_for_path(&bg_db, &bg_thumbs, &df).await;
                    }
                }
            });
        }

        let (st, prog, msg) = if cancel.is_cancelled() {
            ("cancelled", 0, format!("已取消{verb}（已完成 {done_count}/{total}）"))
        } else if failed_count > 0 && done_count == 0 {
            ("failed", 0, format!("{verb}失败"))
        } else if failed_count > 0 {
            ("failed", ((done_count * 100) / total.max(1)) as i64, format!("部分{verb}失败：完成 {done_count}/{total}，失败 {failed_count} 项"))
        } else {
            ("done", 100, format!("{verb}完成：{total} 项"))
        };
        crate::tasks::update_task(&core_bg.db, &tid, st, prog, &msg).await;
        guard.finish();
    });

    Ok(Json(serde_json::json!({ "ok": true, "task_id": task_id, "mode": "batch_async" })))
}

