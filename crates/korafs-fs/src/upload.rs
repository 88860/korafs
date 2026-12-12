use axum::{
    body::Bytes,
    extract::{Path, Query, State},
    Json,
};
use korafs_auth::jwt::AuthUser;
use korafs_core::context::CoreState;
use korafs_core::error::AppError;
use serde::{Deserialize, Serialize};
use sqlx::Row;
use std::time::UNIX_EPOCH;

#[derive(Deserialize)]
pub struct InitUploadReq {
    pub mount: String,
    pub path: String,
    pub total_size: i64,
    pub chunk_size: i64,
    /// 同名冲突策略: "ask" (默认，若已存在返回 409 FILE_EXISTS) | "overwrite" | "rename" | "skip"
    #[serde(default)]
    pub conflict: String,
}

#[derive(Deserialize)]
pub struct DirectUploadQuery {
    pub mount: String,
    pub path: String,
    #[serde(default)]
    pub conflict: String,
}

#[derive(Serialize)]
pub struct UploadSessionInfo {
    pub upload_id: String,
    pub final_path: String,
    pub skipped: bool,
    pub total_chunks: i64,
    pub chunk_size: i64,
    pub received_chunks: Vec<i64>,
}

fn list_disk_chunks(part_dir: &std::path::Path, total: i64) -> Vec<i64> {
    let mut out = Vec::new();
    if total <= 0 {
        return out;
    }
    for idx in 0..total {
        if part_dir.join(format!("{:06}.ok", idx)).is_file() {
            out.push(idx);
        }
    }
    out
}

fn write_chunk_at_offset(path: &std::path::Path, offset: u64, data: &[u8]) -> std::io::Result<()> {
    let file = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::FileExt;
        file.write_all_at(data, offset)?;
    }
    #[cfg(not(unix))]
    {
        use std::io::{Seek, SeekFrom, Write};
        let mut f = file;
        f.seek(SeekFrom::Start(offset))?;
        f.write_all(data)?;
    }
    Ok(())
}

/// 小文件 1-RTT 原子直传（免 SQLite 会话、免分片合并拷贝，直接落盘）
pub async fn direct_upload(
    user: AuthUser,
    State(core): State<CoreState>,
    Query(q): Query<DirectUploadQuery>,
    body: Bytes,
) -> Result<Json<serde_json::Value>, AppError> {
    let (mount, mut dst_full, mut clean_rel) =
        core.mounts.resolve_for_user(&q.mount, &q.path, &user.root_dir, user.readonly)?;
    if mount.readonly {
        return Err(AppError::Forbidden("当前账号仅有只读权限".into()));
    }

    if dst_full.exists() {
        match q.conflict.trim().to_ascii_lowercase().as_str() {
            "overwrite" => {}
            "skip" => {
                return Ok(Json(serde_json::json!({
                    "ok": true,
                    "skipped": true,
                    "path": clean_rel
                })));
            }
            "rename" => {
                clean_rel = next_available_rel_path(&core.mounts, &q.mount, &clean_rel, &user.root_dir)?;
                let (_, new_full, _) =
                    core.mounts.resolve_for_user(&q.mount, &clean_rel, &user.root_dir, user.readonly)?;
                dst_full = new_full;
            }
            _ => {
                return Err(AppError::Conflict("FILE_EXISTS".into()));
            }
        }
    }

    if let Some(parent) = dst_full.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    let tmp = dst_full.with_file_name(format!(".korafs_tmp_up_{}", uuid::Uuid::new_v4().simple()));
    if let Err(e) = tokio::fs::write(&tmp, &body).await {
        let _ = tokio::fs::remove_file(&tmp).await;
        return Err(e.into());
    }
    if let Err(e) = tokio::fs::rename(&tmp, &dst_full).await {
        let _ = tokio::fs::remove_file(&tmp).await;
        return Err(e.into());
    }
    crate::stream::purge_shares_for_path(&core.db, &q.mount, &clean_rel, &user.root_dir).await;

    Ok(Json(serde_json::json!({
        "ok": true,
        "skipped": false,
        "path": clean_rel,
        "size": body.len()
    })))
}

fn next_available_rel_path(
    mounts: &korafs_core::sandbox::MountTable,
    mount_name: &str,
    rel: &str,
    user_root: &str,
) -> Result<String, AppError> {
    let (parent_prefix, filename) = match rel.rsplit_once('/') {
        Some((p, n)) => (format!("{}/", p), n),
        None => (String::new(), rel),
    };
    let (stem, ext_dot) = match filename.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() => (s, format!(".{}", e)),
        _ => (filename, String::new()),
    };
    for i in 1..=9999 {
        let candidate = format!("{}{} ({}){}", parent_prefix, stem, i, ext_dot);
        let (_, full, clean) = mounts.resolve_for_user(mount_name, &candidate, user_root, false)?;
        if !full.exists() {
            return Ok(clean);
        }
    }
    Err(AppError::Conflict("同名文件过多，请手动重命名".into()))
}

pub async fn init_upload(
    user: AuthUser,
    State(core): State<CoreState>,
    Json(req): Json<InitUploadReq>,
) -> Result<Json<UploadSessionInfo>, AppError> {
    let (mount, dst_full, mut clean_rel) = core.mounts.resolve_for_user(&req.mount, &req.path, &user.root_dir, user.readonly)?;
    if mount.readonly {
        return Err(AppError::Forbidden("当前账号仅有只读权限".into()));
    }
    let now = chrono::Utc::now().timestamp();
    let stored_mount = if !user.root_dir.trim().is_empty() {
        format!("dir:{}", user.root_dir.trim())
    } else {
        req.mount.clone()
    };

    // 1. 优先恢复同一用户同一目标文件未过期的断点续传会话
    if let Some(row) = sqlx::query(
        "SELECT id, total_chunks, chunk_size FROM upload_sessions
         WHERE user_id=?1 AND mount=?2 AND rel_path=?3 AND total_size=?4 AND expires_at>?5",
    )
    .bind(user.user_id)
    .bind(&stored_mount)
    .bind(&clean_rel)
    .bind(req.total_size)
    .bind(now)
    .fetch_optional(&core.db)
    .await?
    {
        let upload_id: String = row.get("id");
        let total_chunks: i64 = row.get("total_chunks");
        let part_dir = mount.path.join(".korafs_uploads").join(&upload_id);
        let received_chunks = list_disk_chunks(&part_dir, total_chunks);
        return Ok(Json(UploadSessionInfo {
            upload_id,
            final_path: clean_rel,
            skipped: false,
            total_chunks,
            chunk_size: row.get("chunk_size"),
            received_chunks,
        }));
    }

    // 2. 同名文件冲突检测与策略处理
    if dst_full.exists() {
        match req.conflict.trim().to_ascii_lowercase().as_str() {
            "overwrite" => {}
            "skip" => {
                return Ok(Json(UploadSessionInfo {
                    upload_id: "skipped".into(),
                    final_path: clean_rel,
                    skipped: true,
                    total_chunks: 0,
                    chunk_size: 0,
                    received_chunks: vec![],
                }));
            }
            "rename" => {
                clean_rel = next_available_rel_path(&core.mounts, &req.mount, &clean_rel, &user.root_dir)?;
            }
            _ => {
                return Err(AppError::Conflict("FILE_EXISTS".into()));
            }
        }
    }

    const MAX_UPLOAD_SIZE: i64 = 1_099_511_627_776; // 1 TiB
    if req.total_size < 0 || req.total_size > MAX_UPLOAD_SIZE {
        return Err(AppError::BadRequest("上传文件大小超出允许范围".into()));
    }
    let chunk_size = req.chunk_size.clamp(256 * 1024, 32 * 1024 * 1024);
    let total_chunks = if req.total_size == 0 {
        0
    } else {
        ((req.total_size as u64).div_ceil(chunk_size as u64) as i64).max(1)
    };
    let upload_id = uuid::Uuid::new_v4().to_string();
    sqlx::query(
        "INSERT INTO upload_sessions (id, user_id, mount, rel_path, total_size, chunk_size, total_chunks, expires_at)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8)",
    )
    .bind(&upload_id)
    .bind(user.user_id)
    .bind(&stored_mount)
    .bind(&clean_rel)
    .bind(req.total_size)
    .bind(chunk_size)
    .bind(total_chunks)
    .bind(now + 86400)
    .execute(&core.db)
    .await?;

    Ok(Json(UploadSessionInfo {
        upload_id,
        final_path: clean_rel,
        skipped: false,
        total_chunks,
        chunk_size,
        received_chunks: vec![],
    }))
}

pub async fn get_upload_status(
    user: AuthUser,
    State(core): State<CoreState>,
    Path(upload_id): Path<String>,
) -> Result<Json<UploadSessionInfo>, AppError> {
    let row = sqlx::query("SELECT id, user_id, mount, rel_path, total_chunks, chunk_size FROM upload_sessions WHERE id=?1")
        .bind(&upload_id)
        .fetch_optional(&core.db)
        .await?
        .ok_or_else(|| AppError::NotFound("Upload session not found".into()))?;
    let owner_id: i64 = row.get("user_id");
    if !user.is_admin() && owner_id != user.user_id {
        return Err(AppError::Forbidden("无权访问他人的上传会话".into()));
    }
    let mount_col: String = row.get("mount");
    let total_chunks: i64 = row.get("total_chunks");
    let (eff_mount, eff_root) = resolve_session_mount(&mount_col, &user);
    let received_chunks = if let Ok((mount, _, _)) = core.mounts.resolve_for_user(eff_mount, "", eff_root, true) {
        let part_dir = mount.path.join(".korafs_uploads").join(&upload_id);
        list_disk_chunks(&part_dir, total_chunks)
    } else {
        vec![]
    };
    Ok(Json(UploadSessionInfo {
        upload_id: row.get("id"),
        final_path: row.get("rel_path"),
        skipped: false,
        total_chunks,
        chunk_size: row.get("chunk_size"),
        received_chunks,
    }))
}

fn resolve_session_mount<'a>(mount_col: &'a str, user: &'a AuthUser) -> (&'a str, &'a str) {
    if let Some(dir) = mount_col.strip_prefix("dir:") {
        ("root", dir)
    } else {
        (mount_col, user.root_dir.as_str())
    }
}

pub async fn put_chunk(
    user: AuthUser,
    State(core): State<CoreState>,
    Path((upload_id, idx)): Path<(String, i64)>,
    body: Bytes,
) -> Result<Json<serde_json::Value>, AppError> {
    let row = sqlx::query("SELECT user_id, mount, total_chunks, chunk_size FROM upload_sessions WHERE id=?1")
        .bind(&upload_id)
        .fetch_optional(&core.db)
        .await?
        .ok_or_else(|| AppError::NotFound("Upload session not found".into()))?;
    let owner_id: i64 = row.get("user_id");
    if !user.is_admin() && owner_id != user.user_id {
        return Err(AppError::Forbidden("无权操作他人的上传会话".into()));
    }
    let total: i64 = row.get("total_chunks");
    let chunk_size: i64 = row.get("chunk_size");
    if uuid::Uuid::parse_str(&upload_id).is_err() {
        return Err(AppError::BadRequest("Invalid upload session ID".into()));
    }
    if idx < 0 || idx >= total {
        return Err(AppError::BadRequest("Chunk out of range".into()));
    }
    if body.len() as i64 > chunk_size {
        return Err(AppError::BadRequest("Chunk payload exceeds declared chunk_size".into()));
    }

    let mount_col: String = row.get("mount");
    let (eff_mount, eff_root) = resolve_session_mount(&mount_col, &user);
    let (mount, _, _) = core.mounts.resolve_for_user(eff_mount, "", eff_root, user.readonly)?;
    if mount.readonly {
        return Err(AppError::Forbidden("当前账号仅有只读权限".into()));
    }
    let part_dir = mount.path.join(".korafs_uploads").join(&upload_id);
    tokio::fs::create_dir_all(&part_dir).await?;

    // 按精确偏移直接并发写入单文件 data.bin，complete 时只需 0 拷贝 rename，彻底消除 99% 卡顿
    let data_bin = part_dir.join("data.bin");
    let offset = (idx as u64).saturating_mul(chunk_size as u64);
    tokio::task::spawn_blocking(move || write_chunk_at_offset(&data_bin, offset, &body))
        .await
        .map_err(|e| AppError::Internal(e.to_string()))??;

    // 写入 0 字节分片完成标记
    tokio::fs::write(part_dir.join(format!("{:06}.ok", idx)), b"").await?;

    Ok(Json(serde_json::json!({ "ok": true, "chunk": idx })))
}

pub async fn complete_upload(
    user: AuthUser,
    State(core): State<CoreState>,
    Path(upload_id): Path<String>,
) -> Result<Json<serde_json::Value>, AppError> {
    let row = sqlx::query("SELECT user_id, mount, rel_path, total_size, total_chunks FROM upload_sessions WHERE id=?1")
        .bind(&upload_id)
        .fetch_optional(&core.db)
        .await?
        .ok_or_else(|| AppError::NotFound("Upload session not found".into()))?;
    let owner_id: i64 = row.get("user_id");
    if !user.is_admin() && owner_id != user.user_id {
        return Err(AppError::Forbidden("无权提交他人的上传会话".into()));
    }
    let mount_col: String = row.get("mount");
    let rel_path: String = row.get("rel_path");
    let total_size: i64 = row.get("total_size");
    let total: i64 = row.get("total_chunks");

    let (eff_mount, eff_root) = resolve_session_mount(&mount_col, &user);
    let (mount, dst_full, _) = core.mounts.resolve_for_user(eff_mount, &rel_path, eff_root, user.readonly)?;
    if mount.readonly {
        return Err(AppError::Forbidden("当前账号仅有只读权限".into()));
    }
    let part_dir = mount.path.join(".korafs_uploads").join(&upload_id);
    for idx in 0..total {
        if !part_dir.join(format!("{:06}.ok", idx)).is_file() {
            return Err(AppError::BadRequest(format!("Missing chunk {}", idx)));
        }
    }
    if let Some(p) = dst_full.parent() {
        tokio::fs::create_dir_all(p).await?;
    }

    let data_bin = part_dir.join("data.bin");
    if total == 0 {
        tokio::fs::write(&dst_full, b"").await?;
    } else {
        if !data_bin.is_file() {
            return Err(AppError::BadRequest("Upload data missing".into()));
        }
        if total_size >= 0 {
            let f = tokio::fs::OpenOptions::new().write(true).open(&data_bin).await?;
            f.set_len(total_size as u64).await?;
        }
        tokio::fs::rename(&data_bin, &dst_full).await?;
    }

    let _ = tokio::fs::remove_dir_all(&part_dir).await;
    let _ = sqlx::query("DELETE FROM upload_sessions WHERE id=?1").bind(&upload_id).execute(&core.db).await;
    crate::stream::purge_shares_for_path(&core.db, eff_mount, &rel_path, eff_root).await;
    Ok(Json(serde_json::json!({ "ok": true, "path": rel_path })))
}

/// 取消上传或关闭网页时彻底清理上传残留分片与会话（支持 DELETE 与 Beacon POST）
pub async fn abort_upload(
    user: AuthUser,
    State(core): State<CoreState>,
    Path(upload_id): Path<String>,
) -> Result<Json<serde_json::Value>, AppError> {
    if let Some(row) = sqlx::query("SELECT user_id, mount FROM upload_sessions WHERE id=?1")
        .bind(&upload_id)
        .fetch_optional(&core.db)
        .await?
    {
        let owner_id: i64 = row.get("user_id");
        if !user.is_admin() && owner_id != user.user_id {
            return Err(AppError::Forbidden("无权取消他人的上传会话".into()));
        }
        let mount_col: String = row.get("mount");
        let (eff_mount, eff_root) = resolve_session_mount(&mount_col, &user);
        if let Ok((mount, _, _)) = core.mounts.resolve_for_user(eff_mount, "", eff_root, true) {
            let part_dir = mount.path.join(".korafs_uploads").join(&upload_id);
            let _ = tokio::fs::remove_dir_all(&part_dir).await;
        }
        let _ = sqlx::query("DELETE FROM upload_sessions WHERE id=?1").bind(&upload_id).execute(&core.db).await;
    }
    Ok(Json(serde_json::json!({ "ok": true })))
}

#[derive(Deserialize)]
pub struct SaveRawQuery {
    pub mount: String,
    pub path: String,
}

/// 供在线 Office / 表格 / Word / 文档编辑器原子写回二进制文件并真实校验落盘大小与 mtime
pub async fn save_raw_binary(
    user: AuthUser,
    State(core): State<CoreState>,
    Query(q): Query<SaveRawQuery>,
    body: Bytes,
) -> Result<Json<serde_json::Value>, AppError> {
    let (mount, dst_full, clean_rel) = core.mounts.resolve_for_user(&q.mount, &q.path, &user.root_dir, user.readonly)?;
    if mount.readonly {
        return Err(AppError::Forbidden("当前账号仅有只读权限".into()));
    }
    if let Some(parent) = dst_full.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    let tmp = dst_full.with_file_name(format!(".korafs_tmp_save_{}", uuid::Uuid::new_v4().simple()));
    tokio::fs::write(&tmp, &body).await?;
    tokio::fs::rename(&tmp, &dst_full).await?;
    crate::stream::purge_shares_for_path(&core.db, &q.mount, &clean_rel, &user.root_dir).await;
    let meta = tokio::fs::metadata(&dst_full).await?;
    if meta.len() != body.len() as u64 {
        return Err(AppError::Internal("Saved file size verification mismatch".into()));
    }
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    Ok(Json(serde_json::json!({
        "ok": true,
        "path": clean_rel,
        "size": meta.len(),
        "mtime": mtime,
    })))
}
