use super::app_version;
use axum::{extract::State, Json};
use korafs_auth::jwt::AuthUser;
use korafs_core::{build_info, context::CoreState, error::AppError};
use korafs_fs::webdav::WebDavManager;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};

const RELEASES_URL: &str = "https://github.com/88860/korafs/releases";
const RELEASE_BIN_NAME: &str = "korafs-linux-amd64";
const MIN_UPDATE_BYTES: u64 = 1024 * 1024;
const MAX_UPDATE_BYTES: u64 = 256 * 1024 * 1024;

struct LatestReleaseInfo {
    latest_version: String,
    release_url: String,
    notes: String,
    published_at: String,
}

fn parse_semver(s: &str) -> (u64, u64, u64, bool) {
    let trimmed = s.trim().trim_start_matches(['v', 'V']);
    let without_build = trimmed.split('+').next().unwrap_or("");
    let (core_ver, has_pre) = match without_build.split_once('-') {
        Some((c, pre)) => (c, !pre.is_empty()),
        None => (without_build, false),
    };
    let mut parts = core_ver.split('.');
    let major = parts.next().and_then(|x| x.parse().ok()).unwrap_or(0);
    let minor = parts.next().and_then(|x| x.parse().ok()).unwrap_or(0);
    let patch = parts.next().and_then(|x| x.parse().ok()).unwrap_or(0);
    (major, minor, patch, !has_pre)
}

fn update_api_client() -> &'static reqwest::Client {
    static UPDATE_CLIENT: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
    UPDATE_CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(10))
            .build()
            .unwrap_or_default()
    })
}

async fn fetch_latest_release_via_redirect(current: &str) -> Option<LatestReleaseInfo> {
    static UPDATE_NO_REDIR_CLIENT: std::sync::OnceLock<reqwest::Client> =
        std::sync::OnceLock::new();
    let no_redir = UPDATE_NO_REDIR_CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(10))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap_or_default()
    });
    let r2 = no_redir
        .get("https://github.com/88860/korafs/releases/latest")
        .header("User-Agent", build_info::USER_AGENT)
        .send()
        .await
        .ok()?;
    if let Some(loc) = r2
        .headers()
        .get(reqwest::header::LOCATION)
        .and_then(|v| v.to_str().ok())
        && let Some(tag) = extract_release_tag_from_location(loc)
    {
        let safe_loc = if loc.starts_with("https://github.com/88860/korafs/") {
            loc
        } else {
            RELEASES_URL
        };
        return Some(LatestReleaseInfo {
            latest_version: tag.to_string(),
            release_url: safe_loc.to_string(),
            notes: String::new(),
            published_at: String::new(),
        });
    }
    if r2.status().is_success() || r2.status().is_redirection() {
        return Some(LatestReleaseInfo {
            latest_version: current.to_string(),
            release_url: RELEASES_URL.to_string(),
            notes: String::new(),
            published_at: String::new(),
        });
    }
    None
}

async fn fetch_latest_release(current: &str) -> Result<LatestReleaseInfo, AppError> {
    let client = update_api_client();
    let resp = match client
        .get("https://api.github.com/repos/88860/korafs/releases/latest")
        .header("User-Agent", build_info::USER_AGENT)
        .header("Accept", "application/vnd.github+json")
        .timeout(std::time::Duration::from_secs(5))
        .send()
        .await
    {
        Ok(r) => r,
        Err(api_err) => {
            if let Some(info) = fetch_latest_release_via_redirect(current).await {
                return Ok(info);
            }
            return Err(AppError::Internal(format!(
                "连接 GitHub 检查更新失败: {api_err}"
            )));
        }
    };

    let status = resp.status();
    if status.is_success() {
        let v: serde_json::Value = match resp.json().await {
            Ok(val) => val,
            Err(e) => {
                if let Some(info) = fetch_latest_release_via_redirect(current).await {
                    return Ok(info);
                }
                return Err(AppError::Internal(e.to_string()));
            }
        };
        let latest = v["tag_name"].as_str().unwrap_or(current).to_string();
        let raw_url = v["html_url"].as_str().unwrap_or(RELEASES_URL);
        let safe_url = if raw_url.starts_with("https://github.com/88860/korafs/") {
            raw_url
        } else {
            RELEASES_URL
        };
        return Ok(LatestReleaseInfo {
            latest_version: latest,
            release_url: safe_url.to_string(),
            notes: v["body"].as_str().unwrap_or("").to_string(),
            published_at: v["published_at"].as_str().unwrap_or("").to_string(),
        });
    }

    // 404 表示仓库暂未发布正式 GitHub Release（严格跟随 Releases，不回退读取裸 Git Tag）
    if status == reqwest::StatusCode::NOT_FOUND {
        return Ok(LatestReleaseInfo {
            latest_version: current.to_string(),
            release_url: RELEASES_URL.to_string(),
            notes: String::new(),
            published_at: String::new(),
        });
    }

    // 403/429/5xx 等异常状态时，改用免限流的 /releases/latest 302 跳转头解析最新 Release 版本号
    if let Some(info) = fetch_latest_release_via_redirect(current).await {
        return Ok(info);
    }

    Err(AppError::Internal(format!("GitHub 返回状态 {status}")))
}

fn is_valid_release_tag(tag: &str) -> bool {
    tag.starts_with('v')
        && tag.len() >= 2
        && tag.len() <= 64
        && tag[1..]
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
}

fn parse_sha256_line(content: &str) -> Option<String> {
    let line = content.lines().map(str::trim).find(|l| !l.is_empty())?;
    let token = line.split_whitespace().next()?;
    if token.len() == 64 && token.bytes().all(|b| b.is_ascii_hexdigit()) {
        Some(token.to_ascii_lowercase())
    } else {
        None
    }
}

fn extract_release_tag_from_location(loc: &str) -> Option<&str> {
    let (_, tag) = loc.rsplit_once("/releases/tag/")?;
    let tag = tag.split(['?', '#']).next().unwrap_or(tag).trim();
    if tag.is_empty() { None } else { Some(tag) }
}

pub(crate) async fn check_update(user: AuthUser) -> Result<Json<serde_json::Value>, AppError> {
    if !user.is_admin() {
        return Err(AppError::Forbidden("需要管理员权限".into()));
    }
    let current = app_version();
    let info = fetch_latest_release(current).await?;
    let has_update = parse_semver(&info.latest_version) > parse_semver(current);
    Ok(Json(serde_json::json!({
        "current_version": current,
        "latest_version": info.latest_version,
        "has_update": has_update,
        "can_self_update": cfg!(all(target_os = "linux", target_arch = "x86_64")),
        "release_url": info.release_url,
        "notes": info.notes,
        "published_at": info.published_at,
    })))
}

pub(crate) async fn apply_update(
    State(core): State<CoreState>,
    State(hls): State<Arc<korafs_media::hls::HlsManager>>,
    State(tls_mgr): State<Arc<crate::tls::TlsManager>>,
    State(webdav): State<Arc<WebDavManager>>,
    user: AuthUser,
) -> Result<Json<serde_json::Value>, AppError> {
    use futures_util::StreamExt;
    use sha2::{Digest, Sha256};
    use tokio::io::AsyncWriteExt;

    if !user.is_admin() {
        return Err(AppError::Forbidden("需要管理员权限".into()));
    }
    if !cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        return Err(AppError::BadRequest(
            "当前平台暂不支持应用内自动更新，请前往 GitHub Releases 手动下载更新".into(),
        ));
    }

    static UPDATE_IN_PROGRESS: AtomicBool = AtomicBool::new(false);
    struct UpdateLockGuard {
        armed: bool,
    }
    impl Drop for UpdateLockGuard {
        fn drop(&mut self) {
            if self.armed {
                UPDATE_IN_PROGRESS.store(false, Ordering::Release);
            }
        }
    }
    if UPDATE_IN_PROGRESS
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return Err(AppError::BadRequest("正在执行更新，请勿重复操作".into()));
    }
    let mut lock_guard = UpdateLockGuard { armed: true };

    let current = app_version();
    let info = fetch_latest_release(current).await?;
    if parse_semver(&info.latest_version) <= parse_semver(current) {
        return Ok(Json(serde_json::json!({
            "ok": true,
            "updated": false,
            "current_version": current,
            "latest_version": info.latest_version,
            "restarting": false,
        })));
    }
    let tag = info.latest_version.trim();
    if !is_valid_release_tag(tag) {
        return Err(AppError::Internal(format!("无效的发布版本号: {tag}")));
    }

    let exe_path = std::env::current_exe()
        .map_err(|e| AppError::Internal(format!("无法定位当前程序路径: {e}")))?;
    if exe_path.to_string_lossy().ends_with(" (deleted)") {
        return Err(AppError::BadRequest(
            "当前进程的可执行文件已被替换，请先重启服务".into(),
        ));
    }
    let exe_dir = exe_path
        .parent()
        .ok_or_else(|| AppError::Internal("无法确定程序所在目录".into()))?;
    let tmp_path = exe_dir.join(format!(".korafs-update-{}.tmp", uuid::Uuid::new_v4().simple()));

    struct TempFileGuard {
        path: std::path::PathBuf,
        armed: bool,
    }
    impl Drop for TempFileGuard {
        fn drop(&mut self) {
            if self.armed {
                let _ = std::fs::remove_file(&self.path);
            }
        }
    }
    let mut tmp_file = tokio::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp_path)
        .await
        .map_err(|e| {
            AppError::BadRequest(format!(
                "当前运行目录不可写，无法执行在线更新 ({e})，请使用升级脚本更新"
            ))
        })?;
    let mut tmp_guard = TempFileGuard {
        path: tmp_path.clone(),
        armed: true,
    };

    let base_url = format!("https://github.com/88860/korafs/releases/download/{tag}");
    let sha_url = format!("{base_url}/{RELEASE_BIN_NAME}.sha256");
    let sha_resp = update_api_client()
        .get(&sha_url)
        .header("User-Agent", build_info::USER_AGENT)
        .send()
        .await
        .map_err(|e| AppError::Internal(format!("下载校验文件失败: {e}")))?;
    if !sha_resp.status().is_success() {
        return Err(AppError::Internal(format!(
            "无法获取官方 SHA256 校验文件 (HTTP {})",
            sha_resp.status().as_u16()
        )));
    }
    let sha_text = sha_resp
        .text()
        .await
        .map_err(|e| AppError::Internal(format!("读取校验文件失败: {e}")))?;
    let expected_sha = parse_sha256_line(&sha_text)
        .ok_or_else(|| AppError::Internal("官方 SHA256 校验文件格式异常".into()))?;

    static UPDATE_DL_CLIENT: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
    let dl_client = UPDATE_DL_CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .connect_timeout(std::time::Duration::from_secs(15))
            .timeout(std::time::Duration::from_secs(300))
            .build()
            .unwrap_or_default()
    });
    let bin_url = format!("{base_url}/{RELEASE_BIN_NAME}");
    let resp = dl_client
        .get(&bin_url)
        .header("User-Agent", build_info::USER_AGENT)
        .send()
        .await
        .map_err(|e| AppError::Internal(format!("下载更新包失败: {e}")))?;
    if !resp.status().is_success() {
        return Err(AppError::Internal(format!(
            "下载更新包失败 (HTTP {})",
            resp.status().as_u16()
        )));
    }

    let mut stream = resp.bytes_stream();
    let mut hasher = Sha256::new();
    let mut header = Vec::with_capacity(4);
    let mut total_bytes: u64 = 0;
    while let Some(chunk_res) = stream.next().await {
        let chunk = chunk_res.map_err(|e| AppError::Internal(format!("读取更新包流失败: {e}")))?;
        if header.len() < 4 {
            let take = (4 - header.len()).min(chunk.len());
            header.extend_from_slice(&chunk[..take]);
            if header.len() == 4 && header.as_slice() != b"\x7fELF" {
                return Err(AppError::Internal(
                    "下载文件不是有效的 Linux ELF 可执行程序".into(),
                ));
            }
        }
        total_bytes = total_bytes.saturating_add(chunk.len() as u64);
        if total_bytes > MAX_UPDATE_BYTES {
            return Err(AppError::Internal("更新包体积超出安全上限".into()));
        }
        hasher.update(&chunk);
        tmp_file
            .write_all(&chunk)
            .await
            .map_err(|e| AppError::Internal(format!("写入更新临时文件失败: {e}")))?;
    }
    if header.as_slice() != b"\x7fELF" || total_bytes < MIN_UPDATE_BYTES {
        return Err(AppError::Internal("下载的更新包不完整或格式无效".into()));
    }
    tmp_file
        .flush()
        .await
        .map_err(|e| AppError::Internal(format!("刷新更新临时文件失败: {e}")))?;
    tmp_file
        .sync_all()
        .await
        .map_err(|e| AppError::Internal(format!("同步更新临时文件失败: {e}")))?;
    drop(tmp_file);

    let actual_sha = hex::encode(hasher.finalize());
    if actual_sha != expected_sha {
        return Err(AppError::Internal("更新包 SHA256 校验未通过，已中止替换".into()));
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&tmp_path, std::fs::Permissions::from_mode(0o755))
            .map_err(|e| AppError::Internal(format!("设置新版可执行权限失败: {e}")))?;
    }

    std::fs::rename(&tmp_path, &exe_path)
        .map_err(|e| AppError::Internal(format!("原子替换程序文件失败: {e}")))?;
    tmp_guard.armed = false;
    lock_guard.armed = false;

    let tag_owned = tag.to_string();
    tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        core.shutdown_token.cancel();
        let a2_cfg = core.live_config.read().await.downloaders.aria2.clone();
        if a2_cfg.enabled && !a2_cfg.rpc_url.trim().is_empty() {
            let a2 = korafs_downloader::aria2::Aria2Engine::new(a2_cfg);
            let _ = tokio::time::timeout(std::time::Duration::from_secs(2), a2.flush_state()).await;
        }
        webdav.stop().await;
        tls_mgr.stop().await;
        hls.kill_all().await;
        let _ = sqlx::query("PRAGMA wal_checkpoint(TRUNCATE)")
            .execute(&core.db)
            .await;
        tracing::info!("KoraFS 在线更新至 {} 完成，退出以触发 systemd 重启", tag_owned);
        std::process::exit(75);
    });

    Ok(Json(serde_json::json!({
        "ok": true,
        "updated": true,
        "current_version": current,
        "latest_version": tag,
        "restarting": true,
    })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semver_and_release_location_parsing() {
        assert_eq!(parse_semver("v1.0.0"), (1, 0, 0, true));
        assert!(parse_semver("v1.2.0") > parse_semver("v1.0.0"));
        assert!(parse_semver("v1.2.0") > parse_semver("v1.2.0-rc.1"));
        assert!(parse_semver("v1.0.0") == parse_semver("1.0.0"));
        assert_eq!(
            extract_release_tag_from_location("https://github.com/88860/korafs/releases/tag/v1.0.0"),
            Some("v1.0.0")
        );
        assert_eq!(
            extract_release_tag_from_location("https://github.com/88860/korafs/releases"),
            None
        );
        assert!(is_valid_release_tag("v1.0.0"));
        assert!(is_valid_release_tag("v2.0.0-rc.1"));
        assert!(!is_valid_release_tag("1.0.0"));
        assert!(!is_valid_release_tag("v1.0.0/../evil"));
        assert!(!is_valid_release_tag("v"));
        let sample_sha = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        assert_eq!(
            parse_sha256_line(&format!("{sample_sha}  korafs-linux-amd64\n")),
            Some(sample_sha.to_string())
        );
        assert_eq!(
            parse_sha256_line(&format!(
                "\n  {}  korafs-linux-amd64",
                sample_sha.to_ascii_uppercase()
            )),
            Some(sample_sha.to_string())
        );
        assert_eq!(parse_sha256_line("not-a-sha256  korafs-linux-amd64"), None);
    }
}
