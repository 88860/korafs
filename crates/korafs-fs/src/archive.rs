use axum::{
    extract::{Path, Query, State},
    http::HeaderMap,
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

pub(crate) fn resolve_sevenzip_bin(configured: &str) -> Result<String, AppError> {
    let mut candidates: Vec<&str> = Vec::new();
    let trimmed = configured.trim();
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
        if cp.is_absolute() || cand.contains('/') {
            if cp.is_file() {
                return Ok(cand.to_string());
            }
            continue;
        }
        if let Some(ref paths) = path_env {
            for dir in std::env::split_paths(paths) {
                let full = dir.join(cand);
                if full.is_file() {
                    return Ok(full.to_string_lossy().into_owned());
                }
            }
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
    let header_pw = headers
        .get("x-archive-password-b64")
        .and_then(|v| v.to_str().ok())
        .and_then(|b64| {
            use base64::Engine;
            base64::engine::general_purpose::STANDARD
                .decode(b64.trim())
                .ok()
                .and_then(|b| String::from_utf8(b).ok())
        })
        .or_else(|| {
            headers
                .get("x-archive-password")
                .and_then(|v| v.to_str().ok())
                .map(|s| s.to_string())
        });
    let pw_owned = header_pw.or(q.password).unwrap_or_default();
    let pw_str = pw_owned.as_str();
    let bin = resolve_sevenzip_bin(&core.config.media.sevenzip_bin)?;
    let mut cmd = Command::new(&bin);
    cmd.kill_on_drop(true);
    cmd.args(["l", "-slt", "-ba", "-y"]);
    cmd.arg(format!("-p{pw_str}"));
    cmd.arg("--").arg(&full);
    let out = tokio::time::timeout(std::time::Duration::from_secs(15), cmd.output())
        .await
        .map_err(|_| AppError::BadRequest("读取压缩包目录超时".into()))?
        .map_err(|e| AppError::Internal(e.to_string()))?;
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
    } else if entries.is_empty() {
        // bz2 / xz / zst 等单流压缩格式不含内部文件名字段，按外层文件名推导内部条目
        let fname = full.file_name().and_then(|n| n.to_str()).unwrap_or("archive");
        let low = fname.to_ascii_lowercase();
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
    Ok(Json(ArchiveListResp { encrypted: archive_encrypted, entries }))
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
            if let Some(entry_name) = first_file {
                let mut test_cmd = Command::new(&bin);
                test_cmd.kill_on_drop(true);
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
        let mut cmd = Command::new(&bin);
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
        .arg(format!("-p{pw}"))
        .arg("--")
        .arg(&archive_full);

        match run_7z_with_progress(cmd, &core_bg.db, &tid, &format!("正在解压 {fname}"), &cancel).await {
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
                    if staged_items.len() == 1 && staged_items[0].is_file() {
                        let inner_tar = staged_items[0].clone();
                        // 第二段内层 tar 同样必须经过完整安全预检（阻断 tar.gz / tgz / tar.xz 二次解包 Zip-Slip 与软硬链逃逸）
                        if let Err(e) = preflight_7z_archive(&bin, &inner_tar, "", max_extract_bytes, max_extract_gb).await {
                            stage2_err = Some(e.to_string());
                        } else {
                            let mut cmd2 = Command::new(&bin);
                            cmd2.kill_on_drop(true);
                            cmd2.args([
                                "x",
                                "-y",
                                "-bb0",
                                "-bso0",
                                "-bsp1",
                                &format!("-o{}", staging_dir.display()),
                            ])
                            .arg("--")
                            .arg(&inner_tar);
                            match run_7z_with_progress(cmd2, &core_bg.db, &tid, &format!("正在解包 {fname}"), &cancel).await {
                                Ok(()) => {
                                    let _ = tokio::fs::remove_file(&inner_tar).await;
                                }
                                Err(msg) if msg == "CANCELLED" || cancel.is_cancelled() => {}
                                Err(msg) => {
                                    stage2_err = Some(classify_7z_error(&msg, false).to_string());
                                }
                            }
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
                        Ok(()) => update_task(&core_bg.db, &tid, "done", 100, &format!("解压完成：{fname}")).await,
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
        core_bg.task_tokens.remove(&tid);
    });
    Ok(Json(serde_json::json!({ "task_id": task_id })))
}

async fn preflight_7z_archive(
    bin: &str,
    archive_path: &StdPath,
    pw: &str,
    max_extract_bytes: u64,
    max_extract_gb: u64,
) -> Result<String, AppError> {
    let mut probe_cmd = Command::new(bin);
    probe_cmd.kill_on_drop(true);
    probe_cmd
        .args(["l", "-slt", "-ba", "-y"])
        .arg(format!("-p{pw}"))
        .arg("--")
        .arg(archive_path);
    let probe_out = tokio::time::timeout(
        std::time::Duration::from_millis(5000),
        probe_cmd.output(),
    )
    .await
    .map_err(|_| AppError::BadRequest("压缩包安全预检超时，请拆分后重试".into()))?
    .map_err(|e| AppError::Internal(format!("压缩包预检失败: {e}")))?;

    if !probe_out.status.success() {
        let combined = format!(
            "{}\n{}",
            String::from_utf8_lossy(&probe_out.stdout),
            String::from_utf8_lossy(&probe_out.stderr)
        );
        return Err(classify_7z_error(&combined, !pw.is_empty()));
    }
    let probe_stdout = String::from_utf8_lossy(&probe_out.stdout).into_owned();
    let mut declared_total: u64 = 0;
    let mut entry_count: u64 = 0;
    for ln in probe_stdout.lines() {
        if let Some(p) = ln.strip_prefix("Path = ").map(str::trim) {
            entry_count = entry_count.saturating_add(1);
            if entry_count > 200_000 {
                return Err(AppError::BadRequest("压缩包内文件数量超出安全上限".into()));
            }
            if !is_safe_archive_entry_path(p) {
                return Err(AppError::Forbidden("检测到不安全的压缩包路径（拒绝目录穿越或绝对路径）".into()));
            }
        } else if let Some(link) = ln.strip_prefix("Symbolic Link = ").map(str::trim) {
            if !link.is_empty() {
                return Err(AppError::Forbidden("检测到压缩包内包含软链接条目，已拒绝解压".into()));
            }
        } else if let Some(hlink) = ln.strip_prefix("Hard Link = ").map(str::trim) {
            if !hlink.is_empty() {
                return Err(AppError::Forbidden("检测到压缩包内包含硬链接条目，已拒绝解压".into()));
            }
        } else if let Some(mode) = ln.strip_prefix("Mode = ").map(str::trim) {
            if mode.starts_with('l') {
                return Err(AppError::Forbidden("检测到压缩包内包含软链接条目，已拒绝解压".into()));
            }
        } else if let Some(attrs) = ln.strip_prefix("Attributes = ").map(str::trim) {
            if attrs.split_whitespace().any(|tok| tok.len() == 10 && tok.starts_with('l')) {
                return Err(AppError::Forbidden("检测到压缩包内包含软链接条目，已拒绝解压".into()));
            }
        } else if let Some(sz) = ln.strip_prefix("Size = ").map(str::trim).and_then(|v| v.parse::<u64>().ok()) {
            declared_total = declared_total.saturating_add(sz);
            if declared_total > max_extract_bytes {
                return Err(AppError::BadRequest(format!("压缩包解压体积超过安全上限 ({max_extract_gb} GB)")));
            }
        }
    }
    Ok(probe_stdout)
}

fn is_safe_archive_entry_path(raw: &str) -> bool {
    let norm = raw.trim().replace('\\', "/");
    if norm.is_empty() || norm.starts_with('/') || norm.contains('\0') {
        return false;
    }
    let bytes = norm.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return false;
    }
    !norm.split('/').any(|seg| seg == "..")
}

async fn sanitize_and_measure_staging(
    root: &StdPath,
    allow_hidden: bool,
    max_extract_bytes: u64,
) -> std::io::Result<u64> {
    let mut total_bytes: u64 = 0;
    let mut total_entries: u64 = 0;
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let mut rd = tokio::fs::read_dir(&dir).await?;
        while let Some(ent) = rd.next_entry().await? {
            let path = ent.path();
            let Ok(meta) = tokio::fs::symlink_metadata(&path).await else { continue };
            let name = ent.file_name().to_string_lossy().into_owned();
            if meta.file_type().is_symlink() {
                let _ = tokio::fs::remove_file(&path).await;
                continue;
            }
            // 无条件剥离系统禁止目录/文件（.git / .env / .korafs_*），无隐藏权限时同时剥离隐藏项
            if korafs_core::sandbox::is_forbidden_segment(&name) || (!allow_hidden && name.starts_with('.')) {
                if meta.is_dir() {
                    let _ = tokio::fs::remove_dir_all(&path).await;
                } else {
                    let _ = tokio::fs::remove_file(&path).await;
                }
                continue;
            }
            total_entries = total_entries.saturating_add(1);
            if total_entries > 200_000 {
                return Err(std::io::Error::new(std::io::ErrorKind::FileTooLarge, "too many extracted entries"));
            }
            if meta.is_dir() {
                stack.push(path);
            } else if meta.is_file() {
                total_bytes = total_bytes.saturating_add(meta.len());
                if total_bytes > max_extract_bytes {
                    return Err(std::io::Error::new(std::io::ErrorKind::FileTooLarge, "extract size limit exceeded"));
                }
            }
        }
    }
    Ok(total_bytes)
}

async fn commit_extracted_staging(
    staging: &StdPath,
    target: &StdPath,
    conflict: &str,
    allow_hidden: bool,
    max_extract_bytes: u64,
) -> std::io::Result<()> {
    sanitize_and_measure_staging(staging, allow_hidden, max_extract_bytes).await?;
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
    let allow_hidden = user.can_access_hidden();
    let (mount, raw_out_full, out_clean_rel) = core.mounts.resolve_for_user(&req.mount, &req.output_path, &user.root_dir, user.readonly, allow_hidden)?;
    if mount.readonly {
        return Err(AppError::Forbidden("当前账号仅有只读权限".into()));
    }
    if out_clean_rel.is_empty() {
        return Err(AppError::BadRequest("请指定有效的输出压缩包文件名".into()));
    }

    let mut srcs = Vec::new();
    for s in &req.sources {
        let (_, p, s_rel) = core.mounts.resolve_for_user(&req.mount, s, &user.root_dir, user.readonly, allow_hidden)?;
        if s_rel.is_empty() {
            return Err(AppError::BadRequest("不能直接压缩整个根目录".into()));
        }
        if !p.exists() {
            return Err(AppError::NotFound("待压缩的目标不存在".into()));
        }
        srcs.push(p);
    }
    let multi_or_dir = srcs.len() > 1 || srcs.first().is_some_and(|p| p.is_dir());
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
        PathBuf::from(format!("{}.{}", raw_out_full.display(), ext))
    };
    if let Some(parent) = out_full.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }

    let canon_root = mount.path.canonicalize().unwrap_or_else(|_| mount.path.clone());
    let bin = resolve_sevenzip_bin(&core.config.media.sevenzip_bin)?;
    let canon_srcs: Vec<PathBuf> = srcs.iter().map(|p| p.canonicalize().unwrap_or_else(|_| p.clone())).collect();
    let work_dir = common_parent_dir(&canon_root, &canon_srcs);
    let rel_srcs: Vec<String> = canon_srcs
        .iter()
        .map(|p| {
            let rel = p
                .strip_prefix(&work_dir)
                .map(|r| r.to_string_lossy().replace('\\', "/"))
                .unwrap_or_else(|_| p.to_string_lossy().into_owned());
            if rel.starts_with('-') || rel.starts_with('@') {
                format!("./{rel}")
            } else {
                rel
            }
        })
        .collect();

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

    let scan_srcs = srcs;
    let scan_root = canon_root;
    tokio::spawn(async move {
        let mut scan_stack: Vec<PathBuf> = scan_srcs;
        let mut visited_dirs: std::collections::HashSet<PathBuf> = std::collections::HashSet::new();
        while let Some(cur) = scan_stack.pop() {
            if cancel.is_cancelled() {
                update_task(&core_bg.db, &tid, "cancelled", 0, &format!("已取消压缩：{out_label}")).await;
                core_bg.task_tokens.remove(&tid);
                return;
            }
            let Ok(meta) = tokio::fs::symlink_metadata(&cur).await else { continue };
            if meta.file_type().is_symlink() {
                let target_ok = cur
                    .canonicalize()
                    .ok()
                    .filter(|c| korafs_core::sandbox::verify_canonical_inside(c, &scan_root, allow_hidden).is_ok());
                let Some(canon_target) = target_ok else {
                    update_task(&core_bg.db, &tid, "failed", 0, "包含指向权限目录之外或受限路径的软链接，拒绝压缩").await;
                    core_bg.task_tokens.remove(&tid);
                    return;
                };
                if canon_target.is_dir() && visited_dirs.insert(canon_target.clone()) {
                    scan_stack.push(canon_target);
                }
            } else if meta.is_dir() {
                let canon_dir = cur.canonicalize().unwrap_or_else(|_| cur.clone());
                visited_dirs.insert(canon_dir);
                if let Ok(mut rd) = tokio::fs::read_dir(&cur).await {
                    while let Ok(Some(ent)) = rd.next_entry().await {
                        let ename = ent.file_name().to_string_lossy().into_owned();
                        if korafs_core::sandbox::is_forbidden_segment(&ename) || (!allow_hidden && ename.starts_with('.')) {
                            continue;
                        }
                        scan_stack.push(ent.path());
                    }
                }
            }
        }
        let mut exclude_args: Vec<&str> = vec![
            "-xr!.git",
            "-xr!.env",
            "-xr!.env.*",
            "-xr!.korafs_uploads",
            "-xr!.korafs-meta",
            "-xr!.korafs_tmp_*",
            "-xr!.korafs_trash_*",
        ];
        if !allow_hidden {
            exclude_args.push("-xr!.*");
        }
        let tmp_tar = out_full.with_file_name(format!(".korafs_tmp_{}.tar", &tid[..8]));
        let tmp_out_arg = tmp_out.to_string_lossy().trim_start_matches(r"\?").to_string();
        let run_res = if let Some(s2_flag) = fmt.stage2_flag() {
            // 两段式 POSIX 打包（tar -> gzip/bzip2/xz）
            let tmp_tar_arg = tmp_tar.to_string_lossy().trim_start_matches(r"\?").to_string();
            let mut cmd1 = Command::new(&bin);
            cmd1.kill_on_drop(true);
            cmd1.current_dir(&work_dir);
            cmd1.args(["a", "-y", "-bb0", "-bso0", "-bsp1", "-ttar"]);
            cmd1.args(&exclude_args);
            cmd1.arg("--").arg(&tmp_tar_arg);
            for s in &rel_srcs {
                cmd1.arg(s);
            }
            match run_7z_with_progress(cmd1, &core_bg.db, &tid, &format!("正在打包 {out_label}"), &cancel).await {
                Ok(()) if !cancel.is_cancelled() => {
                    let mut cmd2 = Command::new(&bin);
                    cmd2.kill_on_drop(true);
                    cmd2.args(["a", "-y", "-bb0", "-bso0", "-bsp1", "-mmt=on", s2_flag, mx]);
                    cmd2.arg("--").arg(&tmp_out_arg).arg(&tmp_tar_arg);
                    let r2 = run_7z_with_progress(cmd2, &core_bg.db, &tid, &format!("正在压缩 {out_label}"), &cancel).await;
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
            cmd.args(["a", "-y", "-bb0", "-bso0", "-bsp1", "-mmt=on"]);
            cmd.args(&exclude_args);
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
            cmd.arg("--").arg(&tmp_out_arg);
            for s in &rel_srcs {
                cmd.arg(s);
            }
            run_7z_with_progress(cmd, &core_bg.db, &tid, &format!("正在压缩 {out_label}"), &cancel).await
        };

        match run_res {
            Ok(()) if !cancel.is_cancelled() => {
                if out_full.exists() {
                    let _ = tokio::fs::remove_file(&out_full).await;
                }
                match tokio::fs::rename(&tmp_out, &out_full).await {
                    Ok(()) => {
                        crate::ops::invalidate_dir_cache_for(&out_full);
                        core_bg.emit_fs_change(&out_full);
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
    let mut child = cmd.spawn().map_err(|e| format!("启动 7z 失败: {e}"))?;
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
                    update_task(db, tid, "running", capped, &format!("{prefix} ({capped}%)")).await;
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
    let row = sqlx::query("SELECT user_id, status FROM tasks WHERE id=?1")
        .bind(&id)
        .fetch_optional(&core.db)
        .await?
        .ok_or_else(|| AppError::NotFound("Task not found".into()))?;
    let owner_id: i64 = row.get("user_id");
    let status: String = row.get("status");
    if !user.is_admin() && owner_id != user.user_id {
        return Err(AppError::Forbidden("无权操作他人的后台任务".into()));
    }
    if status != "running" {
        return Ok(Json(serde_json::json!({
            "ok": false,
            "already_finished": true,
            "status": status,
        })));
    }
    if let Some((_, tok)) = core.task_tokens.remove(&id) {
        tok.cancel();
        return Ok(Json(serde_json::json!({ "ok": true })));
    }
    let res = sqlx::query("UPDATE tasks SET status='cancelled', progress=0, message='任务已取消', updated_at=?1 WHERE id=?2 AND status='running'")
        .bind(chrono::Utc::now().timestamp())
        .bind(&id)
        .execute(&core.db)
        .await;
    let updated = res.map(|r| r.rows_affected() > 0).unwrap_or(false);
    Ok(Json(serde_json::json!({ "ok": updated, "already_finished": !updated })))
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
        let Ok(ft) = entry.file_type() else { continue };
        if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
            if name.starts_with(".korafs_tmp_") || name.starts_with(".korafs_trash_") {
                let old_enough = if min_age_secs == 0 {
                    true
                } else {
                    std::fs::symlink_metadata(&path)
                        .ok()
                        .and_then(|m| m.modified().ok())
                        .and_then(|t| now_sys.duration_since(t).ok())
                        .is_some_and(|d| d.as_secs() >= min_age_secs)
                };
                if old_enough {
                    if ft.is_dir() && !ft.is_symlink() {
                        let _ = std::fs::remove_dir_all(&path);
                    } else {
                        let _ = std::fs::remove_file(&path);
                    }
                }
                continue;
            }
            if depth > 0 && ft.is_dir() && !ft.is_symlink() && !name.starts_with('.') {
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
    let _ = sqlx::query("UPDATE tasks SET status=?1, progress=?2, message=?3, updated_at=?4 WHERE id=?5 AND status='running'")
        .bind(status)
        .bind(progress)
        .bind(msg)
        .bind(chrono::Utc::now().timestamp())
        .bind(id)
        .execute(db)
        .await;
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
