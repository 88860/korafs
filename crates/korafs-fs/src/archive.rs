use crate::tasks::{create_task, update_task};
use axum::{
    extract::{Query, State},
    http::HeaderMap,
    Json,
};
use korafs_auth::jwt::AuthUser;
use korafs_core::context::CoreState;
use korafs_core::error::AppError;
use serde::{Deserialize, Serialize};
use std::path::{Path as StdPath, PathBuf};
use std::process::Stdio;
use tokio::io::AsyncReadExt;
use tokio::process::Command;
use tokio_util::sync::CancellationToken;

#[derive(Deserialize)]
pub struct ArchiveListQuery {
    pub mount: String,
    pub path: String,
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

pub(crate) fn resolve_sevenzip_bin(configured: &str) -> Result<String, AppError> {
    static SZ_CACHE: std::sync::Mutex<Option<(String, String)>> = std::sync::Mutex::new(None);
    let trimmed = configured.trim();
    if let Ok(guard) = SZ_CACHE.lock()
        && let Some((ref key, ref val)) = *guard
        && key == trimmed
    {
        return Ok(val.clone());
    }
    let mut candidates: Vec<&str> = Vec::new();
    if !trimmed.is_empty() {
        candidates.push(trimmed);
    }
    for fallback in ["7z", "7zz", "7za", "/usr/bin/7z", "/usr/bin/7zz", "/usr/bin/7za", "/usr/local/bin/7z"] {
        if !candidates.contains(&fallback) {
            candidates.push(fallback);
        }
    }
    let path_env = std::env::var_os("PATH");
    for cand in candidates {
        let cp = StdPath::new(cand);
        let found = if cp.is_absolute() || cand.contains('/') {
            cp.is_file().then(|| cand.to_string())
        } else {
            path_env.as_ref().and_then(|paths| {
                std::env::split_paths(paths).find_map(|dir| {
                    let full = dir.join(cand);
                    full.is_file().then(|| full.to_string_lossy().into_owned())
                })
            })
        };
        if let Some(bin) = found {
            if let Ok(mut guard) = SZ_CACHE.lock() {
                *guard = Some((trimmed.to_string(), bin.clone()));
            }
            return Ok(bin);
        }
    }
    Err(AppError::Internal("未找到 7z 压缩组件，请先安装 7zip 或 p7zip-full".into()))
}

fn format_compress_error(out_label: &str, raw: &str) -> String {
    let low = raw.to_ascii_lowercase();
    if low.contains("permission denied") || low.contains("access is denied") {
        return format!("压缩失败（目录或文件无权限）：{out_label}");
    }
    if low.contains("no such file or directory") && low.contains("启动 7z 失败") {
        return format!("压缩失败（未安装 7z 组件）：{out_label}");
    }
    if low.contains("no space left on device") {
        return format!("压缩失败（磁盘空间不足）：{out_label}");
    }
    let detail = raw
        .lines()
        .rev()
        .map(str::trim)
        .find(|l| !l.is_empty() && !l.starts_with("System ERROR:"))
        .unwrap_or("");
    if detail.is_empty() {
        format!("压缩失败：{out_label}")
    } else {
        let short: String = detail.chars().take(80).collect();
        format!("压缩失败（{short}）：{out_label}")
    }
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
        return AppError::BadRequest(format!("ARCHIVE_CORRUPT: 解压失败：{reason}"));
    }
    let last_line = raw
        .lines()
        .rev()
        .map(str::trim)
        .find(|l| !l.is_empty() && !l.contains('/'))
        .unwrap_or("无法读取压缩包内容");
    AppError::BadRequest(format!("解压失败：{last_line}"))
}

pub async fn list_archive(
    user: AuthUser,
    headers: HeaderMap,
    State(core): State<CoreState>,
    Query(q): Query<ArchiveListQuery>,
) -> Result<Json<ArchiveListResp>, AppError> {
    let (_, full, _) = core.mounts.resolve_for_user(&q.mount, &q.path, &user.root_dir, user.readonly, user.can_access_hidden())?;
    let pw_owned = headers
        .get("x-archive-password-b64")
        .and_then(|v| v.to_str().ok())
        .and_then(|b64| {
            use base64::Engine;
            base64::engine::general_purpose::STANDARD
                .decode(b64.trim())
                .ok()
                .and_then(|b| String::from_utf8(b).ok())
        })
        .unwrap_or_default();
    let pw_str = pw_owned.as_str();
    let bin = resolve_sevenzip_bin(&core.config.media.sevenzip_bin)?;
    let mut cmd = Command::new(&bin);
    cmd.kill_on_drop(true).stdin(Stdio::null());
    cmd.args(["l", "-slt", "-ba", "-y"]);
    cmd.arg(format!("-p{pw_str}"));
    cmd.arg("--").arg(&full);
    let (status, stdout, stderr) = run_7z_capture_bounded(
        cmd,
        std::time::Duration::from_secs(15),
        64 * 1024 * 1024,
    )
    .await
    .map_err(|msg| {
        if msg == "TIMEOUT" {
            AppError::BadRequest("读取压缩包目录超时".into())
        } else if msg == "TOO_LARGE" {
            AppError::BadRequest("压缩包目录元数据超出安全上限".into())
        } else {
            AppError::Internal(msg)
        }
    })?;
    if !status.success() {
        let combined = format!("{stdout}\n{stderr}");
        return Err(classify_7z_error(&combined, !pw_str.is_empty()));
    }

    let mut entries = Vec::new();
    let mut archive_encrypted = false;
    let (mut cur_path, mut is_dir, mut size, mut packed, mut enc) = (String::new(), false, 0u64, 0u64, false);
    const MAX_LIST_ENTRIES: usize = 200_000;
    for line in stdout.lines() {
        if line.trim().is_empty() {
            if !cur_path.is_empty() {
                if enc {
                    archive_encrypted = true;
                }
                if entries.len() >= MAX_LIST_ENTRIES {
                    cur_path.clear();
                    break;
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
    } else if entries.is_empty() {
        // 仅针对单流压缩格式按外层文件名推导内部条目（空 .zip/.7z 保持空列表）
        let fname = full.file_name().and_then(|n| n.to_str()).unwrap_or("archive");
        let low = fname.to_ascii_lowercase();
        let is_single_stream = [".gz", ".bz2", ".xz", ".zst", ".lzma", ".tgz", ".tbz2", ".txz", ".tzst"]
            .iter()
            .any(|ext| low.ends_with(ext));
        if is_single_stream {
            let inner = if low.ends_with(".tgz") || low.ends_with(".tbz2") || low.ends_with(".txz") || low.ends_with(".tzst") {
                let dot = fname.rfind('.').unwrap_or(fname.len());
                format!("{}.tar", &fname[..dot])
            } else if let Some(dot) = fname.rfind('.') {
                if dot > 0 { fname[..dot].to_string() } else { fname.to_string() }
            } else {
                fname.to_string()
            };
            let fallback_packed = tokio::fs::metadata(&full).await.map(|m| m.len()).unwrap_or(0);
            entries.push(ArchiveEntry {
                path: inner,
                is_dir: false,
                size,
                packed_size: if packed > 0 { packed } else { fallback_packed },
                encrypted: enc,
            });
        }
    }
    Ok(Json(ArchiveListResp { encrypted: archive_encrypted, entries }))
}

#[derive(Deserialize)]
pub struct ExtractReq {
    pub mount: String,
    pub archive_path: String,
    pub target_dir: String,
    pub password: Option<String>,
    #[serde(default = "crate::ops::default_conflict_overwrite")]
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
    #[serde(default = "default_level")]
    pub level: String,
}
fn default_zip() -> String { "zip".into() }
fn default_level() -> String { "fast".into() }

#[derive(Clone, Copy)]
enum ArchiveFormat {
    Zip,
    SevenZ,
    Tar,
    TarGz,
    TarBz2,
    TarXz,
    Wim,
    Gz,
    Bz2,
    Xz,
}

impl ArchiveFormat {
    fn parse(raw: &str, multi_or_dir: bool) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "7z" => Self::SevenZ,
            "tar" => Self::Tar,
            "tar.gz" | "tgz" => Self::TarGz,
            "tar.bz2" | "tbz2" => Self::TarBz2,
            "tar.xz" | "txz" => Self::TarXz,
            "wim" => Self::Wim,
            "gz" | "gzip" => if multi_or_dir { Self::TarGz } else { Self::Gz },
            "bz2" | "bzip2" => if multi_or_dir { Self::TarBz2 } else { Self::Bz2 },
            "xz" => if multi_or_dir { Self::TarXz } else { Self::Xz },
            _ => Self::Zip,
        }
    }

    fn ext(self) -> &'static str {
        match self {
            Self::Zip => "zip",
            Self::SevenZ => "7z",
            Self::Tar => "tar",
            Self::TarGz => "tar.gz",
            Self::TarBz2 => "tar.bz2",
            Self::TarXz => "tar.xz",
            Self::Wim => "wim",
            Self::Gz => "gz",
            Self::Bz2 => "bz2",
            Self::Xz => "xz",
        }
    }

    fn stage2_flag(self) -> Option<&'static str> {
        match self {
            Self::TarGz => Some("-tgzip"),
            Self::TarBz2 => Some("-tbzip2"),
            Self::TarXz => Some("-txz"),
            _ => None,
        }
    }
}

fn mx_flag(level: &str) -> &'static str {
    match level.trim().to_ascii_lowercase().as_str() {
        "normal" | "standard" => "-mx=5",
        "max" | "ultra" => "-mx=9",
        _ => "-mx=1",
    }
}

pub async fn extract_archive(
    user: AuthUser,
    State(core): State<CoreState>,
    Json(req): Json<ExtractReq>,
) -> Result<Json<serde_json::Value>, AppError> {
    let (mount, archive_full, _) = core.mounts.resolve_for_user(&req.mount, &req.archive_path, &user.root_dir, user.readonly, user.can_access_hidden())?;
    if mount.readonly {
        return Err(AppError::Forbidden("当前账号仅有只读权限".into()));
    }
    let (_, target_full, _) = core.mounts.resolve_for_user(&req.mount, &req.target_dir, &user.root_dir, user.readonly, user.can_access_hidden())?;

    let bin = resolve_sevenzip_bin(&core.config.media.sevenzip_bin)?;
    let pw = req.password.unwrap_or_default();
    let max_extract_gb = core.config.media.max_extract_gb.max(1);
    let max_extract_bytes = max_extract_gb.saturating_mul(1024 * 1024 * 1024);
    // 对全部受支持压缩格式统一执行安全预检（防 Zip-Slip / 软硬链逃逸 / 炸弹 / 条目数超限 / 加密校验），超时严格 fail-closed
    {
        let probe_stdout = preflight_7z_archive(&bin, &archive_full, &pw, max_extract_bytes, max_extract_gb).await?;
        let has_encrypted_body = probe_stdout.lines().any(|l| l.trim() == "Encrypted = +");
        if has_encrypted_body && pw.is_empty() {
            return Err(AppError::BadRequest("ARCHIVE_PASSWORD_REQUIRED: 该压缩包受密码保护，请输入解压密码".into()));
        }
        if has_encrypted_body {
            let first_file = probe_stdout
                .split("\n\n")
                .find(|blk| blk.contains("Encrypted = +") && !blk.contains("Folder = +"))
                .and_then(|blk| blk.lines().find_map(|l| l.strip_prefix("Path = ").map(str::trim)));
            if let Some(entry_name) = first_file
                && !entry_name.starts_with('@')
                && !entry_name.starts_with('-')
            {
                let mut test_cmd = Command::new(&bin);
                test_cmd.kill_on_drop(true).stdin(Stdio::null());
                test_cmd
                    .args(["t", "-y"])
                    .arg(format!("-p{pw}"))
                    .arg("--")
                    .arg(&archive_full)
                    .arg(entry_name);
                if let Ok(Ok(test_out)) = tokio::time::timeout(
                    std::time::Duration::from_millis(3000),
                    test_cmd.output(),
                )
                .await
                    && !test_out.status.success()
                {
                    let combined = format!("{}\n{}", String::from_utf8_lossy(&test_out.stdout), String::from_utf8_lossy(&test_out.stderr));
                    return Err(classify_7z_error(&combined, true));
                }
            }
        }
    }

    tokio::fs::create_dir_all(&target_full).await?;
    let fname = archive_full.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "压缩包".into());
    let task_id = create_task(&core, user.user_id, "extract", &format!("正在解压 {fname} (0%)")).await?;
    let staging_dir = target_full.join(format!(".korafs_tmp_ext_{}", &task_id[..8]));
    tokio::fs::create_dir_all(&staging_dir).await?;

    let cancel = CancellationToken::new();
    core.task_tokens.insert(task_id.clone(), cancel.clone());
    let core_bg = core.clone();
    let tid = task_id.clone();
    let conflict = req.conflict.clone();
    let allow_hidden = user.can_access_hidden();

    tokio::spawn(async move {
        let mut guard = crate::tasks::TaskCleanupGuard::new(core_bg.clone(), tid.clone());
        let mut out_arg = std::ffi::OsString::from("-o");
        out_arg.push(&staging_dir);
        let mut cmd = Command::new(&bin);
        cmd.kill_on_drop(true);
        cmd.args(["x", "-y", "-bb0", "-bso0", "-bsp1", "-mmt=on"])
            .arg(&out_arg)
            .arg(format!("-p{pw}"))
            .arg("--")
            .arg(&archive_full);

        match run_7z_with_progress(
            cmd,
            &core_bg.db,
            &tid,
            &format!("正在解压 {fname}"),
            &cancel,
            Some((&staging_dir, max_extract_bytes)),
        )
        .await
        {
            Ok(()) if !cancel.is_cancelled() => {
                let low_fn = fname.to_ascii_lowercase();
                let is_tarball = low_fn.ends_with(".tar.gz")
                    || low_fn.ends_with(".tgz")
                    || low_fn.ends_with(".tar.bz2")
                    || low_fn.ends_with(".tbz2")
                    || low_fn.ends_with(".tar.xz")
                    || low_fn.ends_with(".txz")
                    || low_fn.ends_with(".tar.zst")
                    || low_fn.ends_with(".tzst");
                let mut stage2_err: Option<String> = None;
                if is_tarball
                    && let Ok(mut rd) = tokio::fs::read_dir(&staging_dir).await
                {
                    let mut staged_items = Vec::new();
                    while let Ok(Some(ent)) = rd.next_entry().await {
                        staged_items.push(ent.path());
                    }
                    if staged_items.len() == 1
                        && tokio::fs::metadata(&staged_items[0]).await.is_ok_and(|m| m.is_file())
                    {
                        let inner_orig = staged_items[0].clone();
                        let inner_tar = target_full.join(format!(".korafs_tmp_tar_{}", &tid[..8]));
                        if tokio::fs::rename(&inner_orig, &inner_tar).await.is_ok() {
                            if let Err(e) = preflight_7z_archive(&bin, &inner_tar, "", max_extract_bytes, max_extract_gb).await {
                                stage2_err = Some(e.to_string());
                            } else {
                                let mut cmd2 = Command::new(&bin);
                                cmd2.kill_on_drop(true).stdin(Stdio::null());
                                cmd2.args(["x", "-y", "-bb0", "-bso0", "-bsp1"])
                                    .arg(&out_arg)
                                    .arg("--")
                                    .arg(&inner_tar);
                                match run_7z_with_progress(
                                    cmd2,
                                    &core_bg.db,
                                    &tid,
                                    &format!("正在解包 {fname}"),
                                    &cancel,
                                    Some((&staging_dir, max_extract_bytes)),
                                )
                                .await
                                {
                                    Ok(()) => {}
                                    Err(msg) if msg == "CANCELLED" || cancel.is_cancelled() => {}
                                    Err(msg) if msg == "SIZE_LIMIT" => {
                                        stage2_err = Some(format!("解压失败：实际体积超出安全上限或磁盘空间不足 ({max_extract_gb} GB)"));
                                    }
                                    Err(msg) => {
                                        stage2_err = Some(classify_7z_error(&msg, false).to_string());
                                    }
                                }
                            }
                            let _ = tokio::fs::remove_file(&inner_tar).await;
                        }
                    }
                }
                if let Some(err_msg) = stage2_err {
                    let _ = tokio::fs::remove_dir_all(&staging_dir).await;
                    update_task(&core_bg.db, &tid, "failed", 0, &err_msg).await;
                } else if cancel.is_cancelled() {
                    let _ = tokio::fs::remove_dir_all(&staging_dir).await;
                    update_task(&core_bg.db, &tid, "cancelled", 0, &format!("已取消解压并清理残留：{fname}")).await;
                } else {
                    let move_res = commit_extracted_staging(&staging_dir, &target_full, &conflict, allow_hidden, max_extract_bytes).await;
                    let _ = tokio::fs::remove_dir_all(&staging_dir).await;
                    crate::ops::invalidate_dir_cache_for(&target_full);
                    core_bg.emit_fs_change(&target_full);
                    match move_res {
                        Ok(overwritten_paths) => {
                            for p in overwritten_paths {
                                korafs_core::db::purge_shares_for_canonical_path(&core_bg.db, &core_bg.mounts, &p).await;
                                korafs_core::db::purge_thumbs_for_path(&core_bg.db, &core_bg.config.media.thumbs_dir, &p).await;
                            }
                            update_task(&core_bg.db, &tid, "done", 100, &format!("解压完成：{fname}")).await;
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::FileTooLarge => {
                            update_task(&core_bg.db, &tid, "failed", 0, &format!("解压失败：实际体积超出安全上限 ({max_extract_gb} GB)")).await
                        }
                        Err(_) => update_task(&core_bg.db, &tid, "failed", 0, &format!("解压失败：写入目标目录异常 ({fname})")).await,
                    }
                }
            }
            Err(msg) if msg == "CANCELLED" || cancel.is_cancelled() => {
                let _ = tokio::fs::remove_dir_all(&staging_dir).await;
                update_task(&core_bg.db, &tid, "cancelled", 0, &format!("已取消解压并清理残留：{fname}")).await;
            }
            Err(msg) if msg == "SIZE_LIMIT" => {
                let _ = tokio::fs::remove_dir_all(&staging_dir).await;
                update_task(&core_bg.db, &tid, "failed", 0, &format!("解压失败：实际体积超出安全上限或磁盘空间不足 ({max_extract_gb} GB)")).await;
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
                update_task(&core_bg.db, &tid, "cancelled", 0, &format!("已取消解压并清理残留：{fname}")).await;
            }
        }
        guard.finish();
    });
    Ok(Json(serde_json::json!({ "task_id": task_id })))
}

async fn run_7z_capture_bounded(
    mut cmd: Command,
    timeout_dur: std::time::Duration,
    max_stdout_bytes: usize,
) -> Result<(std::process::ExitStatus, String, String), String> {
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(|e| format!("启动 7z 失败: {e}"))?;
    let mut stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();
    let err_task = tokio::spawn(async move {
        let mut kept = Vec::new();
        if let Some(mut se) = stderr_pipe {
            let mut buf = [0u8; 8192];
            while let Ok(n) = se.read(&mut buf).await {
                if n == 0 {
                    break;
                }
                if kept.len() < 256 * 1024 {
                    let take = n.min(256 * 1024 - kept.len());
                    kept.extend_from_slice(&buf[..take]);
                }
            }
        }
        String::from_utf8_lossy(&kept).into_owned()
    });
    let mut out_buf = Vec::new();
    let res = tokio::time::timeout(timeout_dur, async {
        if let Some(ref mut so) = stdout_pipe {
            let mut chunk = [0u8; 16 * 1024];
            loop {
                let n = so.read(&mut chunk).await.map_err(|e| e.to_string())?;
                if n == 0 {
                    break;
                }
                if out_buf.len().saturating_add(n) > max_stdout_bytes {
                    let _ = child.kill().await;
                    let _ = child.wait().await;
                    return Err("TOO_LARGE".to_string());
                }
                out_buf.extend_from_slice(&chunk[..n]);
            }
        }
        child.wait().await.map_err(|e| e.to_string())
    })
    .await;
    let status = match res {
        Ok(Ok(s)) => s,
        Ok(Err(e)) => return Err(e),
        Err(_) => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            return Err("TIMEOUT".to_string());
        }
    };
    let stderr = err_task.await.unwrap_or_default();
    Ok((status, String::from_utf8_lossy(&out_buf).into_owned(), stderr))
}

async fn preflight_7z_archive(
    bin: &str,
    archive_path: &StdPath,
    pw: &str,
    max_extract_bytes: u64,
    max_extract_gb: u64,
) -> Result<String, AppError> {
    let mut probe_cmd = Command::new(bin);
    probe_cmd.kill_on_drop(true).stdin(Stdio::null());
    probe_cmd
        .args(["l", "-slt", "-ba", "-y"])
        .arg(format!("-p{pw}"))
        .arg("--")
        .arg(archive_path);
    let (status, probe_stdout, probe_stderr) = run_7z_capture_bounded(
        probe_cmd,
        std::time::Duration::from_millis(5000),
        64 * 1024 * 1024,
    )
    .await
    .map_err(|msg| {
        if msg == "TIMEOUT" {
            AppError::BadRequest("压缩包安全预检超时，请拆分后重试".into())
        } else if msg == "TOO_LARGE" {
            AppError::BadRequest("压缩包目录元数据超出安全上限".into())
        } else {
            AppError::Internal(format!("压缩包预检失败: {msg}"))
        }
    })?;

    if !status.success() {
        let combined = format!("{probe_stdout}\n{probe_stderr}");
        return Err(classify_7z_error(&combined, !pw.is_empty()));
    }
    let mut declared_total: u64 = 0;
    let mut entry_count: u64 = 0;
    let mut seen_path_in_block = false;
    for ln in probe_stdout.lines() {
        if ln.trim().is_empty() {
            seen_path_in_block = false;
            continue;
        }
        let Some((k_raw, v_raw)) = ln.split_once(" = ") else {
            return Err(AppError::Forbidden("检测到压缩包条目包含异常控制换行，已拒绝解压".into()));
        };
        let k = k_raw.trim();
        let v = v_raw.trim();
        match k {
            "Path" => {
                if seen_path_in_block {
                    return Err(AppError::Forbidden("检测到压缩包条目元数据异常，已拒绝解压".into()));
                }
                seen_path_in_block = true;
                entry_count = entry_count.saturating_add(1);
                if entry_count > 200_000 {
                    return Err(AppError::BadRequest("压缩包内文件数量超出安全上限".into()));
                }
                if !is_safe_archive_entry_path(v) {
                    return Err(AppError::Forbidden("检测到不安全的压缩包路径（拒绝目录穿越或绝对路径）".into()));
                }
            }
            "Symbolic Link" if !v.is_empty() => {
                return Err(AppError::Forbidden("检测到压缩包内包含软链接条目，已拒绝解压".into()));
            }
            "Hard Link" if !v.is_empty() => {
                return Err(AppError::Forbidden("检测到压缩包内包含硬链接条目，已拒绝解压".into()));
            }
            "Link Type" if !v.is_empty() => {
                return Err(AppError::Forbidden("检测到压缩包内包含链接条目，已拒绝解压".into()));
            }
            "Mode" if matches!(v.chars().next(), Some('l' | 'p' | 'c' | 'b' | 's')) => {
                return Err(AppError::Forbidden("检测到压缩包内包含特殊文件或链接条目，已拒绝解压".into()));
            }
            "Attributes" => {
                let unsafe_attr = v.split_whitespace().any(|tok| {
                    (tok.len() == 10 && matches!(tok.chars().next(), Some('l' | 'p' | 'c' | 'b' | 's')))
                        || (tok.len() <= 6
                            && tok.chars().all(|c| c.is_ascii_uppercase() || c == '.')
                            && tok.contains('L'))
                });
                if unsafe_attr {
                    return Err(AppError::Forbidden("检测到压缩包内包含链接或特殊文件条目，已拒绝解压".into()));
                }
            }
            "Size" => {
                if let Ok(sz) = v.parse::<u64>() {
                    declared_total = declared_total.saturating_add(sz);
                    if declared_total > max_extract_bytes {
                        return Err(AppError::BadRequest(format!("压缩包解压体积超过安全上限 ({max_extract_gb} GB)")));
                    }
                }
            }
            _ => {}
        }
    }
    Ok(probe_stdout)
}

use korafs_core::sandbox::is_safe_archive_entry_path;

async fn sanitize_and_measure_staging(
    root: &StdPath,
    allow_hidden: bool,
    max_extract_bytes: u64,
) -> std::io::Result<u64> {
    let root_owned = root.to_path_buf();
    tokio::task::spawn_blocking(move || -> std::io::Result<u64> {
        let mut total_bytes: u64 = 0;
        let mut total_entries: u64 = 0;
        let mut stack = vec![root_owned];
        while let Some(dir) = stack.pop() {
            let rd = std::fs::read_dir(&dir)?;
            for ent in rd {
                let ent = ent?;
                let path = ent.path();
                let Ok(meta) = std::fs::symlink_metadata(&path) else { continue };
                let name_os = ent.file_name();
                let name = name_os.to_string_lossy();
                let ft = meta.file_type();
                if ft.is_symlink() || (!ft.is_dir() && !ft.is_file()) {
                    let _ = std::fs::remove_file(&path);
                    continue;
                }
                if korafs_core::sandbox::is_forbidden_segment(&name) || (!allow_hidden && name.starts_with('.')) {
                    if ft.is_dir() {
                        let _ = std::fs::remove_dir_all(&path);
                    } else {
                        let _ = std::fs::remove_file(&path);
                    }
                    continue;
                }
                total_entries = total_entries.saturating_add(1);
                if total_entries > 200_000 {
                    return Err(std::io::Error::new(std::io::ErrorKind::FileTooLarge, "too many extracted entries"));
                }
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let target_mode = if ft.is_dir() { 0o755 } else { 0o644 };
                    if (meta.permissions().mode() & 0o7777) != target_mode {
                        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(target_mode));
                    }
                }
                if ft.is_dir() {
                    stack.push(path);
                } else {
                    total_bytes = total_bytes.saturating_add(meta.len());
                    if total_bytes > max_extract_bytes {
                        return Err(std::io::Error::new(std::io::ErrorKind::FileTooLarge, "extract size limit exceeded"));
                    }
                }
            }
        }
        Ok(total_bytes)
    })
    .await
    .map_err(|e| std::io::Error::other(e.to_string()))?
}

async fn commit_extracted_staging(
    staging: &StdPath,
    target: &StdPath,
    conflict: &str,
    allow_hidden: bool,
    max_extract_bytes: u64,
) -> std::io::Result<Vec<PathBuf>> {
    sanitize_and_measure_staging(staging, allow_hidden, max_extract_bytes).await?;
    let mut overwritten = Vec::new();
    let mut rd = tokio::fs::read_dir(staging).await?;
    while let Some(ent) = rd.next_entry().await? {
        let src = ent.path();
        let is_dir = ent.metadata().await.map(|m| m.is_dir()).unwrap_or(false);
        let mut dst = target.join(ent.file_name());
        if let Ok(dm) = tokio::fs::symlink_metadata(&dst).await {
            match conflict {
                "skip" => continue,
                "rename" => {
                    dst = crate::ops::unique_non_conflicting_path(&dst, is_dir);
                }
                _ => {
                    if dm.file_type().is_symlink() {
                        continue;
                    }
                    crate::ops::replace_path_safely(&src, &dst).await?;
                    overwritten.push(dst);
                    continue;
                }
            }
        }
        tokio::fs::rename(src, dst).await?;
    }
    Ok(overwritten)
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
    if req.sources.len() > 5000 {
        return Err(AppError::BadRequest("单次压缩文件数量超出上限（5000）".into()));
    }
    let allow_hidden = user.can_access_hidden();
    let (mount, _, raw_out_full, out_clean_rel) = core.mounts.resolve_logical_leaf_for_user(&req.mount, &req.output_path, &user.root_dir, user.readonly, allow_hidden)?;
    if mount.readonly {
        return Err(AppError::Forbidden("当前账号仅有只读权限".into()));
    }
    if out_clean_rel.is_empty() {
        return Err(AppError::BadRequest("请指定有效的输出压缩包文件名".into()));
    }

    let mut srcs = Vec::new();
    let mut first_is_dir = false;
    for (idx, s) in req.sources.iter().enumerate() {
        let (_, p, s_rel) = core.mounts.resolve_for_user(&req.mount, s, &user.root_dir, user.readonly, allow_hidden)?;
        if s_rel.is_empty() {
            return Err(AppError::BadRequest("不能直接压缩整个根目录".into()));
        }
        let meta = tokio::fs::metadata(&p)
            .await
            .map_err(|_| AppError::NotFound("待压缩的目标不存在".into()))?;
        if idx == 0 {
            first_is_dir = meta.is_dir();
        }
        srcs.push(p);
    }
    let multi_or_dir = srcs.len() > 1 || first_is_dir;
    let fmt = ArchiveFormat::parse(&req.format, multi_or_dir);
    let ext = fmt.ext();
    let suffix = format!(".{ext}");
    let out_full = if raw_out_full
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.to_ascii_lowercase().ends_with(&suffix))
    {
        raw_out_full
    } else {
        let mut os = raw_out_full.into_os_string();
        os.push(".");
        os.push(ext);
        PathBuf::from(os)
    };
    if tokio::fs::symlink_metadata(&out_full)
        .await
        .is_ok_and(|m| m.is_dir() || m.file_type().is_symlink())
    {
        return Err(AppError::BadRequest("输出路径已存在同名文件夹或软链接".into()));
    }
    if let Some(parent) = out_full.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }

    let canon_root = tokio::fs::canonicalize(&mount.path)
        .await
        .unwrap_or_else(|_| mount.path.clone());
    let bin = resolve_sevenzip_bin(&core.config.media.sevenzip_bin)?;
    let mut canon_srcs = Vec::with_capacity(srcs.len());
    for p in &srcs {
        canon_srcs.push(tokio::fs::canonicalize(p).await.unwrap_or_else(|_| p.clone()));
    }
    let work_dir = common_parent_dir(&canon_root, &canon_srcs);

    let out_label = out_full.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "archive".into());
    let tmp_probe = out_full.with_file_name(format!(".korafs_tmp_probe_{}.{}", &uuid::Uuid::new_v4().simple().to_string()[..8], ext));
    match tokio::fs::OpenOptions::new().write(true).create_new(true).open(&tmp_probe).await {
        Ok(_) => {
            let _ = tokio::fs::remove_file(&tmp_probe).await;
        }
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
            return Err(AppError::Forbidden("目标目录无系统写入权限，请检查挂载目录所有权".into()));
        }
        Err(e) => {
            return Err(e.into());
        }
    }
    let task_id = create_task(&core, user.user_id, "compress", &format!("正在压缩 {out_label} (0%)")).await?;
    let tmp_out = out_full.with_file_name(format!(".korafs_tmp_{}.{}", &task_id[..8], ext));
    let cancel = CancellationToken::new();
    core.task_tokens.insert(task_id.clone(), cancel.clone());
    let core_bg = core.clone();
    let tid = task_id.clone();
    let mx = mx_flag(&req.level);
    let password = req.password.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(String::from);

    let scan_srcs = canon_srcs;
    let scan_root = canon_root;
    let walk_work_dir = work_dir.clone();
    tokio::spawn(async move {
        let mut guard = crate::tasks::TaskCleanupGuard::new(core_bg.clone(), tid.clone());
        let cancel_walk = cancel.clone();
        let walk_res = tokio::task::spawn_blocking(move || -> Result<Vec<std::ffi::OsString>, &'static str> {
            let mut explicit: Vec<std::ffi::OsString> = Vec::new();
            let mut scan_stack: Vec<PathBuf> = scan_srcs;
            while let Some(cur) = scan_stack.pop() {
                if cancel_walk.is_cancelled() {
                    return Err("CANCELLED");
                }
                let Ok(meta) = std::fs::symlink_metadata(&cur) else { continue };
                let ft = meta.file_type();
                if ft.is_symlink() {
                    let target_ok = cur
                        .canonicalize()
                        .ok()
                        .filter(|c| korafs_core::sandbox::verify_canonical_inside(c, &scan_root, allow_hidden).is_ok());
                    let Some(canon_target) = target_ok else {
                        return Err("SYMLINK_ESCAPE");
                    };
                    if canon_target.is_dir() {
                        return Err("SYMLINK_DIR");
                    }
                    if let Ok(rel) = cur.strip_prefix(&walk_work_dir) {
                        explicit.push(rel.as_os_str().to_os_string());
                    }
                } else if ft.is_dir() {
                    let Ok(rd) = std::fs::read_dir(&cur) else { continue };
                    let mut pushed = 0usize;
                    let mut skipped_any = false;
                    for ent in rd.flatten() {
                        let ename = ent.file_name().to_string_lossy().into_owned();
                        if korafs_core::sandbox::is_forbidden_segment(&ename)
                            || (!allow_hidden && ename.starts_with('.'))
                        {
                            skipped_any = true;
                            continue;
                        }
                        pushed += 1;
                        scan_stack.push(ent.path());
                    }
                    if pushed == 0
                        && !skipped_any
                        && let Ok(rel) = cur.strip_prefix(&walk_work_dir)
                        && !rel.as_os_str().is_empty()
                    {
                        explicit.push(rel.as_os_str().to_os_string());
                    }
                } else if ft.is_file()
                    && let Ok(rel) = cur.strip_prefix(&walk_work_dir)
                {
                    explicit.push(rel.as_os_str().to_os_string());
                }
            }
            Ok(explicit)
        })
        .await;

        let explicit_entries = match walk_res {
            Ok(Ok(list)) if !list.is_empty() => list,
            Ok(Ok(_)) => {
                update_task(&core_bg.db, &tid, "failed", 0, "没有可压缩的有效文件").await;
                guard.finish();
                return;
            }
            Ok(Err("CANCELLED")) => {
                update_task(&core_bg.db, &tid, "cancelled", 0, &format!("已取消压缩：{out_label}")).await;
                guard.finish();
                return;
            }
            Ok(Err("SYMLINK_ESCAPE")) => {
                update_task(&core_bg.db, &tid, "failed", 0, "包含指向权限目录之外或受限路径的软链接，拒绝压缩").await;
                guard.finish();
                return;
            }
            Ok(Err("SYMLINK_DIR")) => {
                update_task(&core_bg.db, &tid, "failed", 0, "暂不支持直接压缩目录软链接，请改选真实目录").await;
                guard.finish();
                return;
            }
            _ => {
                update_task(&core_bg.db, &tid, "failed", 0, "扫描待压缩文件失败").await;
                guard.finish();
                return;
            }
        };

        let total_arg_bytes: usize = explicit_entries.iter().map(|s| s.len() + 4).sum();
        let list_file_path = out_full.with_file_name(format!(".korafs_tmp_list_{}.txt", &tid[..8]));
        let use_listfile = total_arg_bytes > 512 * 1024;
        if use_listfile {
            let mut content = String::new();
            for entry in &explicit_entries {
                let Some(s) = entry.to_str() else {
                    update_task(&core_bg.db, &tid, "failed", 0, "批量压缩包含非 UTF-8 文件名").await;
                    guard.finish();
                    return;
                };
                if s.contains('\n') || s.contains('\r') || s.contains('"') {
                    update_task(&core_bg.db, &tid, "failed", 0, "文件名包含不支持的换行或引号字符").await;
                    guard.finish();
                    return;
                }
                if s.starts_with('-') || s.starts_with('@') {
                    content.push_str("./");
                }
                content.push_str(s);
                content.push('\n');
            }
            if tokio::fs::write(&list_file_path, content.as_bytes()).await.is_err() {
                update_task(&core_bg.db, &tid, "failed", 0, "创建压缩文件清单失败").await;
                guard.finish();
                return;
            }
        }
        let append_targets = |cmd: &mut Command| {
            if use_listfile {
                let mut at_arg = std::ffi::OsString::from("@");
                at_arg.push(&list_file_path);
                cmd.arg("-scsUTF-8").arg(at_arg);
            } else {
                for entry in &explicit_entries {
                    let bytes = entry.as_encoded_bytes();
                    if bytes.starts_with(b"-") || bytes.starts_with(b"@") {
                        let mut prefixed = std::ffi::OsString::from("./");
                        prefixed.push(entry);
                        cmd.arg(prefixed);
                    } else {
                        cmd.arg(entry);
                    }
                }
            }
        };

        let tmp_tar = out_full.with_file_name(format!(".korafs_tmp_{}.tar", &tid[..8]));
        let run_res = if let Some(s2_flag) = fmt.stage2_flag() {
            let mut cmd1 = Command::new(&bin);
            cmd1.kill_on_drop(true);
            cmd1.current_dir(&work_dir);
            cmd1.args(["a", "-y", "-spd", "-bb0", "-bso0", "-bsp1", "-ttar"]);
            cmd1.arg("--").arg(&tmp_tar);
            append_targets(&mut cmd1);
            match run_7z_with_progress(cmd1, &core_bg.db, &tid, &format!("正在打包 {out_label}"), &cancel, None).await {
                Ok(()) if !cancel.is_cancelled() => {
                    let mut cmd2 = Command::new(&bin);
                    cmd2.kill_on_drop(true);
                    cmd2.args(["a", "-y", "-spd", "-bb0", "-bso0", "-bsp1", "-mmt=on", s2_flag, mx]);
                    cmd2.arg("--").arg(&tmp_out).arg(&tmp_tar);
                    let r2 = run_7z_with_progress(cmd2, &core_bg.db, &tid, &format!("正在压缩 {out_label}"), &cancel, None).await;
                    let _ = tokio::fs::remove_file(&tmp_tar).await;
                    r2
                }
                other => {
                    let _ = tokio::fs::remove_file(&tmp_tar).await;
                    other
                }
            }
        } else {
            let mut cmd = Command::new(&bin);
            cmd.kill_on_drop(true);
            cmd.current_dir(&work_dir);
            cmd.args(["a", "-y", "-spd", "-bb0", "-bso0", "-bsp1", "-mmt=on"]);
            match fmt {
                ArchiveFormat::SevenZ => {
                    cmd.args(["-t7z", mx]);
                    if let Some(ref pw) = password {
                        cmd.arg(format!("-p{pw}"));
                        cmd.arg("-mhe=on");
                    }
                }
                ArchiveFormat::Zip => {
                    cmd.args(["-tzip", mx]);
                    if let Some(ref pw) = password {
                        cmd.arg(format!("-p{pw}"));
                        cmd.arg("-mem=AES256");
                    }
                }
                ArchiveFormat::Tar => {
                    cmd.arg("-ttar");
                }
                ArchiveFormat::Wim => {
                    cmd.arg("-twim");
                }
                ArchiveFormat::Gz => {
                    cmd.args(["-tgzip", mx]);
                }
                ArchiveFormat::Bz2 => {
                    cmd.args(["-tbzip2", mx]);
                }
                ArchiveFormat::Xz => {
                    cmd.args(["-txz", mx]);
                }
                ArchiveFormat::TarGz | ArchiveFormat::TarBz2 | ArchiveFormat::TarXz => unreachable!(),
            }
            cmd.arg("--").arg(&tmp_out);
            append_targets(&mut cmd);
            run_7z_with_progress(cmd, &core_bg.db, &tid, &format!("正在压缩 {out_label}"), &cancel, None).await
        };
        if use_listfile {
            let _ = tokio::fs::remove_file(&list_file_path).await;
        }

        match run_res {
            Ok(()) if !cancel.is_cancelled() => {
                match crate::ops::replace_path_safely(&tmp_out, &out_full).await {
                    Ok(()) => {
                        crate::ops::invalidate_dir_cache_for(&out_full);
                        core_bg.emit_fs_change(&out_full);
                        korafs_core::db::purge_shares_for_canonical_path(&core_bg.db, &core_bg.mounts, &out_full).await;
                        korafs_core::db::purge_thumbs_for_path(&core_bg.db, &core_bg.config.media.thumbs_dir, &out_full).await;
                        update_task(&core_bg.db, &tid, "done", 100, &format!("压缩完成：{out_label}")).await;
                    }
                    Err(e) => {
                        tracing::warn!("compress rename failed for {}: {}", out_label, e);
                        let _ = tokio::fs::remove_file(&tmp_out).await;
                        update_task(&core_bg.db, &tid, "failed", 0, &format!("保存压缩包失败：{out_label}")).await;
                    }
                }
            }
            Err(msg) if msg == "CANCELLED" || cancel.is_cancelled() => {
                let _ = tokio::fs::remove_file(&tmp_out).await;
                let _ = tokio::fs::remove_file(&tmp_tar).await;
                update_task(&core_bg.db, &tid, "cancelled", 0, &format!("已取消压缩并清理残留：{out_label}")).await;
            }
            Err(msg) => {
                tracing::warn!("7z compress failed for {} ({}): {}", out_label, fmt.ext(), msg.trim());
                let _ = tokio::fs::remove_file(&tmp_out).await;
                let _ = tokio::fs::remove_file(&tmp_tar).await;
                let friendly = format_compress_error(&out_label, &msg);
                update_task(&core_bg.db, &tid, "failed", 0, &friendly).await;
            }
            _ => {
                let _ = tokio::fs::remove_file(&tmp_out).await;
                let _ = tokio::fs::remove_file(&tmp_tar).await;
                update_task(&core_bg.db, &tid, "cancelled", 0, &format!("已取消压缩并清理残留：{out_label}")).await;
            }
        }
        guard.finish();
    });
    Ok(Json(serde_json::json!({ "task_id": task_id })))
}

fn dir_size_exceeds(root: &StdPath, limit: u64) -> bool {
    const RESERVE_BYTES: u64 = 64 * 1024 * 1024;
    if let Some((_, _, avail)) = korafs_core::context::check_disk_space(root)
        && avail < RESERVE_BYTES
    {
        return true;
    }
    let mut total: u64 = 0;
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        for ent in rd.flatten() {
            let p = ent.path();
            let Ok(meta) = std::fs::symlink_metadata(&p) else { continue };
            if meta.file_type().is_symlink() {
                continue;
            }
            if meta.is_dir() {
                stack.push(p);
            } else if meta.is_file() {
                total = total.saturating_add(meta.len());
                if total > limit {
                    return true;
                }
            }
        }
    }
    false
}

async fn run_7z_with_progress(
    mut cmd: Command,
    db: &sqlx::SqlitePool,
    tid: &str,
    prefix: &str,
    cancel: &CancellationToken,
    monitor: Option<(&StdPath, u64)>,
) -> Result<(), String> {
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(|e| format!("启动 7z 失败: {e}"))?;
    let mut stdout = child.stdout.take();
    let stderr = child.stderr.take();

    let err_task = tokio::spawn(async move {
        let mut kept = Vec::new();
        if let Some(mut se) = stderr {
            let mut buf = [0u8; 8192];
            while let Ok(n) = se.read(&mut buf).await {
                if n == 0 {
                    break;
                }
                if kept.len() < 256 * 1024 {
                    let take = n.min(256 * 1024 - kept.len());
                    kept.extend_from_slice(&buf[..take]);
                }
            }
        }
        String::from_utf8_lossy(&kept).into_owned()
    });

    let mut last_pct: i64 = -1;
    let mut last_flush = std::time::Instant::now() - std::time::Duration::from_secs(2);
    let mut tick = tokio::time::interval(std::time::Duration::from_millis(400));
    tick.tick().await;
    let mut stdout_done = stdout.is_none();
    let mut buf = [0u8; 512];
    let mut tail = String::new();

    loop {
        if stdout_done {
            tokio::select! {
                _ = cancel.cancelled() => {
                    let _ = child.kill().await;
                    let _ = child.wait().await;
                    return Err("CANCELLED".into());
                }
                _ = tick.tick(), if monitor.is_some() => {
                    if let Some((dir, limit)) = monitor {
                        let d = dir.to_path_buf();
                        if tokio::task::spawn_blocking(move || dir_size_exceeds(&d, limit)).await.unwrap_or(false) {
                            let _ = child.kill().await;
                            let _ = child.wait().await;
                            return Err("SIZE_LIMIT".into());
                        }
                    }
                }
                s = child.wait() => {
                    let status = s.map_err(|e| e.to_string())?;
                    let err_text = err_task.await.unwrap_or_default();
                    return if status.success() { Ok(()) } else { Err(err_text) };
                }
            }
        } else {
            let so = stdout.as_mut().unwrap();
            tokio::select! {
                _ = cancel.cancelled() => {
                    let _ = child.kill().await;
                    let _ = child.wait().await;
                    return Err("CANCELLED".into());
                }
                _ = tick.tick(), if monitor.is_some() => {
                    if let Some((dir, limit)) = monitor {
                        let d = dir.to_path_buf();
                        if tokio::task::spawn_blocking(move || dir_size_exceeds(&d, limit)).await.unwrap_or(false) {
                            let _ = child.kill().await;
                            let _ = child.wait().await;
                            return Err("SIZE_LIMIT".into());
                        }
                    }
                }
                r = so.read(&mut buf) => {
                    match r {
                        Ok(0) | Err(_) => { stdout_done = true; }
                        Ok(n) => {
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
                                    update_task(db, tid, "running", capped, &format!("{prefix} ({capped}%)")).await;
                                }
                            }
                        }
                    }
                }
            }
        }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn archive_entry_path_blocks_zip_slip_and_absolute_paths() {
        assert!(is_safe_archive_entry_path("folder/readme.txt"));
        assert!(is_safe_archive_entry_path("中文目录/file..v2.txt"));
        assert!(!is_safe_archive_entry_path("../etc/passwd"));
        assert!(!is_safe_archive_entry_path("a/../../escape.txt"));
        assert!(!is_safe_archive_entry_path("/etc/shadow"));
        assert!(!is_safe_archive_entry_path(r"..\windows\system32"));
        assert!(!is_safe_archive_entry_path("C:/evil.exe"));
        assert!(!is_safe_archive_entry_path("foo\0bar"));
    }

    #[tokio::test]
    async fn staging_sanitizer_enforces_size_limit_and_strips_hidden() {
        let tmp = std::env::temp_dir().join(format!("korafs_arch_sec_{}", uuid::Uuid::new_v4().simple()));
        tokio::fs::create_dir_all(&tmp).await.unwrap();
        tokio::fs::write(tmp.join("ok.txt"), vec![b'A'; 100]).await.unwrap();
        tokio::fs::write(tmp.join(".hidden.txt"), vec![b'B'; 50]).await.unwrap();

        let sz = sanitize_and_measure_staging(&tmp, false, 1024).await.unwrap();
        assert_eq!(sz, 100);
        assert!(!tmp.join(".hidden.txt").exists());
        assert!(tmp.join("ok.txt").exists());

        let err = sanitize_and_measure_staging(&tmp, true, 50).await.unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::FileTooLarge);

        let _ = tokio::fs::remove_dir_all(&tmp).await;
    }
}
