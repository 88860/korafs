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
    if !dst.exists() {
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
        if !candidate.exists() {
            return candidate;
        }
    }
    parent.join(format!("{} ({}){}", stem, chrono::Utc::now().timestamp(), ext))
}


async fn remove_any(p: &Path) -> std::io::Result<()> {
    let meta = tokio::fs::symlink_metadata(p).await?;
    if meta.is_dir() && !meta.file_type().is_symlink() {
        tokio::fs::remove_dir_all(p).await
    } else {
        tokio::fs::remove_file(p).await
    }
}

/// 零数据丢失原子覆盖提交：文件对文件直接 POSIX rename 覆盖；涉及目录或异构类型时先将旧目标移至同目录备份槽，
/// 仅在新目标 rename 成功后清除备份，若 rename 失败（含 EXDEV/权限错误）则自动回滚恢复旧目标。
async fn replace_path_safely(src: &Path, dst: &Path) -> std::io::Result<()> {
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

    let trash_tag = uuid::Uuid::new_v4().simple().to_string();
    let trash_dir = mount.path.join(format!(".korafs_trash_{}", &trash_tag[..8]));
    let has_non_symlink = validated.iter().any(|(_, _, is_sym)| !*is_sym);
    let trash_ready = has_non_symlink && tokio::fs::create_dir_all(&trash_dir).await.is_ok();

    let mut deleted: Vec<(PathBuf, String)> = Vec::new();
    let mut staged_in_trash = false;
    let mut failures: Vec<(String, std::io::Error)> = Vec::new();

    for (idx, (orig, clean_rel, is_symlink)) in validated.into_iter().enumerate() {
        let item_name = orig
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| clean_rel.clone());
        let mut removed = false;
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
            invalidate_dir_cache_for(&orig);
            core.emit_fs_change(&orig);
            deleted.push((orig, clean_rel));
        } else if let Some(err) = last_err {
            failures.push((item_name, err));
        }
    }

    if !staged_in_trash && trash_ready {
        let _ = tokio::fs::remove_dir_all(&trash_dir).await;
    }

    let total_count = deleted.len();
    let mut returned_task_id: Option<String> = None;
    if total_count > 0 {
        let entries_to_purge: Vec<(PathBuf, bool)> = if staged_in_trash {
            let td = trash_dir.clone();
            tokio::task::spawn_blocking(move || collect_entries_bottom_up(&td))
                .await
                .unwrap_or_default()
        } else {
            Vec::new()
        };

        let track_progress = entries_to_purge.len() > 32;
        let single_name = if total_count == 1 {
            deleted[0].0.file_name().map(|n| n.to_string_lossy().into_owned())
        } else {
            None
        };
        let label_target = single_name.unwrap_or_else(|| format!("{total_count} 项"));

        let bg_task_id = if track_progress {
            let tid = uuid::Uuid::new_v4().to_string();
            let now = chrono::Utc::now().timestamp();
            let msg = format!("正在删除 {} (0/{})", label_target, entries_to_purge.len());
            let _ = sqlx::query(
                "INSERT INTO tasks (id, user_id, kind, status, progress, message, created_at, updated_at) VALUES (?1, ?2, 'delete', 'running', 0, ?3, ?4, ?4)",
            )
            .bind(&tid)
            .bind(user.user_id)
            .bind(&msg)
            .bind(now)
            .execute(&core.db)
            .await;
            let cancel = CancellationToken::new();
            core.task_tokens.insert(tid.clone(), cancel.clone());
            returned_task_id = Some(tid.clone());
            Some((tid, cancel))
        } else {
            None
        };

        let core_bg = core.clone();
        let del_mount = mount.name.clone();
        let del_user_root = user.root_dir.clone();

        tokio::spawn(async move {
            if staged_in_trash {
                if let Some((tid, cancel)) = bg_task_id {
                    let total_e = entries_to_purge.len().max(1);
                    let mut done_e: usize = 0;
                    let mut last_flush = std::time::Instant::now() - std::time::Duration::from_secs(2);
                    for (entry_path, is_dir) in entries_to_purge {
                        if cancel.is_cancelled() {
                            break;
                        }
                        if is_dir {
                            let _ = tokio::fs::remove_dir(&entry_path).await;
                        } else {
                            let _ = tokio::fs::remove_file(&entry_path).await;
                        }
                        done_e += 1;
                        if last_flush.elapsed().as_millis() >= 350 {
                            last_flush = std::time::Instant::now();
                            let pct = ((done_e as u128 * 100 / total_e as u128) as i64).clamp(0, 99);
                            let _ = sqlx::query(
                                "UPDATE tasks SET status='running', progress=?1, message=?2, updated_at=?3 WHERE id=?4 AND status='running'",
                            )
                            .bind(pct)
                            .bind(format!("正在删除 {label_target} ({done_e}/{total_e})"))
                            .bind(chrono::Utc::now().timestamp())
                            .bind(&tid)
                            .execute(&core_bg.db)
                            .await;
                        }
                    }
                    // 兜底确保暂存目录彻底清除
                    let _ = tokio::fs::remove_dir_all(&trash_dir).await;
                    let (final_st, final_prog, final_msg) = if cancel.is_cancelled() {
                        ("cancelled", 0, format!("已取消删除任务：{label_target}"))
                    } else {
                        ("done", 100, format!("已删除 {label_target}"))
                    };
                    let _ = sqlx::query(
                        "UPDATE tasks SET status=?1, progress=?2, message=?3, updated_at=?4 WHERE id=?5 AND status='running'",
                    )
                    .bind(final_st)
                    .bind(final_prog)
                    .bind(final_msg)
                    .bind(chrono::Utc::now().timestamp())
                    .bind(&tid)
                    .execute(&core_bg.db)
                    .await;
                    core_bg.task_tokens.remove(&tid);
                } else if let Err(e) = tokio::fs::remove_dir_all(&trash_dir).await {
                    tracing::warn!(path = %trash_dir.display(), error = %e, "Failed to purge staged trash directory");
                }
            }
            for (orig, rel) in deleted {
                invalidate_dir_cache_for(&orig);
                core_bg.emit_fs_change(&orig);
                crate::stream::purge_shares_for_path(&core_bg.db, &del_mount, &rel, &del_user_root).await;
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
    let Ok(meta) = tokio::fs::symlink_metadata(src).await else { return 0 };
    if meta.file_type().is_symlink() {
        return 0;
    }
    if meta.is_file() {
        return meta.len();
    }
    let mut total = 0u64;
    let mut stack = vec![src.to_path_buf()];
    while let Some(dir) = stack.pop() {
        if let Ok(mut rd) = tokio::fs::read_dir(&dir).await {
            while let Ok(Some(ent)) = rd.next_entry().await {
                let name = ent.file_name().to_string_lossy().into_owned();
                if korafs_core::sandbox::is_forbidden_segment(&name)
                    || (!allow_hidden && name.starts_with('.'))
                {
                    continue;
                }
                let Ok(ft) = ent.file_type().await else { continue };
                if ft.is_symlink() {
                    continue;
                }
                if let Ok(m) = ent.metadata().await {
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
}

struct CopyTracker<'a> {
    done: u64,
    total: u64,
    db: &'a sqlx::SqlitePool,
    tid: &'a str,
    label: &'a str,
    cancel: &'a CancellationToken,
    last_flush: std::time::Instant,
}

async fn copy_file_tracked(
    from: &Path,
    to: &Path,
    tr: &mut CopyTracker<'_>,
) -> std::io::Result<()> {
    let mut src = tokio::fs::File::open(from).await?;
    let mut dst = tokio::fs::File::create(to).await?;
    let mut buf = vec![0u8; 1024 * 1024];
    loop {
        if tr.cancel.is_cancelled() {
            return Err(std::io::Error::new(std::io::ErrorKind::Interrupted, "CANCELLED"));
        }
        let n = src.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        dst.write_all(&buf[..n]).await?;
        tr.done = tr.done.saturating_add(n as u64);
        if tr.total > 0 && tr.last_flush.elapsed().as_millis() >= 350 {
            tr.last_flush = std::time::Instant::now();
            let pct = ((tr.done as u128 * 100 / tr.total as u128) as i64).clamp(0, 99);
            let _ = sqlx::query("UPDATE tasks SET status='running', progress=?1, message=?2, updated_at=?3 WHERE id=?4")
                .bind(pct)
                .bind(format!("{} ({}%)", tr.label, pct))
                .bind(chrono::Utc::now().timestamp())
                .bind(tr.tid)
                .execute(tr.db)
                .await;
        }
    }
    dst.flush().await?;
    Ok(())
}

async fn copy_recursive_staged(
    src: PathBuf,
    staging_dst: PathBuf,
    db: &sqlx::SqlitePool,
    tid: &str,
    label: &str,
    cancel: &CancellationToken,
    allow_hidden: bool,
) -> std::io::Result<()> {
    let mut tr = CopyTracker {
        done: 0,
        total: calc_total_bytes(&src, allow_hidden).await,
        db,
        tid,
        label,
        cancel,
        last_flush: std::time::Instant::now() - std::time::Duration::from_secs(2),
    };
    let meta = tokio::fs::metadata(&src).await?;
    if meta.is_file() {
        if let Some(p) = staging_dst.parent() {
            tokio::fs::create_dir_all(p).await?;
        }
        copy_file_tracked(&src, &staging_dst, &mut tr).await?;
        return Ok(());
    }
    tokio::fs::create_dir_all(&staging_dst).await?;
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
                continue;
            }
            let Ok(ft) = ent.file_type().await else { continue };
            if ft.is_symlink() {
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
    Ok(())
}

pub async fn copy_item(user: AuthUser, State(core): State<CoreState>, Json(req): Json<TransferPayload>) -> Result<Json<serde_json::Value>, AppError> {
    let (_, src_full, src_rel) = core.mounts.resolve_for_user(&req.src_mount, &req.src_path, &user.root_dir, user.readonly, user.can_access_hidden())?;
    let (dst_mount, raw_dst_full, dst_rel) = core.mounts.resolve_for_user(&req.dst_mount, &req.dst_path, &user.root_dir, user.readonly, user.can_access_hidden())?;
    if dst_mount.readonly {
        return Err(AppError::Forbidden("当前账号仅有只读权限".into()));
    }
    if src_rel.is_empty() || dst_rel.is_empty() {
        return Err(AppError::BadRequest("源路径和目标路径不能为空".into()));
    }
    if !src_full.exists() {
        return Err(AppError::NotFound("源文件不存在".into()));
    }
    if raw_dst_full.starts_with(&src_full) && raw_dst_full != src_full {
        return Err(AppError::BadRequest("不能将文件夹复制到其子目录中".into()));
    }
    let conflict = req.conflict.as_str();
    let raw_dst_exists = tokio::fs::symlink_metadata(&raw_dst_full).await.is_ok();
    let (dst_full, overwrote_dst) = if raw_dst_exists {
        if raw_dst_full == src_full {
            (unique_non_conflicting_path(&raw_dst_full, src_full.is_dir()), false)
        } else {
            match conflict {
                "skip" => return Ok(Json(serde_json::json!({ "ok": true, "mode": "skipped" }))),
                "rename" => (unique_non_conflicting_path(&raw_dst_full, src_full.is_dir()), false),
                _ => (raw_dst_full, true),
            }
        }
    } else {
        (raw_dst_full, false)
    };

    // 秒完成快路径：单文件 <= 16MB 直接原子复制落盘，不弹假进度条
    if let Ok(meta) = tokio::fs::symlink_metadata(&src_full).await
        && meta.is_file()
        && meta.len() <= 16 * 1024 * 1024
    {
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
            crate::stream::purge_shares_for_path(&core.db, &dst_mount.name, &dst_rel, &user.root_dir).await;
            korafs_core::db::purge_thumbs_for_path(&core.db, &core.config.media.thumbs_dir, &dst_full).await;
        }
        return Ok(Json(serde_json::json!({ "ok": true, "mode": "instant" })));
    }

    let name = src_full.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "文件".into());
    let label = format!("正在复制 {name}");
    let task_id = uuid::Uuid::new_v4().to_string();
    let staging = dst_full.with_file_name(format!(".korafs_tmp_cp_{}", &task_id[..8]));
    let now = chrono::Utc::now().timestamp();
    sqlx::query("INSERT INTO tasks (id, user_id, kind, status, progress, message, created_at, updated_at) VALUES (?1, ?2, 'copy', 'running', 0, ?3, ?4, ?4)")
        .bind(&task_id)
        .bind(user.user_id)
        .bind(format!("{label} (0%)"))
        .bind(now)
        .execute(&core.db)
        .await?;

    let cancel = CancellationToken::new();
    core.task_tokens.insert(task_id.clone(), cancel.clone());
    let core_bg = core.clone();
    let cp_dst_mount = dst_mount.name.clone();
    let cp_user_root = user.root_dir.clone();
    let allow_hidden = user.can_access_hidden();
    let tid = task_id.clone();

    tokio::spawn(async move {
        let res = copy_recursive_staged(src_full, staging.clone(), &core_bg.db, &tid, &label, &cancel, allow_hidden).await;
        let (st, prog, msg) = match res {
            Ok(()) if !cancel.is_cancelled() => {
                match replace_path_safely(&staging, &dst_full).await {
                    Ok(()) => {
                        invalidate_dir_cache_for(&dst_full);
                        core_bg.emit_fs_change(&dst_full);
                        if overwrote_dst {
                            crate::stream::purge_shares_for_path(&core_bg.db, &cp_dst_mount, &dst_rel, &cp_user_root).await;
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
        let _ = sqlx::query("UPDATE tasks SET status=?1, progress=?2, message=?3, updated_at=?4 WHERE id=?5 AND status='running'")
            .bind(st)
            .bind(prog)
            .bind(msg)
            .bind(chrono::Utc::now().timestamp())
            .bind(&tid)
            .execute(&core_bg.db)
            .await;
        core_bg.task_tokens.remove(&tid);
    });
    Ok(Json(serde_json::json!({ "task_id": task_id })))
}

fn is_cross_device_err(err: &std::io::Error) -> bool {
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
    let (dst_mount, raw_dst_full, dst_rel) = core.mounts.resolve_for_user(&req.dst_mount, &req.dst_path, &user.root_dir, user.readonly, user.can_access_hidden())?;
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
    let raw_dst_exists = tokio::fs::symlink_metadata(&raw_dst_full).await.is_ok();
    let (dst_full, overwrote_dst) = if raw_dst_exists {
        match conflict {
            "skip" => return Ok(Json(serde_json::json!({ "ok": true, "mode": "skipped" }))),
            "rename" => (unique_non_conflicting_path(&raw_dst_full, src_meta.is_dir()), false),
            _ => (raw_dst_full, true),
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
                let bg_thumbs = core.config.media.thumbs_dir.clone();
                let bg_src_mount = src_mount.name.clone();
                let bg_dst_mount = dst_mount.name.clone();
                let bg_user_root = user.root_dir.clone();
                tokio::spawn(async move {
                    crate::stream::purge_shares_for_path(&bg_db, &bg_src_mount, &src_rel, &bg_user_root).await;
                    if overwrote_dst {
                        crate::stream::purge_shares_for_path(&bg_db, &bg_dst_mount, &dst_rel, &bg_user_root).await;
                        korafs_core::db::purge_thumbs_for_path(&bg_db, &bg_thumbs, &dst_full).await;
                    }
                    korafs_core::db::purge_thumbs_for_path(&bg_db, &bg_thumbs, &src_full).await;
                });
                return Ok(Json(serde_json::json!({ "ok": true, "mode": "atomic_rename", "name": final_name })));
            }
            Err(e) if !is_cross_device_err(&e) => {
                return Err(e.into());
            }
            Err(_) => {
                // 仅当同一挂载点下存在跨分区/跨子挂载(EXDEV)时才回退为流式复制+删除（旧目标未被破坏）
            }
        }
    }
    let name = src_full.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "文件".into());
    let label = format!("正在移动 {name}");
    let task_id = uuid::Uuid::new_v4().to_string();
    let staging = dst_full.with_file_name(format!(".korafs_tmp_mv_{}", &task_id[..8]));
    let now = chrono::Utc::now().timestamp();
    sqlx::query("INSERT INTO tasks (id, user_id, kind, status, progress, message, created_at, updated_at) VALUES (?1, ?2, 'move', 'running', 0, ?3, ?4, ?4)")
        .bind(&task_id)
        .bind(user.user_id)
        .bind(format!("{label} (0%)"))
        .bind(now)
        .execute(&core.db)
        .await?;

    let cancel = CancellationToken::new();
    core.task_tokens.insert(task_id.clone(), cancel.clone());
    let core_bg = core.clone();
    let tid = task_id.clone();
    let mv_src_mount = src_mount.name.clone();
    let mv_dst_mount = dst_mount.name.clone();
    let mv_user_root = user.root_dir.clone();
    let allow_hidden = user.can_access_hidden();

    tokio::spawn(async move {
        let res = copy_recursive_staged(src_full.clone(), staging.clone(), &core_bg.db, &tid, &label, &cancel, allow_hidden).await;
        let (st, prog, msg) = match res {
            Ok(()) if !cancel.is_cancelled() => {
                match replace_path_safely(&staging, &dst_full).await {
                    Ok(()) => {
                        let _ = remove_any(&src_full).await;
                        invalidate_dir_cache_for(&src_full);
                        invalidate_dir_cache_for(&dst_full);
                        core_bg.emit_fs_change(&src_full);
                        core_bg.emit_fs_change(&dst_full);
                        crate::stream::purge_shares_for_path(&core_bg.db, &mv_src_mount, &src_rel, &mv_user_root).await;
                        if overwrote_dst {
                            crate::stream::purge_shares_for_path(&core_bg.db, &mv_dst_mount, &dst_rel, &mv_user_root).await;
                            korafs_core::db::purge_thumbs_for_path(&core_bg.db, &core_bg.config.media.thumbs_dir, &dst_full).await;
                        }
                        korafs_core::db::purge_thumbs_for_path(&core_bg.db, &core_bg.config.media.thumbs_dir, &src_full).await;
                        ("done", 100, format!("移动完成：{name}"))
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
        let _ = sqlx::query("UPDATE tasks SET status=?1, progress=?2, message=?3, updated_at=?4 WHERE id=?5 AND status='running'")
            .bind(st)
            .bind(prog)
            .bind(msg)
            .bind(chrono::Utc::now().timestamp())
            .bind(&tid)
            .execute(&core_bg.db)
            .await;
        core_bg.task_tokens.remove(&tid);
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
    let is_copy = req.mode == "copy";
    let kind = if is_copy { "copy" } else { "move" };
    let verb = if is_copy { "复制" } else { "移动" };

    let mut resolved = Vec::with_capacity(req.items.len());
    let mut canonical_src_mount = String::new();
    let mut canonical_dst_mount = String::new();
    let mut same_mount = false;
    for item in &req.items {
        let (src_mount, src_full, src_rel) = if is_copy {
            core.mounts.resolve_for_user(&req.src_mount, &item.src_path, &user.root_dir, user.readonly, user.can_access_hidden())?
        } else {
            let (m, _, logical, rel) = core.mounts.resolve_logical_leaf_for_user(
                &req.src_mount,
                &item.src_path,
                &user.root_dir,
                user.readonly,
                user.can_access_hidden(),
            )?;
            if tokio::fs::symlink_metadata(&logical)
                .await
                .map(|md| md.file_type().is_symlink())
                .unwrap_or(false)
            {
                return Err(AppError::Forbidden("禁止移动软链接".into()));
            }
            (m, logical, rel)
        };
        let (dst_mount, dst_full, dst_rel) = core.mounts.resolve_for_user(&req.dst_mount, &item.dst_path, &user.root_dir, user.readonly, user.can_access_hidden())?;
        if dst_mount.readonly || (!is_copy && src_mount.readonly) {
            return Err(AppError::Forbidden("当前账号仅有只读权限".into()));
        }
        if src_rel.is_empty() || dst_rel.is_empty() {
            return Err(AppError::BadRequest("源路径和目标路径不能为空".into()));
        }
        if dst_full.starts_with(&src_full) && dst_full != src_full {
            return Err(AppError::BadRequest(format!("不能将文件夹{verb}到其子目录中")));
        }
        if canonical_src_mount.is_empty() {
            canonical_src_mount = src_mount.name.clone();
            canonical_dst_mount = dst_mount.name.clone();
            same_mount = src_mount.name == dst_mount.name && src_mount.path == dst_mount.path;
        }
        if !is_copy && dst_full == src_full {
            continue;
        }
        resolved.push((src_full, src_rel, dst_full, dst_rel));
    }

    let total = resolved.len();
    if total == 0 {
        return Ok(Json(serde_json::json!({ "ok": true, "mode": "noop" })));
    }

    // 秒完成快路径：同盘批量移动 <= 32 项直接原子 rename 完成，不弹多余进度条
    if !is_copy && same_mount && total <= 32 {
        let mut remaining = Vec::new();
        let mut moved_cleanup: Vec<(PathBuf, String, PathBuf, String, bool)> = Vec::new();
        let mut fallback_to_async = false;
        for (src_full, src_rel, raw_dst_full, dst_rel) in resolved {
            if fallback_to_async {
                remaining.push((src_full, src_rel, raw_dst_full, dst_rel));
                continue;
            }
            let raw_exists = tokio::fs::symlink_metadata(&raw_dst_full).await.is_ok();
            let (dst_full, overwrote_dst) = if raw_exists {
                match req.conflict.as_str() {
                    "skip" => continue,
                    "rename" => (unique_non_conflicting_path(&raw_dst_full, src_full.is_dir()), false),
                    _ => (raw_dst_full, true),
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
                    moved_cleanup.push((src_full, src_rel, dst_full, dst_rel, overwrote_dst));
                }
                Err(e) if is_cross_device_err(&e) => {
                    fallback_to_async = true;
                    remaining.push((src_full, src_rel, dst_full, dst_rel));
                }
                Err(e) => {
                    return Err(e.into());
                }
            }
        }
        if !moved_cleanup.is_empty() {
            let bg_db = core.db.clone();
            let bg_thumbs = core.config.media.thumbs_dir.clone();
            let bg_src_mount = canonical_src_mount.clone();
            let bg_dst_mount = canonical_dst_mount.clone();
            let bg_user_root = user.root_dir.clone();
            tokio::spawn(async move {
                for (sf, sr, df, dr, overwrote) in moved_cleanup {
                    crate::stream::purge_shares_for_path(&bg_db, &bg_src_mount, &sr, &bg_user_root).await;
                    korafs_core::db::purge_thumbs_for_path(&bg_db, &bg_thumbs, &sf).await;
                    if overwrote {
                        crate::stream::purge_shares_for_path(&bg_db, &bg_dst_mount, &dr, &bg_user_root).await;
                        korafs_core::db::purge_thumbs_for_path(&bg_db, &bg_thumbs, &df).await;
                    }
                }
            });
        }
        if remaining.is_empty() {
            return Ok(Json(serde_json::json!({ "ok": true, "mode": "instant" })));
        }
        resolved = remaining;
    }

    let total = resolved.len();
    let task_id = uuid::Uuid::new_v4().to_string();
    let now = chrono::Utc::now().timestamp();
    let label = format!("正在{verb} {total} 项");
    sqlx::query("INSERT INTO tasks (id, user_id, kind, status, progress, message, created_at, updated_at) VALUES (?1, ?2, ?3, 'running', 0, ?4, ?5, ?5)")
        .bind(&task_id)
        .bind(user.user_id)
        .bind(kind)
        .bind(format!("{label} (0%)"))
        .bind(now)
        .execute(&core.db)
        .await?;

    let cancel = CancellationToken::new();
    core.task_tokens.insert(task_id.clone(), cancel.clone());
    let core_bg = core.clone();
    let tid = task_id.clone();
    let conflict = req.conflict.clone();
    let src_mount_name = canonical_src_mount;
    let dst_mount_name = canonical_dst_mount;
    let user_root = user.root_dir.clone();
    let allow_hidden = user.can_access_hidden();

    tokio::spawn(async move {
        let mut done_count = 0usize;
        let mut failed_count = 0usize;
        for (idx, (src_full, src_rel, raw_dst_full, dst_rel)) in resolved.into_iter().enumerate() {
            if cancel.is_cancelled() {
                break;
            }
            let raw_exists = tokio::fs::symlink_metadata(&raw_dst_full).await.is_ok();
            let (dst_full, overwrote_dst) = if raw_exists {
                if is_copy && raw_dst_full == src_full {
                    (unique_non_conflicting_path(&raw_dst_full, src_full.is_dir()), false)
                } else {
                    match conflict.as_str() {
                        "skip" => {
                            done_count += 1;
                            let pct = (((idx + 1) * 100) / total).min(99) as i64;
                            let _ = sqlx::query("UPDATE tasks SET progress=?1, message=?2, updated_at=?3 WHERE id=?4 AND status='running'")
                                .bind(pct)
                                .bind(format!("{label} ({pct}%)"))
                                .bind(chrono::Utc::now().timestamp())
                                .bind(&tid)
                                .execute(&core_bg.db)
                                .await;
                            continue;
                        }
                        "rename" => (unique_non_conflicting_path(&raw_dst_full, src_full.is_dir()), false),
                        _ => (raw_dst_full, true),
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
                        let bg_db = core_bg.db.clone();
                        let bg_thumbs = core_bg.config.media.thumbs_dir.clone();
                        let sm = src_mount_name.clone();
                        let dm = dst_mount_name.clone();
                        let ur = user_root.clone();
                        let sf = src_full.clone();
                        let df = dst_full.clone();
                        let sr = src_rel.clone();
                        let dr = dst_rel.clone();
                        tokio::spawn(async move {
                            crate::stream::purge_shares_for_path(&bg_db, &sm, &sr, &ur).await;
                            korafs_core::db::purge_thumbs_for_path(&bg_db, &bg_thumbs, &sf).await;
                            if overwrote_dst {
                                crate::stream::purge_shares_for_path(&bg_db, &dm, &dr, &ur).await;
                                korafs_core::db::purge_thumbs_for_path(&bg_db, &bg_thumbs, &df).await;
                            }
                        });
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
                step_ok = {
                let staging = dst_full.with_file_name(format!(".korafs_tmp_bt_{}_{}", &tid[..8], idx));
                match copy_recursive_staged(src_full.clone(), staging.clone(), &core_bg.db, &tid, &label, &cancel, allow_hidden).await {
                    Ok(()) if !cancel.is_cancelled() && replace_path_safely(&staging, &dst_full).await.is_ok() => {
                        invalidate_dir_cache_for(&dst_full);
                        core_bg.emit_fs_change(&dst_full);
                        if !is_copy {
                            let _ = remove_any(&src_full).await;
                            invalidate_dir_cache_for(&src_full);
                            core_bg.emit_fs_change(&src_full);
                            crate::stream::purge_shares_for_path(&core_bg.db, &src_mount_name, &src_rel, &user_root).await;
                            korafs_core::db::purge_thumbs_for_path(&core_bg.db, &core_bg.config.media.thumbs_dir, &src_full).await;
                            if overwrote_dst {
                                crate::stream::purge_shares_for_path(&core_bg.db, &dst_mount_name, &dst_rel, &user_root).await;
                                korafs_core::db::purge_thumbs_for_path(&core_bg.db, &core_bg.config.media.thumbs_dir, &dst_full).await;
                            }
                        } else if overwrote_dst {
                            crate::stream::purge_shares_for_path(&core_bg.db, &dst_mount_name, &dst_rel, &user_root).await;
                            korafs_core::db::purge_thumbs_for_path(&core_bg.db, &core_bg.config.media.thumbs_dir, &dst_full).await;
                        }
                        true
                    }
                    _ => {
                        let _ = remove_any(&staging).await;
                        false
                    }
                }
                };
            }

            if step_ok {
                done_count += 1;
            } else {
                failed_count += 1;
            }
            let pct = (((idx + 1) * 100) / total).min(99) as i64;
            let _ = sqlx::query("UPDATE tasks SET progress=?1, message=?2, updated_at=?3 WHERE id=?4 AND status='running'")
                .bind(pct)
                .bind(format!("{label} ({pct}%)"))
                .bind(chrono::Utc::now().timestamp())
                .bind(&tid)
                .execute(&core_bg.db)
                .await;
        }

        let (st, prog, msg) = if cancel.is_cancelled() {
            ("cancelled", 0, format!("已取消{verb}（已完成 {done_count}/{total}）"))
        } else if failed_count > 0 && done_count == 0 {
            ("failed", 0, format!("{verb}失败"))
        } else if failed_count > 0 {
            ("done", 100, format!("{verb}完成：{done_count}/{total} 项"))
        } else {
            ("done", 100, format!("{verb}完成：{total} 项"))
        };
        let _ = sqlx::query("UPDATE tasks SET status=?1, progress=?2, message=?3, updated_at=?4 WHERE id=?5 AND status='running'")
            .bind(st)
            .bind(prog)
            .bind(msg)
            .bind(chrono::Utc::now().timestamp())
            .bind(&tid)
            .execute(&core_bg.db)
            .await;
        core_bg.task_tokens.remove(&tid);
    });

    Ok(Json(serde_json::json!({ "ok": true, "task_id": task_id, "mode": "batch_async" })))
}

