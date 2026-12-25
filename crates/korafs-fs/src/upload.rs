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

async fn list_disk_chunks_async(part_dir: std::path::PathBuf, total: i64) -> Vec<i64> {
    if total <= 0 {
        return Vec::new();
    }
    tokio::task::spawn_blocking(move || {
        let mut out = Vec::new();
        let Ok(rd) = std::fs::read_dir(&part_dir) else {
            return out;
        };
        for ent in rd.flatten() {
            let name = ent.file_name();
            let Some(s) = name.to_str() else { continue };
            if let Some(stem) = s.strip_suffix(".ok")
                && let Ok(idx) = stem.parse::<i64>()
                && idx >= 0
                && idx < total
            {
                out.push(idx);
            }
        }
        out.sort_unstable();
        out
    })
    .await
    .unwrap_or_default()
}

fn write_chunk_and_mark(part_dir: &std::path::Path, idx: i64, offset: u64, data: &[u8]) -> std::io::Result<()> {
    // 若上传会话已被 abort_upload 销毁，禁止自动重建孤儿目录
    if !part_dir.is_dir() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "Upload session aborted or removed",
        ));
    }
    let data_bin = part_dir.join("data.bin");
    let file = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(&data_bin)?;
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
    std::fs::write(part_dir.join(format!("{idx:06}.ok")), b"")?;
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
        core.mounts.resolve_for_user(&q.mount, &q.path, &user.root_dir, user.readonly, user.can_access_hidden())?;
    if mount.readonly {
        return Err(AppError::Forbidden("当前账号仅有只读权限".into()));
    }
    if clean_rel.is_empty() {
        return Err(AppError::BadRequest("上传目标必须是有效文件路径".into()));
    }

    let mut overwritten = false;
    if dst_full.exists() {
        match q.conflict.trim().to_ascii_lowercase().as_str() {
            "overwrite" => {
                overwritten = true;
            }
            "skip" => {
                return Ok(Json(serde_json::json!({
                    "ok": true,
                    "skipped": true,
                    "path": clean_rel
                })));
            }
            "rename" => {
                clean_rel = next_available_rel_path(&core.mounts, &q.mount, &clean_rel, &user.root_dir, user.can_access_hidden())?;
                let (_, new_full, _) =
                    core.mounts.resolve_for_user(&q.mount, &clean_rel, &user.root_dir, user.readonly, user.can_access_hidden())?;
                dst_full = new_full;
            }
            _ => {
                return Err(AppError::Conflict("FILE_EXISTS".into()));
            }
        }
    }
    if dst_full.is_dir() {
        return Err(AppError::BadRequest("上传目标必须是有效文件路径".into()));
    }

    let size = body.len();
    let dst_write = dst_full.clone();
    tokio::task::spawn_blocking(move || -> std::io::Result<()> {
        if let Some(parent) = dst_write.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let tmp = dst_write.with_file_name(format!(".korafs_tmp_up_{}", uuid::Uuid::new_v4().simple()));
        if let Err(e) = std::fs::write(&tmp, &body) {
            let _ = std::fs::remove_file(&tmp);
            return Err(e);
        }
        if let Err(e) = std::fs::rename(&tmp, &dst_write) {
            let _ = std::fs::remove_file(&tmp);
            return Err(e);
        }
        Ok(())
    })
    .await
    .map_err(|e| AppError::Internal(e.to_string()))??;

    crate::ops::invalidate_dir_cache_for(&dst_full);
    core.emit_fs_change(&dst_full);
    if overwritten {
        korafs_core::db::purge_thumbs_for_path(&core.db, &core.config.media.thumbs_dir, &dst_full).await;
        crate::stream::purge_shares_for_path(&core.db, &mount.name, &clean_rel, &user.root_dir).await;
    }

    Ok(Json(serde_json::json!({
        "ok": true,
        "skipped": false,
        "path": clean_rel,
        "size": size
    })))
}

fn next_available_rel_path(
    mounts: &korafs_core::sandbox::MountTable,
    mount_name: &str,
    rel: &str,
    user_root: &str,
    allow_hidden: bool,
) -> Result<String, AppError> {
    let (parent_prefix, filename) = match rel.rsplit_once('/') {
        Some((p, n)) => (format!("{p}/"), n),
        None => (String::new(), rel),
    };
    let (stem, ext_dot) = match filename.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() => (s, format!(".{e}")),
        _ => (filename, String::new()),
    };
    for i in 1..=9999 {
        let candidate = format!("{parent_prefix}{stem} ({i}){ext_dot}");
        let (_, full, clean) = mounts.resolve_for_user(mount_name, &candidate, user_root, false, allow_hidden)?;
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
    let (mount, dst_full, mut clean_rel) = core.mounts.resolve_for_user(&req.mount, &req.path, &user.root_dir, user.readonly, user.can_access_hidden())?;
    if mount.readonly {
        return Err(AppError::Forbidden("当前账号仅有只读权限".into()));
    }
    if clean_rel.is_empty() {
        return Err(AppError::BadRequest("请指定有效的目标文件名".into()));
    }
    if tokio::fs::symlink_metadata(&dst_full)
        .await
        .is_ok_and(|m| m.is_dir())
    {
        return Err(AppError::BadRequest("目标路径是现有文件夹，无法覆盖上传".into()));
    }
    let now = chrono::Utc::now().timestamp();
    // 严格持久化已解析的规范挂载名（严禁原样落库 req.mount，防止 "dir:" 前缀注入）
    let stored_mount = if !user.root_dir.trim().is_empty() {
        format!("dir:{}", user.root_dir.trim())
    } else {
        mount.name.clone()
    };

    // 1. 优先恢复同一用户同一目标文件未过期的断点续传会话（若磁盘分片目录已丢失则清理陈旧会话）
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
        if tokio::fs::metadata(&part_dir).await.is_ok_and(|m| m.is_dir()) {
            let received_chunks = list_disk_chunks_async(part_dir, total_chunks).await;
            return Ok(Json(UploadSessionInfo {
                upload_id,
                final_path: clean_rel,
                skipped: false,
                total_chunks,
                chunk_size: row.get("chunk_size"),
                received_chunks,
            }));
        }
        let _ = sqlx::query("DELETE FROM upload_sessions WHERE id=?1")
            .bind(&upload_id)
            .execute(&core.db)
            .await;
    }

    // 2. 同名文件冲突检测与策略处理
    if tokio::fs::symlink_metadata(&dst_full).await.is_ok() {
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
                clean_rel = next_available_rel_path(&core.mounts, &mount.name, &clean_rel, &user.root_dir, user.can_access_hidden())?;
            }
            _ => {
                return Err(AppError::Conflict("FILE_EXISTS".into()));
            }
        }
    }

    const MAX_UPLOAD_SIZE: i64 = 1_099_511_627_776; // 1 TiB
    const MAX_CHUNKS: u64 = 32_768;
    if req.total_size < 0 || req.total_size > MAX_UPLOAD_SIZE {
        return Err(AppError::BadRequest("上传文件大小超出允许范围".into()));
    }
    let min_chunk_for_cap = if req.total_size > 0 {
        (req.total_size as u64).div_ceil(MAX_CHUNKS) as i64
    } else {
        256 * 1024
    };
    let chunk_size = req.chunk_size.max(min_chunk_for_cap).clamp(256 * 1024, 32 * 1024 * 1024);
    let total_chunks = if req.total_size == 0 {
        0
    } else {
        ((req.total_size as u64).div_ceil(chunk_size as u64) as i64).max(1)
    };
    let upload_id = uuid::Uuid::new_v4().to_string();
    let part_dir = mount.path.join(".korafs_uploads").join(&upload_id);
    tokio::fs::create_dir_all(&part_dir).await?;
    if let Err(e) = sqlx::query(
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
    .await
    {
        let _ = tokio::fs::remove_dir_all(&part_dir).await;
        return Err(e.into());
    }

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
    if uuid::Uuid::parse_str(&upload_id).is_err() {
        return Err(AppError::BadRequest("Invalid upload session ID".into()));
    }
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
    let (eff_mount, eff_root) = resolve_session_mount(&mount_col, &user)?;
    let received_chunks = if let Ok((mount, _, _)) = core.mounts.resolve_for_user(eff_mount, "", eff_root, true, false) {
        let part_dir = mount.path.join(".korafs_uploads").join(&upload_id);
        list_disk_chunks_async(part_dir, total_chunks).await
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

fn resolve_session_mount<'a>(mount_col: &'a str, user: &'a AuthUser) -> Result<(&'a str, &'a str), AppError> {
    if let Some(dir) = mount_col.strip_prefix("dir:") {
        if !user.is_admin() && user.root_dir.trim() != dir {
            return Err(AppError::Forbidden("上传会话目录与当前账号权限不匹配".into()));
        }
        Ok(("root", dir))
    } else {
        Ok((mount_col, user.root_dir.as_str()))
    }
}

pub async fn put_chunk(
    user: AuthUser,
    State(core): State<CoreState>,
    Path((upload_id, idx)): Path<(String, i64)>,
    body: Bytes,
) -> Result<Json<serde_json::Value>, AppError> {
    if user.readonly {
        return Err(AppError::Forbidden("当前账号仅有只读权限".into()));
    }
    if uuid::Uuid::parse_str(&upload_id).is_err() {
        return Err(AppError::BadRequest("Invalid upload session ID".into()));
    }
    let row = sqlx::query("SELECT user_id, mount, total_size, total_chunks, chunk_size, expires_at FROM upload_sessions WHERE id=?1")
        .bind(&upload_id)
        .fetch_optional(&core.db)
        .await?
        .ok_or_else(|| AppError::NotFound("Upload session not found".into()))?;
    let owner_id: i64 = row.get("user_id");
    if !user.is_admin() && owner_id != user.user_id {
        return Err(AppError::Forbidden("无权操作他人的上传会话".into()));
    }
    let expires_at: i64 = row.get("expires_at");
    if chrono::Utc::now().timestamp() > expires_at {
        return Err(AppError::NotFound("上传会话已过期，请重新上传".into()));
    }
    let total_size: i64 = row.get("total_size");
    let total: i64 = row.get("total_chunks");
    let chunk_size: i64 = row.get("chunk_size");
    if idx < 0 || idx >= total {
        return Err(AppError::BadRequest("Chunk out of range".into()));
    }
    let expected_len = if idx == total - 1 {
        total_size.saturating_sub(idx.saturating_mul(chunk_size))
    } else {
        chunk_size
    };
    if body.len() as i64 != expected_len {
        return Err(AppError::BadRequest(format!(
            "Chunk payload length mismatch (got {}, expected {})",
            body.len(),
            expected_len
        )));
    }

    let mount_col: String = row.get("mount");
    let (eff_mount, eff_root) = resolve_session_mount(&mount_col, &user)?;
    let (mount, _, _) = core.mounts.resolve_for_user(eff_mount, "", eff_root, user.readonly, user.can_access_hidden())?;
    if mount.readonly {
        return Err(AppError::Forbidden("当前账号仅有只读权限".into()));
    }
    let part_dir = mount.path.join(".korafs_uploads").join(&upload_id);

    // 按精确偏移直接并发写入单文件 data.bin 并落盘分片标记，单次阻塞池调用，complete 时 0 拷贝 rename
    let offset = (idx as u64).saturating_mul(chunk_size as u64);
    tokio::task::spawn_blocking(move || write_chunk_and_mark(&part_dir, idx, offset, &body))
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?
        .map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                AppError::NotFound("上传会话已被取消".into())
            } else {
                AppError::from(e)
            }
        })?;

    Ok(Json(serde_json::json!({ "ok": true, "chunk": idx })))
}

pub async fn complete_upload(
    user: AuthUser,
    State(core): State<CoreState>,
    Path(upload_id): Path<String>,
) -> Result<Json<serde_json::Value>, AppError> {
    if uuid::Uuid::parse_str(&upload_id).is_err() {
        return Err(AppError::BadRequest("Invalid upload session ID".into()));
    }
    let row = sqlx::query("SELECT user_id, mount, rel_path, total_size, total_chunks, expires_at FROM upload_sessions WHERE id=?1")
        .bind(&upload_id)
        .fetch_optional(&core.db)
        .await?
        .ok_or_else(|| AppError::NotFound("Upload session not found".into()))?;
    let owner_id: i64 = row.get("user_id");
    if !user.is_admin() && owner_id != user.user_id {
        return Err(AppError::Forbidden("无权提交他人的上传会话".into()));
    }
    let expires_at: i64 = row.get("expires_at");
    if chrono::Utc::now().timestamp() > expires_at {
        return Err(AppError::NotFound("上传会话已过期，请重新上传".into()));
    }
    let mount_col: String = row.get("mount");
    let rel_path: String = row.get("rel_path");
    let total_size: i64 = row.get("total_size");
    let total: i64 = row.get("total_chunks");

    let (eff_mount, eff_root) = resolve_session_mount(&mount_col, &user)?;
    let (mount, dst_full, _) = core.mounts.resolve_for_user(eff_mount, &rel_path, eff_root, user.readonly, user.can_access_hidden())?;
    if mount.readonly {
        return Err(AppError::Forbidden("当前账号仅有只读权限".into()));
    }
    let part_dir = mount.path.join(".korafs_uploads").join(&upload_id);
    let part_dir_move = part_dir.clone();
    let dst_move = dst_full.clone();
    let overwritten = tokio::task::spawn_blocking(move || -> Result<bool, AppError> {
        for idx in 0..total {
            if !part_dir_move.join(format!("{idx:06}.ok")).is_file() {
                return Err(AppError::BadRequest(format!("Missing chunk {idx}")));
            }
        }
        if let Some(p) = dst_move.parent() {
            std::fs::create_dir_all(p)?;
        }
        let existed = dst_move.exists();
        if total == 0 {
            std::fs::write(&dst_move, b"")?;
        } else {
            let data_bin = part_dir_move.join("data.bin");
            if !data_bin.is_file() {
                return Err(AppError::BadRequest("Upload data missing".into()));
            }
            if total_size >= 0 {
                let actual_len = std::fs::metadata(&data_bin)?.len();
                if actual_len < total_size as u64 {
                    return Err(AppError::BadRequest("Upload data truncated or incomplete".into()));
                }
                let f = std::fs::OpenOptions::new().write(true).open(&data_bin)?;
                f.set_len(total_size as u64)?;
            }
            std::fs::rename(&data_bin, &dst_move)?;
        }
        Ok(existed)
    })
    .await
    .map_err(|e| AppError::Internal(e.to_string()))??;

    // 临时分片目录异步清理，不阻塞 complete 响应（消除 99% 卡顿）
    tokio::spawn(async move {
        let _ = tokio::fs::remove_dir_all(&part_dir).await;
    });
    let _ = sqlx::query("DELETE FROM upload_sessions WHERE id=?1").bind(&upload_id).execute(&core.db).await;
    crate::ops::invalidate_dir_cache_for(&dst_full);
    core.emit_fs_change(&dst_full);
    if overwritten {
        crate::stream::purge_shares_for_path(&core.db, eff_mount, &rel_path, eff_root).await;
        korafs_core::db::purge_thumbs_for_path(&core.db, &core.config.media.thumbs_dir, &dst_full).await;
    }
    Ok(Json(serde_json::json!({ "ok": true, "path": rel_path })))
}

/// 取消上传或关闭网页时彻底清理上传残留分片与会话（支持 DELETE 与 Beacon POST）
pub async fn abort_upload(
    user: AuthUser,
    State(core): State<CoreState>,
    Path(upload_id): Path<String>,
) -> Result<Json<serde_json::Value>, AppError> {
    if user.readonly {
        return Err(AppError::Forbidden("当前账号仅有只读权限".into()));
    }
    if uuid::Uuid::parse_str(&upload_id).is_err() {
        return Err(AppError::BadRequest("Invalid upload session ID".into()));
    }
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
        let (eff_mount, eff_root) = resolve_session_mount(&mount_col, &user)?;
        if let Ok((mount, _, _)) = core.mounts.resolve_for_user(eff_mount, "", eff_root, true, false) {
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
    #[serde(default)]
    pub expected_version: Option<String>,
    #[serde(default)]
    pub expected_mtime: Option<i64>,
    #[serde(default, deserialize_with = "korafs_core::http_stream::deserialize_lenient_bool")]
    pub force: bool,
}

/// 供在线 Office / 表格 / Word / 文档编辑器原子写回二进制文件，并执行乐观锁与落盘大小/版本校验
pub async fn save_raw_binary(
    user: AuthUser,
    State(core): State<CoreState>,
    headers: axum::http::HeaderMap,
    Query(q): Query<SaveRawQuery>,
    body: Bytes,
) -> Result<Json<serde_json::Value>, AppError> {
    let (mount, dst_full, clean_rel) = core.mounts.resolve_for_user(&q.mount, &q.path, &user.root_dir, user.readonly, user.can_access_hidden())?;
    if mount.readonly {
        return Err(AppError::Forbidden("当前账号仅有只读权限".into()));
    }
    if clean_rel.is_empty() || dst_full.is_dir() {
        return Err(AppError::BadRequest("保存目标必须是有效文件路径".into()));
    }
    if !q.force {
        let hdr_ver = headers
            .get("x-expected-version")
            .or_else(|| headers.get(axum::http::header::IF_MATCH))
            .and_then(|v| v.to_str().ok())
            .map(|s| s.to_string());
        let exp_ver = q.expected_version.as_deref().or(hdr_ver.as_deref());
        crate::ops::verify_optimistic_lock(&dst_full, exp_ver, q.expected_mtime).await?;
    }
    if let Some(parent) = dst_full.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    let tmp = dst_full.with_file_name(format!(".korafs_tmp_save_{}", uuid::Uuid::new_v4().simple()));
    if let Err(e) = tokio::fs::write(&tmp, &body).await {
        let _ = tokio::fs::remove_file(&tmp).await;
        return Err(e.into());
    }
    if let Err(e) = tokio::fs::rename(&tmp, &dst_full).await {
        let _ = tokio::fs::remove_file(&tmp).await;
        return Err(e.into());
    }
    crate::ops::invalidate_dir_cache_for(&dst_full);
    core.emit_fs_change(&dst_full);
    crate::stream::purge_shares_for_path(&core.db, &mount.name, &clean_rel, &user.root_dir).await;
    korafs_core::db::purge_thumbs_for_path(&core.db, &core.config.media.thumbs_dir, &dst_full).await;
    let meta = tokio::fs::metadata(&dst_full).await?;
    if meta.len() != body.len() as u64 {
        return Err(AppError::Internal("Saved file size verification mismatch".into()));
    }
    let (version, mtime, size) = korafs_core::http_stream::file_version_info(&meta);
    Ok(Json(serde_json::json!({
        "ok": true,
        "path": clean_rel,
        "size": size,
        "mtime": mtime,
        "version": version,
    })))
}
