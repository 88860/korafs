use axum::{
    extract::{Query, State},
    Json,
};
use korafs_auth::jwt::AuthUser;
use korafs_core::context::{check_disk_space, CoreState};
use korafs_core::error::AppError;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use dashmap::DashMap;
use std::sync::{Arc, OnceLock};
use std::time::UNIX_EPOCH;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::Semaphore;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

#[derive(Deserialize)]
pub struct ListQuery {
    pub mount: String,
    #[serde(default)]
    pub path: String,
}

#[derive(Serialize)]
pub struct FileEntry {
    pub name: String,
    pub path: String,
    pub is_dir: bool,
    pub size: u64,
    pub mtime: i64,
    pub mime: String,
    pub item_count: Option<u64>,
}

fn dir_count_cache() -> &'static DashMap<PathBuf, (i64, u64)> {
    static CACHE: OnceLock<DashMap<PathBuf, (i64, u64)>> = OnceLock::new();
    CACHE.get_or_init(DashMap::new)
}

fn count_dir_items_sync(dir: &Path, mtime: i64) -> u64 {
    let cache = dir_count_cache();
    if let Some(hit) = cache.get(dir)
        && hit.0 == mtime
    {
        return hit.1;
    }
    let Ok(rd) = std::fs::read_dir(dir) else { return 0 };
    let mut cnt = 0u64;
    for ent in rd.flatten() {
        if ent.file_name().to_string_lossy().starts_with('.') {
            continue;
        }
        if ent.file_type().map(|ft| ft.is_symlink()).unwrap_or(false) {
            continue;
        }
        cnt += 1;
    }
    if cache.len() >= 2048 {
        cache.clear();
    }
    cache.insert(dir.to_path_buf(), (mtime, cnt));
    cnt
}

pub async fn list_dir(
    user: AuthUser,
    State(core): State<CoreState>,
    Query(q): Query<ListQuery>,
) -> Result<Json<Vec<FileEntry>>, AppError> {
    let (mount, full_path, clean_rel) = core.mounts.resolve_for_user(&q.mount, &q.path, &user.root_dir, user.readonly)?;
    let canon_root = mount.path.canonicalize().unwrap_or_else(|_| mount.path.clone());
    let mut rd = tokio::fs::read_dir(&full_path).await?;
    let mut entries = Vec::new();
    let mut dir_jobs: Vec<(usize, PathBuf, i64)> = Vec::new();

    while let Some(item) = rd.next_entry().await? {
        let name = item.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }
        let Ok(ft) = item.file_type().await else { continue };
        if ft.is_symlink() {
            let Ok(canon_target) = item.path().canonicalize() else { continue };
            if !canon_target.starts_with(&canon_root) {
                continue;
            }
        }
        let Ok(meta) = item.metadata().await else { continue };
        let rel = if clean_rel.is_empty() { name.clone() } else { format!("{}/{}", clean_rel, name) };
        let mtime = meta.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_secs() as i64).unwrap_or(0);
        let is_dir = meta.is_dir();
        if is_dir && dir_jobs.len() < 48 {
            dir_jobs.push((entries.len(), item.path(), mtime));
        }
        let mime = if is_dir {
            "inode/directory".into()
        } else {
            mime_guess::from_path(&name).first_or_octet_stream().to_string()
        };
        entries.push(FileEntry {
            name,
            path: rel,
            is_dir,
            size: meta.len(),
            mtime,
            mime,
            item_count: None,
        });
    }

    // 多核并行统计子目录项数
    if !dir_jobs.is_empty() {
        let workers = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4).clamp(2, 16);
        let sem = Arc::new(Semaphore::new(workers));
        let mut set = JoinSet::new();
        for (idx, dir_p, dir_mtime) in dir_jobs {
            let sem_c = sem.clone();
            set.spawn(async move {
                let _permit = sem_c.acquire_owned().await.ok();
                let cnt = tokio::task::spawn_blocking(move || count_dir_items_sync(&dir_p, dir_mtime)).await.unwrap_or(0);
                (idx, cnt)
            });
        }
        while let Some(res) = set.join_next().await {
            if let Ok((idx, cnt)) = res
                && let Some(ent) = entries.get_mut(idx)
            {
                ent.item_count = Some(cnt);
            }
        }
    }

    entries.sort_by_cached_key(|e| (!e.is_dir, e.name.to_lowercase()));
    Ok(Json(entries))
}

#[derive(Deserialize)]
pub struct DiskQuery {
    #[serde(default = "default_root_mount")]
    pub mount: String,
}
fn default_root_mount() -> String { "root".into() }

pub async fn get_disk_usage(
    user: AuthUser,
    State(core): State<CoreState>,
    Query(q): Query<DiskQuery>,
) -> Result<Json<serde_json::Value>, AppError> {
    let (mount, _, _) = core.mounts.resolve_for_user(&q.mount, "", &user.root_dir, user.readonly)?;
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

#[derive(Deserialize)]
pub struct PathPayload { pub mount: String, pub path: String }

#[derive(Deserialize)]
pub struct BatchDeletePayload {
    pub mount: String,
    pub paths: Vec<String>,
}

#[derive(Deserialize)]
pub struct RenamePayload { pub mount: String, pub from: String, pub to: String }

fn default_conflict_overwrite() -> String { "overwrite".into() }

#[derive(Deserialize)]
pub struct TransferPayload {
    pub src_mount: String,
    pub src_path: String,
    pub dst_mount: String,
    pub dst_path: String,
    #[serde(default = "default_conflict_overwrite")]
    pub conflict: String,
}

#[derive(Deserialize)]
pub struct BatchTransferItem {
    pub src_path: String,
    pub dst_path: String,
}

#[derive(Deserialize)]
pub struct BatchTransferPayload {
    pub mode: String, // "move" | "copy"
    pub src_mount: String,
    pub dst_mount: String,
    pub items: Vec<BatchTransferItem>,
    #[serde(default = "default_conflict_overwrite")]
    pub conflict: String,
}

async fn record_instant_task(db: &sqlx::SqlitePool, user_id: i64, kind: &str, message: &str) -> String {
    let task_id = uuid::Uuid::new_v4().to_string();
    let now = chrono::Utc::now().timestamp();
    let _ = sqlx::query(
        "INSERT INTO tasks (id, user_id, kind, status, progress, message, created_at, updated_at) VALUES (?1, ?2, ?3, 'done', 100, ?4, ?5, ?5)",
    )
    .bind(&task_id)
    .bind(user_id)
    .bind(kind)
    .bind(message)
    .bind(now)
    .execute(db)
    .await;
    task_id
}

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
        let candidate = parent.join(format!("{} ({}){}", stem, idx, ext));
        if !candidate.exists() {
            return candidate;
        }
    }
    parent.join(format!("{} ({}){}", stem, chrono::Utc::now().timestamp(), ext))
}

#[derive(Deserialize)]
pub struct SaveTextPayload { pub mount: String, pub path: String, pub content: String, pub expected_mtime: Option<i64> }

pub async fn mkdir(user: AuthUser, State(core): State<CoreState>, Json(req): Json<PathPayload>) -> Result<Json<serde_json::Value>, AppError> {
    let (mount, full, clean_rel) = core.mounts.resolve_for_user(&req.mount, &req.path, &user.root_dir, user.readonly)?;
    if mount.readonly { return Err(AppError::Forbidden("当前账号仅有只读权限".into())); }
    if clean_rel.is_empty() { return Err(AppError::BadRequest("目录名称不能为空".into())); }
    tokio::fs::create_dir_all(full).await?;
    Ok(Json(serde_json::json!({ "ok": true })))
}

pub async fn rename(user: AuthUser, State(core): State<CoreState>, Json(req): Json<RenamePayload>) -> Result<Json<serde_json::Value>, AppError> {
    let (mount, from, from_rel) = core.mounts.resolve_for_user(&req.mount, &req.from, &user.root_dir, user.readonly)?;
    if mount.readonly { return Err(AppError::Forbidden("当前账号仅有只读权限".into())); }
    let (_, to, to_rel) = core.mounts.resolve_for_user(&req.mount, &req.to, &user.root_dir, user.readonly)?;
    if from_rel.is_empty() || to_rel.is_empty() {
        return Err(AppError::Forbidden("禁止重命名根目录".into()));
    }
    tokio::fs::rename(&from, &to).await?;
    crate::stream::purge_shares_for_path(&core.db, &req.mount, &from_rel, &user.root_dir).await;
    crate::stream::purge_shares_for_path(&core.db, &req.mount, &to_rel, &user.root_dir).await;
    korafs_core::db::purge_thumbs_for_path(&core.db, &core.config.media.thumbs_dir, &from).await;
    korafs_core::db::purge_thumbs_for_path(&core.db, &core.config.media.thumbs_dir, &to).await;
    Ok(Json(serde_json::json!({ "ok": true })))
}

async fn remove_any(p: &Path) -> std::io::Result<()> {
    if tokio::fs::symlink_metadata(p).await?.is_dir() {
        tokio::fs::remove_dir_all(p).await
    } else {
        tokio::fs::remove_file(p).await
    }
}

pub async fn delete_item(user: AuthUser, State(core): State<CoreState>, Json(req): Json<PathPayload>) -> Result<Json<serde_json::Value>, AppError> {
    let (mount, full, clean_rel) = core.mounts.resolve_for_user(&req.mount, &req.path, &user.root_dir, user.readonly)?;
    if mount.readonly { return Err(AppError::Forbidden("当前账号仅有只读权限".into())); }
    if clean_rel.is_empty() { return Err(AppError::Forbidden("禁止删除根目录".into())); }
    let name = full.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "文件".into());
    remove_any(&full).await?;
    crate::stream::purge_shares_for_path(&core.db, &req.mount, &clean_rel, &user.root_dir).await;
    korafs_core::db::purge_thumbs_for_path(&core.db, &core.config.media.thumbs_dir, &full).await;
    let task_id = record_instant_task(&core.db, user.user_id, "delete", &format!("删除完成：{}", name)).await;
    Ok(Json(serde_json::json!({ "ok": true, "task_id": task_id })))
}

/// 支持取消并完整无损还原的暂存删除任务（先原子移入 .korafs_trash_，取消即刻归位还原，确认后彻底清除）
pub async fn delete_batch_cancellable(
    user: AuthUser,
    State(core): State<CoreState>,
    Json(req): Json<BatchDeletePayload>,
) -> Result<Json<serde_json::Value>, AppError> {
    if req.paths.is_empty() {
        return Ok(Json(serde_json::json!({ "ok": true })));
    }
    let (mount, _, _) = core.mounts.resolve_for_user(&req.mount, "", &user.root_dir, user.readonly)?;
    if mount.readonly {
        return Err(AppError::Forbidden("当前账号仅有只读权限".into()));
    }

    let task_id = uuid::Uuid::new_v4().to_string();
    let trash_dir = mount.path.join(format!(".korafs_trash_{}", &task_id[..8]));
    tokio::fs::create_dir_all(&trash_dir).await?;

    let mut staged: Vec<(PathBuf, PathBuf, String)> = Vec::new();
    for (idx, rel) in req.paths.iter().enumerate() {
        let (_, orig, clean_rel) = core.mounts.resolve_for_user(&req.mount, rel, &user.root_dir, user.readonly)?;
        if clean_rel.is_empty() {
            return Err(AppError::Forbidden("禁止删除根目录".into()));
        }
        if !orig.exists() {
            continue;
        }
        let trash_slot = trash_dir.join(format!("item_{}", idx));
        if tokio::fs::rename(&orig, &trash_slot).await.is_ok() {
            staged.push((orig, trash_slot, clean_rel));
        }
    }

    let total_count = staged.len();
    if total_count == 0 {
        let _ = tokio::fs::remove_dir_all(&trash_dir).await;
        return Ok(Json(serde_json::json!({ "ok": true })));
    }

    let now = chrono::Utc::now().timestamp();
    let msg = format!("正在删除 {} 项", total_count);
    sqlx::query("INSERT INTO tasks (id, user_id, kind, status, progress, message, created_at, updated_at) VALUES (?1, ?2, 'delete', 'running', 15, ?3, ?4, ?4)")
        .bind(&task_id)
        .bind(user.user_id)
        .bind(&msg)
        .bind(now)
        .execute(&core.db)
        .await?;

    let cancel = CancellationToken::new();
    core.task_tokens.insert(task_id.clone(), cancel.clone());
    let core_bg = core.clone();
    let tid = task_id.clone();
    let del_mount = req.mount.clone();
    let del_user_root = user.root_dir.clone();

    tokio::spawn(async move {
        // 留出安全反悔/取消窗口，若用户在进度条点击取消则从 .korafs_trash_ 原路原子归位，零数据损失
        for step in 1..=6 {
            if cancel.is_cancelled() {
                break;
            }
            let pct = 15 + step * 12;
            let _ = sqlx::query("UPDATE tasks SET progress=?1, updated_at=?2 WHERE id=?3")
                .bind(pct)
                .bind(chrono::Utc::now().timestamp())
                .bind(&tid)
                .execute(&core_bg.db)
                .await;
            tokio::select! {
                _ = cancel.cancelled() => break,
                _ = tokio::time::sleep(std::time::Duration::from_millis(380)) => {}
            }
        }

        if cancel.is_cancelled() {
            for (orig, slot, _) in staged.into_iter().rev() {
                if let Some(p) = orig.parent() {
                    let _ = tokio::fs::create_dir_all(p).await;
                }
                let _ = tokio::fs::rename(&slot, &orig).await;
            }
            let _ = tokio::fs::remove_dir_all(&trash_dir).await;
            let _ = sqlx::query("UPDATE tasks SET status='cancelled', progress=0, message=?1, updated_at=?2 WHERE id=?3")
                .bind(format!("已取消删除并完整恢复 {} 项", total_count))
                .bind(chrono::Utc::now().timestamp())
                .bind(&tid)
                .execute(&core_bg.db)
                .await;
        } else {
            let _ = tokio::fs::remove_dir_all(&trash_dir).await;
            for (orig, _, rel) in staged {
                crate::stream::purge_shares_for_path(&core_bg.db, &del_mount, &rel, &del_user_root).await;
                korafs_core::db::purge_thumbs_for_path(&core_bg.db, &core_bg.config.media.thumbs_dir, &orig).await;
            }
            let _ = sqlx::query("UPDATE tasks SET status='done', progress=100, message=?1, updated_at=?2 WHERE id=?3")
                .bind(format!("已永久删除 {} 项", total_count))
                .bind(chrono::Utc::now().timestamp())
                .bind(&tid)
                .execute(&core_bg.db)
                .await;
        }
        core_bg.task_tokens.remove(&tid);
    });

    Ok(Json(serde_json::json!({ "ok": true, "task_id": task_id })))
}

async fn calc_total_bytes(src: &Path) -> u64 {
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
) -> std::io::Result<()> {
    let mut tr = CopyTracker {
        done: 0,
        total: calc_total_bytes(&src).await,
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
    let (_, src_full, _) = core.mounts.resolve_for_user(&req.src_mount, &req.src_path, &user.root_dir, user.readonly)?;
    let (dst_mount, raw_dst_full, _) = core.mounts.resolve_for_user(&req.dst_mount, &req.dst_path, &user.root_dir, user.readonly)?;
    if dst_mount.readonly {
        return Err(AppError::Forbidden("当前账号仅有只读权限".into()));
    }
    if req.src_mount == req.dst_mount && raw_dst_full.starts_with(&src_full) && raw_dst_full != src_full {
        return Err(AppError::BadRequest("不能将文件夹复制到其子目录中".into()));
    }
    let conflict = req.conflict.as_str();
    let dst_full = if raw_dst_full.exists() {
        if raw_dst_full == src_full {
            unique_non_conflicting_path(&raw_dst_full, src_full.is_dir())
        } else {
            match conflict {
                "skip" => return Ok(Json(serde_json::json!({ "ok": true, "mode": "skipped" }))),
                "rename" => unique_non_conflicting_path(&raw_dst_full, src_full.is_dir()),
                _ => raw_dst_full,
            }
        }
    } else {
        raw_dst_full
    };

    let name = src_full.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "文件".into());
    let label = format!("正在复制 {}", name);
    let task_id = uuid::Uuid::new_v4().to_string();
    let staging = dst_full.with_file_name(format!(".korafs_tmp_cp_{}", &task_id[..8]));
    let now = chrono::Utc::now().timestamp();
    sqlx::query("INSERT INTO tasks (id, user_id, kind, status, progress, message, created_at, updated_at) VALUES (?1, ?2, 'copy', 'running', 0, ?3, ?4, ?4)")
        .bind(&task_id)
        .bind(user.user_id)
        .bind(format!("{} (0%)", label))
        .bind(now)
        .execute(&core.db)
        .await?;

    let cancel = CancellationToken::new();
    core.task_tokens.insert(task_id.clone(), cancel.clone());
    let core_bg = core.clone();
    let tid = task_id.clone();

    tokio::spawn(async move {
        let res = copy_recursive_staged(src_full, staging.clone(), &core_bg.db, &tid, &label, &cancel).await;
        let (st, prog, msg) = match res {
            Ok(()) if !cancel.is_cancelled() => {
                if dst_full.exists() {
                    let _ = remove_any(&dst_full).await;
                }
                match tokio::fs::rename(&staging, &dst_full).await {
                    Ok(()) => ("done", 100, format!("复制完成：{}", name)),
                    Err(_) => {
                        let _ = remove_any(&staging).await;
                        ("failed", 0, format!("复制提交失败：{}", name))
                    }
                }
            }
            _ => {
                let _ = remove_any(&staging).await;
                if cancel.is_cancelled() {
                    ("cancelled", 0, format!("已取消复制并清理临时文件：{}", name))
                } else {
                    ("failed", 0, format!("复制失败：{}", name))
                }
            }
        };
        let _ = sqlx::query("UPDATE tasks SET status=?1, progress=?2, message=?3, updated_at=?4 WHERE id=?5")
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
    let (src_mount, src_full, src_rel) = core.mounts.resolve_for_user(&req.src_mount, &req.src_path, &user.root_dir, user.readonly)?;
    let (dst_mount, raw_dst_full, dst_rel) = core.mounts.resolve_for_user(&req.dst_mount, &req.dst_path, &user.root_dir, user.readonly)?;
    if src_mount.readonly || dst_mount.readonly {
        return Err(AppError::Forbidden("当前账号仅有只读权限".into()));
    }
    if req.src_mount == req.dst_mount && raw_dst_full == src_full {
        return Ok(Json(serde_json::json!({ "ok": true, "mode": "noop" })));
    }
    if req.src_mount == req.dst_mount && raw_dst_full.starts_with(&src_full) {
        return Err(AppError::BadRequest("不能将文件夹移动到自身或其子目录中".into()));
    }
    let conflict = req.conflict.as_str();
    let dst_full = if raw_dst_full.exists() {
        match conflict {
            "skip" => return Ok(Json(serde_json::json!({ "ok": true, "mode": "skipped" }))),
            "rename" => unique_non_conflicting_path(&raw_dst_full, src_full.is_dir()),
            _ => raw_dst_full,
        }
    } else {
        raw_dst_full
    };
    if let Some(parent) = dst_full.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    if req.src_mount == req.dst_mount {
        if dst_full.exists() && dst_full != src_full {
            remove_any(&dst_full).await?;
        }
        match tokio::fs::rename(&src_full, &dst_full).await {
            Ok(()) => {
                let final_name = dst_full.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
                let task_id = record_instant_task(&core.db, user.user_id, "move", &format!("移动完成：{}", final_name)).await;
                let bg_db = core.db.clone();
                let bg_thumbs = core.config.media.thumbs_dir.clone();
                let bg_src_mount = req.src_mount.clone();
                let bg_dst_mount = req.dst_mount.clone();
                let bg_user_root = user.root_dir.clone();
                tokio::spawn(async move {
                    crate::stream::purge_shares_for_path(&bg_db, &bg_src_mount, &src_rel, &bg_user_root).await;
                    crate::stream::purge_shares_for_path(&bg_db, &bg_dst_mount, &dst_rel, &bg_user_root).await;
                    korafs_core::db::purge_thumbs_for_path(&bg_db, &bg_thumbs, &src_full).await;
                    korafs_core::db::purge_thumbs_for_path(&bg_db, &bg_thumbs, &dst_full).await;
                });
                return Ok(Json(serde_json::json!({ "ok": true, "mode": "atomic_rename", "name": final_name, "task_id": task_id })));
            }
            Err(e) if !is_cross_device_err(&e) => {
                return Err(AppError::Internal(format!("移动失败：{}", e)));
            }
            Err(_) => {
                // 仅当同一挂载点下存在跨分区/跨子挂载(EXDEV)时才回退为流式复制+删除
            }
        }
    }
    let name = src_full.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "文件".into());
    let label = format!("正在移动 {}", name);
    let task_id = uuid::Uuid::new_v4().to_string();
    let staging = dst_full.with_file_name(format!(".korafs_tmp_mv_{}", &task_id[..8]));
    let now = chrono::Utc::now().timestamp();
    sqlx::query("INSERT INTO tasks (id, user_id, kind, status, progress, message, created_at, updated_at) VALUES (?1, ?2, 'move', 'running', 0, ?3, ?4, ?4)")
        .bind(&task_id)
        .bind(user.user_id)
        .bind(format!("{} (0%)", label))
        .bind(now)
        .execute(&core.db)
        .await?;

    let cancel = CancellationToken::new();
    core.task_tokens.insert(task_id.clone(), cancel.clone());
    let core_bg = core.clone();
    let tid = task_id.clone();
    let mv_src_mount = req.src_mount.clone();
    let mv_dst_mount = req.dst_mount.clone();
    let mv_user_root = user.root_dir.clone();

    tokio::spawn(async move {
        let res = copy_recursive_staged(src_full.clone(), staging.clone(), &core_bg.db, &tid, &label, &cancel).await;
        let (st, prog, msg) = match res {
            Ok(()) if !cancel.is_cancelled() => {
                if dst_full.exists() {
                    let _ = remove_any(&dst_full).await;
                }
                match tokio::fs::rename(&staging, &dst_full).await {
                    Ok(()) => {
                        let _ = remove_any(&src_full).await;
                        crate::stream::purge_shares_for_path(&core_bg.db, &mv_src_mount, &src_rel, &mv_user_root).await;
                        crate::stream::purge_shares_for_path(&core_bg.db, &mv_dst_mount, &dst_rel, &mv_user_root).await;
                        korafs_core::db::purge_thumbs_for_path(&core_bg.db, &core_bg.config.media.thumbs_dir, &src_full).await;
                        korafs_core::db::purge_thumbs_for_path(&core_bg.db, &core_bg.config.media.thumbs_dir, &dst_full).await;
                        ("done", 100, format!("移动完成：{}", name))
                    }
                    Err(_) => {
                        let _ = remove_any(&staging).await;
                        ("failed", 0, format!("移动提交失败：{}", name))
                    }
                }
            }
            _ => {
                let _ = remove_any(&staging).await;
                if cancel.is_cancelled() {
                    ("cancelled", 0, format!("已取消移动，原文件完好无损：{}", name))
                } else {
                    ("failed", 0, format!("移动失败：{}", name))
                }
            }
        };
        let _ = sqlx::query("UPDATE tasks SET status=?1, progress=?2, message=?3, updated_at=?4 WHERE id=?5")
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
    for item in &req.items {
        let (src_mount, src_full, src_rel) = core.mounts.resolve_for_user(&req.src_mount, &item.src_path, &user.root_dir, user.readonly)?;
        let (dst_mount, dst_full, dst_rel) = core.mounts.resolve_for_user(&req.dst_mount, &item.dst_path, &user.root_dir, user.readonly)?;
        if dst_mount.readonly || (!is_copy && src_mount.readonly) {
            return Err(AppError::Forbidden("当前账号仅有只读权限".into()));
        }
        if req.src_mount == req.dst_mount && dst_full.starts_with(&src_full) && dst_full != src_full {
            return Err(AppError::BadRequest(format!("不能将文件夹{}到其子目录中", verb)));
        }
        if !is_copy && req.src_mount == req.dst_mount && dst_full == src_full {
            continue;
        }
        resolved.push((src_full, src_rel, dst_full, dst_rel));
    }

    let total = resolved.len();
    if total == 0 {
        return Ok(Json(serde_json::json!({ "ok": true, "mode": "noop" })));
    }

    let task_id = uuid::Uuid::new_v4().to_string();
    let now = chrono::Utc::now().timestamp();
    let label = format!("正在{} {} 项", verb, total);
    sqlx::query("INSERT INTO tasks (id, user_id, kind, status, progress, message, created_at, updated_at) VALUES (?1, ?2, ?3, 'running', 0, ?4, ?5, ?5)")
        .bind(&task_id)
        .bind(user.user_id)
        .bind(kind)
        .bind(format!("{} (0%)", label))
        .bind(now)
        .execute(&core.db)
        .await?;

    let cancel = CancellationToken::new();
    core.task_tokens.insert(task_id.clone(), cancel.clone());
    let core_bg = core.clone();
    let tid = task_id.clone();
    let conflict = req.conflict.clone();
    let src_mount_name = req.src_mount.clone();
    let dst_mount_name = req.dst_mount.clone();
    let user_root = user.root_dir.clone();

    tokio::spawn(async move {
        let mut done_count = 0usize;
        let mut failed_count = 0usize;
        for (idx, (src_full, src_rel, raw_dst_full, dst_rel)) in resolved.into_iter().enumerate() {
            if cancel.is_cancelled() {
                break;
            }
            let dst_full = if raw_dst_full.exists() {
                if is_copy && raw_dst_full == src_full {
                    unique_non_conflicting_path(&raw_dst_full, src_full.is_dir())
                } else {
                    match conflict.as_str() {
                        "skip" => {
                            done_count += 1;
                            let pct = (((idx + 1) * 100) / total).min(99) as i64;
                            let _ = sqlx::query("UPDATE tasks SET progress=?1, message=?2, updated_at=?3 WHERE id=?4")
                                .bind(pct)
                                .bind(format!("{} ({}%)", label, pct))
                                .bind(chrono::Utc::now().timestamp())
                                .bind(&tid)
                                .execute(&core_bg.db)
                                .await;
                            continue;
                        }
                        "rename" => unique_non_conflicting_path(&raw_dst_full, src_full.is_dir()),
                        _ => raw_dst_full,
                    }
                }
            } else {
                raw_dst_full
            };

            if let Some(parent) = dst_full.parent() {
                let _ = tokio::fs::create_dir_all(parent).await;
            }

            let mut need_copy_fallback = is_copy || src_mount_name != dst_mount_name;
            let mut step_ok = false;
            if !need_copy_fallback {
                if dst_full.exists() && dst_full != src_full {
                    let _ = remove_any(&dst_full).await;
                }
                match tokio::fs::rename(&src_full, &dst_full).await {
                    Ok(()) => {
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
                            crate::stream::purge_shares_for_path(&bg_db, &dm, &dr, &ur).await;
                            korafs_core::db::purge_thumbs_for_path(&bg_db, &bg_thumbs, &sf).await;
                            korafs_core::db::purge_thumbs_for_path(&bg_db, &bg_thumbs, &df).await;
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
                match copy_recursive_staged(src_full.clone(), staging.clone(), &core_bg.db, &tid, &label, &cancel).await {
                    Ok(()) if !cancel.is_cancelled() => {
                        if dst_full.exists() {
                            let _ = remove_any(&dst_full).await;
                        }
                        if tokio::fs::rename(&staging, &dst_full).await.is_ok() {
                            if !is_copy {
                                let _ = remove_any(&src_full).await;
                                crate::stream::purge_shares_for_path(&core_bg.db, &src_mount_name, &src_rel, &user_root).await;
                                crate::stream::purge_shares_for_path(&core_bg.db, &dst_mount_name, &dst_rel, &user_root).await;
                                korafs_core::db::purge_thumbs_for_path(&core_bg.db, &core_bg.config.media.thumbs_dir, &src_full).await;
                                korafs_core::db::purge_thumbs_for_path(&core_bg.db, &core_bg.config.media.thumbs_dir, &dst_full).await;
                            }
                            true
                        } else {
                            let _ = remove_any(&staging).await;
                            false
                        }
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
            let _ = sqlx::query("UPDATE tasks SET progress=?1, message=?2, updated_at=?3 WHERE id=?4")
                .bind(pct)
                .bind(format!("{} ({}%)", label, pct))
                .bind(chrono::Utc::now().timestamp())
                .bind(&tid)
                .execute(&core_bg.db)
                .await;
        }

        let (st, prog, msg) = if cancel.is_cancelled() {
            ("cancelled", 0, format!("已取消{}（已完成 {}/{}）", verb, done_count, total))
        } else if failed_count > 0 && done_count == 0 {
            ("failed", 0, format!("{}失败", verb))
        } else if failed_count > 0 {
            ("done", 100, format!("{}完成：{}/{} 项", verb, done_count, total))
        } else {
            ("done", 100, format!("{}完成：{} 项", verb, total))
        };
        let _ = sqlx::query("UPDATE tasks SET status=?1, progress=?2, message=?3, updated_at=?4 WHERE id=?5")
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

pub async fn read_text(user: AuthUser, State(core): State<CoreState>, Query(q): Query<ListQuery>) -> Result<Json<serde_json::Value>, AppError> {
    let (_, full, _) = core.mounts.resolve_for_user(&q.mount, &q.path, &user.root_dir, user.readonly)?;
    let meta = tokio::fs::metadata(&full).await?;
    if meta.len() > 15 * 1024 * 1024 {
        return Err(AppError::BadRequest("文本文件超过 15MB 在线预览限制".into()));
    }
    let bytes = tokio::fs::read(&full).await?;
    let content = String::from_utf8(bytes).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned());
    let mtime = meta.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_secs() as i64).unwrap_or(0);
    Ok(Json(serde_json::json!({ "content": content, "mtime": mtime, "size": meta.len() })))
}

pub async fn save_text(user: AuthUser, State(core): State<CoreState>, Json(req): Json<SaveTextPayload>) -> Result<Json<serde_json::Value>, AppError> {
    let (mount, full, clean_rel) = core.mounts.resolve_for_user(&req.mount, &req.path, &user.root_dir, user.readonly)?;
    if mount.readonly {
        return Err(AppError::Forbidden("当前账号仅有只读权限".into()));
    }
    if let Some(expected) = req.expected_mtime
        && let Ok(meta) = tokio::fs::metadata(&full).await
    {
        let actual = meta.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_secs() as i64).unwrap_or(0);
        if actual != expected {
            return Err(AppError::Conflict("文件已在外部被修改，请刷新后重试".into()));
        }
    }
    let tmp = full.with_file_name(format!(".korafs_tmp_txt_{}", uuid::Uuid::new_v4().simple()));
    tokio::fs::write(&tmp, req.content.as_bytes()).await?;
    tokio::fs::rename(&tmp, &full).await?;
    crate::stream::purge_shares_for_path(&core.db, &req.mount, &clean_rel, &user.root_dir).await;
    let meta = tokio::fs::metadata(&full).await?;
    let new_mtime = meta.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_secs() as i64).unwrap_or(0);
    Ok(Json(serde_json::json!({
        "ok": true,
        "mtime": new_mtime,
        "size": meta.len(),
    })))
}
