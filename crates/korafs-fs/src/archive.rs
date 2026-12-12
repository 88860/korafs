use axum::{
    body::Body,
    extract::{Path, Query, State},
    http::{header, StatusCode},
    response::Response,
    Json,
};
use korafs_auth::jwt::AuthUser;
use korafs_core::context::CoreState;
use korafs_core::error::AppError;
use serde::{Deserialize, Serialize};
use sqlx::Row;
use std::path::{Path as StdPath, PathBuf};
use std::process::Stdio;
use tokio::io::AsyncReadExt;
use tokio::process::Command;
use tokio_util::io::ReaderStream;
use tokio_util::sync::CancellationToken;

#[derive(Deserialize)]
pub struct ArchiveListQuery {
    pub mount: String,
    pub path: String,
    pub password: Option<String>,
}

#[derive(Serialize)]
pub struct ArchiveEntry {
    pub path: String,
    pub is_dir: bool,
    pub size: u64,
    pub packed_size: u64,
    pub encrypted: bool,
}

#[derive(Serialize)]
pub struct ArchiveListResp {
    pub encrypted: bool,
    pub entries: Vec<ArchiveEntry>,
}

fn classify_7z_error(raw: &str, had_pw: bool) -> AppError {
    let low = raw.to_ascii_lowercase();
    if low.contains("wrong password") || low.contains("can not open encrypted archive") || low.contains("cannot open encrypted archive") {
        if had_pw {
            return AppError::BadRequest("ARCHIVE_WRONG_PASSWORD: 密码错误，请重新输入".into());
        }
        return AppError::BadRequest("ARCHIVE_PASSWORD_REQUIRED: 该压缩包受密码保护，请输入解压密码".into());
    }
    if low.contains("headers error")
        || low.contains("unexpected end of archive")
        || low.contains("data error")
        || low.contains("crc failed")
        || low.contains("is not archive")
        || low.contains("cannot open the file as archive")
    {
        let reason = if low.contains("unexpected end") {
            "压缩包文件不完整（意外截断）"
        } else if low.contains("crc failed") || low.contains("data error") {
            "数据校验失败（CRC 损坏）"
        } else if low.contains("headers error") {
            "文件头损坏"
        } else {
            "文件已损坏或不是有效的压缩包格式"
        };
        return AppError::BadRequest(format!("ARCHIVE_CORRUPT: 解压失败：{}", reason));
    }
    let last_line = raw
        .lines()
        .rev()
        .map(str::trim)
        .find(|l| !l.is_empty() && !l.contains('/'))
        .unwrap_or("无法读取压缩包内容");
    AppError::BadRequest(format!("解压失败：{}", last_line))
}

pub async fn list_archive(
    user: AuthUser,
    State(core): State<CoreState>,
    Query(q): Query<ArchiveListQuery>,
) -> Result<Json<ArchiveListResp>, AppError> {
    let (_, full, _) = core.mounts.resolve_for_user(&q.mount, &q.path, &user.root_dir, user.readonly)?;
    let pw_str = q.password.as_deref().unwrap_or("");
    let mut cmd = Command::new(&core.config.media.sevenzip_bin);
    cmd.args(["l", "-slt", "-ba", "-y"]);
    cmd.arg(format!("-p{}", pw_str));
    cmd.arg(&full);
    let out = cmd.output().await.map_err(|e| AppError::Internal(e.to_string()))?;
    if !out.status.success() {
        let combined = format!("{}\n{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        return Err(classify_7z_error(&combined, !pw_str.is_empty()));
    }

    let mut entries = Vec::new();
    let mut archive_encrypted = false;
    let (mut cur_path, mut is_dir, mut size, mut packed, mut enc) = (String::new(), false, 0u64, 0u64, false);
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        if line.trim().is_empty() {
            if !cur_path.is_empty() {
                if enc {
                    archive_encrypted = true;
                }
                entries.push(ArchiveEntry {
                    path: std::mem::take(&mut cur_path),
                    is_dir,
                    size,
                    packed_size: packed,
                    encrypted: enc,
                });
                (is_dir, size, packed, enc) = (false, 0, 0, false);
            }
            continue;
        }
        if let Some((k, v)) = line.split_once(" = ") {
            match k.trim() {
                "Path" => cur_path = v.trim().to_string(),
                "Folder" => is_dir = v.trim() == "+",
                "Size" => size = v.trim().parse().unwrap_or(0),
                "Packed Size" => packed = v.trim().parse().unwrap_or(0),
                "Encrypted" => {
                    enc = v.trim() == "+";
                    if enc {
                        archive_encrypted = true;
                    }
                }
                _ => {}
            }
        }
    }
    if !cur_path.is_empty() {
        if enc {
            archive_encrypted = true;
        }
        entries.push(ArchiveEntry { path: cur_path, is_dir, size, packed_size: packed, encrypted: enc });
    }
    Ok(Json(ArchiveListResp { encrypted: archive_encrypted, entries }))
}

#[derive(Deserialize)]
pub struct ArchiveEntryQuery {
    pub mount: String,
    pub path: String,
    pub entry: String,
    pub password: Option<String>,
}

pub async fn read_archive_entry(
    user: AuthUser,
    State(core): State<CoreState>,
    Query(q): Query<ArchiveEntryQuery>,
) -> Result<Response, AppError> {
    if q.entry.contains("..") || q.entry.starts_with('/') || q.entry.starts_with('\\') || q.entry.contains('\0') {
        return Err(AppError::Forbidden("Invalid entry".into()));
    }
    let (_, full, _) = core.mounts.resolve_for_user(&q.mount, &q.path, &user.root_dir, user.readonly)?;
    let mut cmd = Command::new(&core.config.media.sevenzip_bin);
    cmd.kill_on_drop(true);
    cmd.args(["x", "-so", "-y"])
        .arg(format!("-p{}", q.password.as_deref().unwrap_or("")))
        .arg(&full)
        .arg(&q.entry);
    cmd.stdout(Stdio::piped()).stderr(Stdio::null());
    let mut child = cmd.spawn().map_err(|e| AppError::Internal(e.to_string()))?;
    let stdout = child.stdout.take().ok_or_else(|| AppError::Internal("Failed to open archive stream".into()))?;
    tokio::spawn(async move {
        let _ = child.wait().await;
    });
    let mime = mime_guess::from_path(&q.entry).first_or_octet_stream().to_string();
    Ok(Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, mime)
        .header("X-Content-Type-Options", "nosniff")
        .body(Body::from_stream(ReaderStream::new(stdout)))
        .unwrap())
}

fn default_conflict_overwrite() -> String { "overwrite".into() }

#[derive(Deserialize)]
pub struct ExtractReq {
    pub mount: String,
    pub archive_path: String,
    pub target_dir: String,
    pub password: Option<String>,
    #[serde(default = "default_conflict_overwrite")]
    pub conflict: String,
}

#[derive(Deserialize)]
pub struct CompressReq {
    pub mount: String,
    pub sources: Vec<String>,
    pub output_path: String,
    #[serde(default = "default_zip")]
    pub format: String,
    #[serde(default)]
    pub password: Option<String>,
}
fn default_zip() -> String { "zip".into() }

pub async fn extract_archive(
    user: AuthUser,
    State(core): State<CoreState>,
    Json(req): Json<ExtractReq>,
) -> Result<Json<serde_json::Value>, AppError> {
    let (mount, archive_full, _) = core.mounts.resolve_for_user(&req.mount, &req.archive_path, &user.root_dir, user.readonly)?;
    if mount.readonly {
        return Err(AppError::Forbidden("当前账号仅有只读权限".into()));
    }
    let (_, target_full, _) = core.mounts.resolve_for_user(&req.mount, &req.target_dir, &user.root_dir, user.readonly)?;

    // 启动异步解压前先快速校验压缩包头与密码是否正确（密码错误立即同步拦截，不启动无效后台任务）
    let pw = req.password.unwrap_or_default();
    let probe_out = Command::new(&core.config.media.sevenzip_bin)
        .args(["l", "-slt", "-ba", "-y"])
        .arg(format!("-p{}", pw))
        .arg(&archive_full)
        .output()
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?;
    if !probe_out.status.success() {
        let combined = format!("{}\n{}", String::from_utf8_lossy(&probe_out.stdout), String::from_utf8_lossy(&probe_out.stderr));
        return Err(classify_7z_error(&combined, !pw.is_empty()));
    }
    let probe_stdout = String::from_utf8_lossy(&probe_out.stdout);
    let has_encrypted_body = probe_stdout.lines().any(|l| l.trim() == "Encrypted = +");
    if has_encrypted_body && pw.is_empty() {
        return Err(AppError::BadRequest("ARCHIVE_PASSWORD_REQUIRED: 该压缩包受密码保护，请输入解压密码".into()));
    }
    if has_encrypted_body {
        // 进一步抽检首个加密小条目验证密码正确性
        let first_file = probe_stdout
            .split("\n\n")
            .find(|blk| blk.contains("Encrypted = +") && !blk.contains("Folder = +"))
            .and_then(|blk| blk.lines().find_map(|l| l.strip_prefix("Path = ").map(str::trim)));
        if let Some(entry_name) = first_file {
            let test_out = Command::new(&core.config.media.sevenzip_bin)
                .args(["t", "-y"])
                .arg(format!("-p{}", pw))
                .arg(&archive_full)
                .arg(entry_name)
                .output()
                .await
                .map_err(|e| AppError::Internal(e.to_string()))?;
            if !test_out.status.success() {
                let combined = format!("{}\n{}", String::from_utf8_lossy(&test_out.stdout), String::from_utf8_lossy(&test_out.stderr));
                return Err(classify_7z_error(&combined, true));
            }
        }
    }

    tokio::fs::create_dir_all(&target_full).await?;
    let fname = archive_full.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "压缩包".into());
    let task_id = create_task(&core, user.user_id, "extract", &format!("正在解压 {} (0%)", fname)).await?;
    let staging_dir = target_full.join(format!(".korafs_tmp_ext_{}", &task_id[..8]));
    tokio::fs::create_dir_all(&staging_dir).await?;

    let cancel = CancellationToken::new();
    core.task_tokens.insert(task_id.clone(), cancel.clone());
    let bin = core.config.media.sevenzip_bin.clone();
    let core_bg = core.clone();
    let tid = task_id.clone();
    let conflict = req.conflict.clone();

    tokio::spawn(async move {
        let mut cmd = Command::new(bin);
        cmd.kill_on_drop(true);
        cmd.args([
            "x",
            "-y",
            "-bb0",
            "-bso0",
            "-bsp1",
            "-mmt=on",
            &format!("-o{}", staging_dir.display()),
        ])
        .arg(format!("-p{}", pw))
        .arg(&archive_full);

        match run_7z_with_progress(cmd, &core_bg.db, &tid, &format!("正在解压 {}", fname), &cancel).await {
            Ok(()) if !cancel.is_cancelled() => {
                let move_res = commit_extracted_staging(&staging_dir, &target_full, &conflict).await;
                let _ = tokio::fs::remove_dir_all(&staging_dir).await;
                match move_res {
                    Ok(()) => update_task(&core_bg.db, &tid, "done", 100, &format!("解压完成：{}", fname)).await,
                    Err(_) => update_task(&core_bg.db, &tid, "failed", 0, &format!("解压失败：写入目标目录异常 ({})", fname)).await,
                }
            }
            Err(msg) if msg == "CANCELLED" || cancel.is_cancelled() => {
                let _ = tokio::fs::remove_dir_all(&staging_dir).await;
                update_task(&core_bg.db, &tid, "cancelled", 0, &format!("已取消解压并清理残留：{}", fname)).await;
            }
            Err(msg) => {
                let _ = tokio::fs::remove_dir_all(&staging_dir).await;
                let friendly = classify_7z_error(&msg, !pw.is_empty()).to_string();
                let clean = friendly
                    .trim_start_matches("ARCHIVE_WRONG_PASSWORD: ")
                    .trim_start_matches("ARCHIVE_PASSWORD_REQUIRED: ")
                    .trim_start_matches("ARCHIVE_CORRUPT: ");
                update_task(&core_bg.db, &tid, "failed", 0, clean).await;
            }
            _ => {
                let _ = tokio::fs::remove_dir_all(&staging_dir).await;
                update_task(&core_bg.db, &tid, "cancelled", 0, &format!("已取消解压并清理残留：{}", fname)).await;
            }
        }
        core_bg.task_tokens.remove(&tid);
    });
    Ok(Json(serde_json::json!({ "task_id": task_id })))
}

async fn strip_symlinks_recursive(root: &StdPath) -> std::io::Result<()> {
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let mut rd = tokio::fs::read_dir(&dir).await?;
        while let Some(ent) = rd.next_entry().await? {
            let Ok(ft) = ent.file_type().await else { continue };
            if ft.is_symlink() {
                let _ = tokio::fs::remove_file(ent.path()).await;
            } else if ft.is_dir() {
                stack.push(ent.path());
            }
        }
    }
    Ok(())
}

async fn commit_extracted_staging(staging: &StdPath, target: &StdPath, conflict: &str) -> std::io::Result<()> {
    strip_symlinks_recursive(staging).await?;
    let mut rd = tokio::fs::read_dir(staging).await?;
    while let Some(ent) = rd.next_entry().await? {
        let src = ent.path();
        let is_dir = ent.metadata().await.map(|m| m.is_dir()).unwrap_or(false);
        let mut dst = target.join(ent.file_name());
        if dst.exists() {
            match conflict {
                "skip" => continue,
                "rename" => {
                    dst = crate::ops::unique_non_conflicting_path(&dst, is_dir);
                }
                _ => {
                    if dst.is_dir() {
                        let _ = tokio::fs::remove_dir_all(&dst).await;
                    } else {
                        let _ = tokio::fs::remove_file(&dst).await;
                    }
                }
            }
        }
        tokio::fs::rename(src, dst).await?;
    }
    Ok(())
}

fn common_parent_dir(root: &StdPath, paths: &[PathBuf]) -> PathBuf {
    let Some(first_parent) = paths.first().and_then(|p| p.parent()) else {
        return root.to_path_buf();
    };
    let mut cur = first_parent.to_path_buf();
    while !paths.iter().all(|p| p.starts_with(&cur)) {
        let Some(next) = cur.parent() else { break };
        cur = next.to_path_buf();
    }
    if cur.starts_with(root) { cur } else { root.to_path_buf() }
}

pub async fn compress_archive(
    user: AuthUser,
    State(core): State<CoreState>,
    Json(req): Json<CompressReq>,
) -> Result<Json<serde_json::Value>, AppError> {
    if req.sources.is_empty() {
        return Err(AppError::BadRequest("未选择需要压缩的文件或目录".into()));
    }
    let (mount, raw_out_full, _) = core.mounts.resolve_for_user(&req.mount, &req.output_path, &user.root_dir, user.readonly)?;
    if mount.readonly {
        return Err(AppError::Forbidden("当前账号仅有只读权限".into()));
    }

    let ext = if req.format == "7z" { "7z" } else { "zip" };
    let out_full = if raw_out_full.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case(ext)) {
        raw_out_full
    } else {
        PathBuf::from(format!("{}.{}", raw_out_full.display(), ext))
    };
    if let Some(parent) = out_full.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }

    let mut srcs = Vec::new();
    for s in &req.sources {
        let (_, p, _) = core.mounts.resolve_for_user(&req.mount, s, &user.root_dir, user.readonly)?;
        if !p.exists() {
            return Err(AppError::NotFound("待压缩的目标不存在".into()));
        }
        srcs.push(p);
    }

    let canon_root = mount.path.canonicalize().unwrap_or_else(|_| mount.path.clone());
    let mut scan_stack: Vec<PathBuf> = srcs.clone();
    while let Some(cur) = scan_stack.pop() {
        let Ok(meta) = tokio::fs::symlink_metadata(&cur).await else { continue };
        if meta.file_type().is_symlink() {
            let ok = cur.canonicalize().map(|c| c.starts_with(&canon_root)).unwrap_or(false);
            if !ok {
                return Err(AppError::Forbidden("包含指向权限目录之外的软链接，拒绝压缩".into()));
            }
        } else if meta.is_dir()
            && let Ok(mut rd) = tokio::fs::read_dir(&cur).await
        {
            while let Ok(Some(ent)) = rd.next_entry().await {
                scan_stack.push(ent.path());
            }
        }
    }
    let work_dir = common_parent_dir(&canon_root, &srcs);
    let rel_srcs: Vec<String> = srcs
        .iter()
        .map(|p| {
            p.strip_prefix(&work_dir)
                .map(|r| r.to_string_lossy().replace('\\', "/"))
                .unwrap_or_else(|_| p.to_string_lossy().into_owned())
        })
        .collect();

    let out_label = out_full.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "archive".into());
    let task_id = create_task(&core, user.user_id, "compress", &format!("正在压缩 {} (0%)", out_label)).await?;
    let tmp_out = out_full.with_file_name(format!(".korafs_tmp_{}.{}", &task_id[..8], ext));
    let cancel = CancellationToken::new();
    core.task_tokens.insert(task_id.clone(), cancel.clone());
    let bin = core.config.media.sevenzip_bin.clone();
    let core_bg = core.clone();
    let tid = task_id.clone();
    let format = req.format.clone();
    let password = req.password.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(String::from);

    tokio::spawn(async move {
        let mut cmd = Command::new(bin);
        cmd.kill_on_drop(true);
        cmd.current_dir(&work_dir);
        cmd.args(["a", "-y", "-bb0", "-bso0", "-bsp1", "-mmt=on"]);
        if format == "7z" {
            cmd.args(["-t7z", "-mx=1"]);
            if let Some(ref pw) = password {
                cmd.arg(format!("-p{}", pw));
                cmd.arg("-mhe=on");
            }
        } else {
            cmd.args(["-tzip", "-mx=1"]);
            if let Some(ref pw) = password {
                cmd.arg(format!("-p{}", pw));
                cmd.arg("-mem=AES256");
            }
        }
        let tmp_out_arg = tmp_out.to_string_lossy().trim_start_matches(r"\?").to_string();
        cmd.arg("--").arg(&tmp_out_arg);
        for s in &rel_srcs {
            cmd.arg(s);
        }

        match run_7z_with_progress(cmd, &core_bg.db, &tid, &format!("正在压缩 {}", out_label), &cancel).await {
            Ok(()) if !cancel.is_cancelled() => {
                if out_full.exists() {
                    let _ = tokio::fs::remove_file(&out_full).await;
                }
                match tokio::fs::rename(&tmp_out, &out_full).await {
                    Ok(()) => update_task(&core_bg.db, &tid, "done", 100, &format!("压缩完成：{}", out_label)).await,
                    Err(e) => {
                        tracing::warn!("compress rename failed for {}: {}", out_label, e);
                        let _ = tokio::fs::remove_file(&tmp_out).await;
                        update_task(&core_bg.db, &tid, "failed", 0, &format!("保存压缩包失败：{}", out_label)).await;
                    }
                }
            }
            Err(msg) if msg == "CANCELLED" || cancel.is_cancelled() => {
                let _ = tokio::fs::remove_file(&tmp_out).await;
                update_task(&core_bg.db, &tid, "cancelled", 0, &format!("已取消压缩并清理残留：{}", out_label)).await;
            }
            Err(msg) => {
                tracing::warn!("7z compress failed for {} ({}): {}", out_label, format, msg.trim());
                let _ = tokio::fs::remove_file(&tmp_out).await;
                update_task(&core_bg.db, &tid, "failed", 0, &format!("压缩失败：{}", out_label)).await;
            }
            _ => {
                let _ = tokio::fs::remove_file(&tmp_out).await;
                update_task(&core_bg.db, &tid, "cancelled", 0, &format!("已取消压缩并清理残留：{}", out_label)).await;
            }
        }
        core_bg.task_tokens.remove(&tid);
    });
    Ok(Json(serde_json::json!({ "task_id": task_id })))
}

async fn run_7z_with_progress(
    mut cmd: Command,
    db: &sqlx::SqlitePool,
    tid: &str,
    prefix: &str,
    cancel: &CancellationToken,
) -> Result<(), String> {
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(|e| format!("启动 7z 失败: {}", e))?;
    let mut stdout = child.stdout.take();
    let mut stderr = child.stderr.take();

    let err_task = tokio::spawn(async move {
        let mut err_buf = Vec::new();
        if let Some(ref mut se) = stderr {
            let _ = se.read_to_end(&mut err_buf).await;
        }
        String::from_utf8_lossy(&err_buf).into_owned()
    });

    let mut last_pct: i64 = -1;
    let mut last_flush = std::time::Instant::now() - std::time::Duration::from_secs(2);
    if let Some(ref mut so) = stdout {
        let mut buf = [0u8; 512];
        let mut tail = String::new();
        loop {
            let read_res = tokio::select! {
                _ = cancel.cancelled() => {
                    let _ = child.kill().await;
                    let _ = child.wait().await;
                    return Err("CANCELLED".into());
                }
                r = so.read(&mut buf) => r,
            };
            let Ok(n) = read_res else { break };
            if n == 0 {
                break;
            }
            tail.push_str(&String::from_utf8_lossy(&buf[..n]));
            if tail.len() > 256 {
                let cut = tail.len() - 128;
                let cut_char = tail.char_indices().find(|(i, _)| *i >= cut).map(|(i, _)| i).unwrap_or(0);
                tail = tail[cut_char..].to_string();
            }
            if let Some(pct) = parse_last_percent(&tail) {
                let capped = pct.clamp(0, 99);
                if capped > last_pct && (last_flush.elapsed().as_millis() >= 350 || capped - last_pct >= 5) {
                    last_pct = capped;
                    last_flush = std::time::Instant::now();
                    update_task(db, tid, "running", capped, &format!("{} ({}%)", prefix, capped)).await;
                }
            }
        }
    }

    let status = tokio::select! {
        _ = cancel.cancelled() => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            return Err("CANCELLED".into());
        }
        s = child.wait() => s.map_err(|e| e.to_string())?,
    };
    let err_text = err_task.await.unwrap_or_default();
    if status.success() {
        Ok(())
    } else {
        Err(err_text)
    }
}

fn parse_last_percent(text: &str) -> Option<i64> {
    let bytes = text.as_bytes();
    for (idx, &b) in bytes.iter().enumerate().rev() {
        if b == b'%' && idx > 0 {
            let mut start = idx;
            while start > 0 && bytes[start - 1].is_ascii_digit() && idx - start < 3 {
                start -= 1;
            }
            if start < idx
                && (start == 0 || !bytes[start - 1].is_ascii_digit())
                && let Ok(val) = text[start..idx].parse::<i64>()
                && val <= 100
            {
                return Some(val);
            }
        }
    }
    None
}

pub async fn list_tasks(user: AuthUser, State(core): State<CoreState>) -> Result<Json<Vec<serde_json::Value>>, AppError> {
    if user.readonly {
        return Ok(Json(vec![]));
    }
    let cutoff = chrono::Utc::now().timestamp() - 600;
    let rows = if user.is_admin() {
        sqlx::query(
            "SELECT id, user_id, kind, status, progress, message, updated_at FROM tasks WHERE status='running' OR updated_at >= ?1 ORDER BY CASE WHEN status='running' THEN 0 ELSE 1 END, updated_at DESC LIMIT 20",
        )
        .bind(cutoff)
        .fetch_all(&core.db)
        .await?
    } else {
        sqlx::query(
            "SELECT id, user_id, kind, status, progress, message, updated_at FROM tasks WHERE user_id = ?1 AND (status='running' OR updated_at >= ?2) ORDER BY CASE WHEN status='running' THEN 0 ELSE 1 END, updated_at DESC LIMIT 20",
        )
        .bind(user.user_id)
        .bind(cutoff)
        .fetch_all(&core.db)
        .await?
    };

    Ok(Json(
        rows.into_iter()
            .map(|row| {
                let id: String = row.get("id");
                let status: String = row.get("status");
                serde_json::json!({
                    "id": id,
                    "user_id": row.get::<i64, _>("user_id"),
                    "kind": row.get::<String, _>("kind"),
                    "status": status,
                    "cancellable": status == "running" && core.task_tokens.contains_key(&id),
                    "progress": row.get::<i64, _>("progress"),
                    "message": row.get::<String, _>("message"),
                    "updated_at": row.get::<i64, _>("updated_at"),
                })
            })
            .collect(),
    ))
}

pub async fn get_task(user: AuthUser, State(core): State<CoreState>, Path(id): Path<String>) -> Result<Json<serde_json::Value>, AppError> {
    if user.readonly {
        return Err(AppError::Forbidden("只读账号无权访问后台写任务".into()));
    }
    let row = if user.is_admin() {
        sqlx::query("SELECT id, user_id, kind, status, progress, message FROM tasks WHERE id=?1")
            .bind(&id)
            .fetch_optional(&core.db)
            .await?
    } else {
        sqlx::query("SELECT id, user_id, kind, status, progress, message FROM tasks WHERE id=?1 AND user_id=?2")
            .bind(&id)
            .bind(user.user_id)
            .fetch_optional(&core.db)
            .await?
    }
    .ok_or_else(|| AppError::NotFound("Task not found".into()))?;
    let status: String = row.get("status");
    Ok(Json(serde_json::json!({
        "id": row.get::<String, _>("id"),
        "user_id": row.get::<i64, _>("user_id"),
        "kind": row.get::<String, _>("kind"),
        "status": status,
        "cancellable": status == "running" && core.task_tokens.contains_key(&id),
        "progress": row.get::<i64, _>("progress"),
        "message": row.get::<String, _>("message"),
    })))
}

pub async fn cancel_task(
    user: AuthUser,
    State(core): State<CoreState>,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, AppError> {
    if user.readonly {
        return Err(AppError::Forbidden("当前账号仅有只读权限".into()));
    }
    let owner_id: i64 = sqlx::query_scalar("SELECT user_id FROM tasks WHERE id=?1")
        .bind(&id)
        .fetch_optional(&core.db)
        .await?
        .ok_or_else(|| AppError::NotFound("Task not found".into()))?;
    if !user.is_admin() && owner_id != user.user_id {
        return Err(AppError::Forbidden("无权操作他人的后台任务".into()));
    }
    if let Some((_, tok)) = core.task_tokens.remove(&id) {
        tok.cancel();
        return Ok(Json(serde_json::json!({ "ok": true })));
    }
    update_task(&core.db, &id, "cancelled", 0, "任务已取消").await;
    Ok(Json(serde_json::json!({ "ok": true })))
}

pub async fn cleanup_stale_tasks(db: &sqlx::SqlitePool, mounts: &korafs_core::sandbox::MountTable) {
    let _ = sqlx::query("UPDATE tasks SET status='failed', message='服务重启前任务已中断' WHERE status='running'")
        .execute(db)
        .await;

    for m in mounts.list_mounts() {
        let root = m.path;
        let _ = tokio::task::spawn_blocking(move || remove_stale_tmp_artifacts(&root, 4, 0)).await;
    }
}

pub fn remove_stale_tmp_artifacts(dir: &StdPath, depth: usize, min_age_secs: u64) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    let now_sys = std::time::SystemTime::now();
    for entry in rd.flatten() {
        let path = entry.path();
        if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
            if name.starts_with(".korafs_tmp_") || name.starts_with(".korafs_trash_") {
                let old_enough = if min_age_secs == 0 {
                    true
                } else {
                    entry
                        .metadata()
                        .ok()
                        .and_then(|m| m.modified().ok())
                        .and_then(|t| now_sys.duration_since(t).ok())
                        .is_some_and(|d| d.as_secs() >= min_age_secs)
                };
                if old_enough {
                    if path.is_dir() {
                        let _ = std::fs::remove_dir_all(&path);
                    } else {
                        let _ = std::fs::remove_file(&path);
                    }
                }
                continue;
            }
            if depth > 0 && path.is_dir() && !name.starts_with('.') {
                remove_stale_tmp_artifacts(&path, depth - 1, min_age_secs);
            }
        }
    }
}

async fn create_task(core: &CoreState, user_id: i64, kind: &str, msg: &str) -> Result<String, AppError> {
    let id = uuid::Uuid::new_v4().to_string();
    let now = chrono::Utc::now().timestamp();
    sqlx::query("INSERT INTO tasks (id, user_id, kind, status, progress, message, created_at, updated_at) VALUES (?1,?2,?3,'running',0,?4,?5,?5)")
        .bind(&id)
        .bind(user_id)
        .bind(kind)
        .bind(msg)
        .bind(now)
        .execute(&core.db)
        .await?;
    Ok(id)
}

async fn update_task(db: &sqlx::SqlitePool, id: &str, status: &str, progress: i64, msg: &str) {
    let _ = sqlx::query("UPDATE tasks SET status=?1, progress=?2, message=?3, updated_at=?4 WHERE id=?5")
        .bind(status)
        .bind(progress)
        .bind(msg)
        .bind(chrono::Utc::now().timestamp())
        .bind(id)
        .execute(db)
        .await;
}
