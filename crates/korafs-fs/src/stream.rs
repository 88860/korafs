use crate::zip_stream::{write_store_zip_range, ZipPlan};
use axum::{
    body::Body,
    extract::{Extension, Path, Query, State},
    http::{header, HeaderMap, Method, StatusCode},
    response::Response,
    Json,
};
use korafs_auth::jwt::AuthUser;
use korafs_auth::share_sign::{sign_share, verify_share};
use korafs_core::context::{
    extract_client_ip_with_peer, resolve_server_base_url, CoreState, RequestPeerInfo,
};
use korafs_core::error::AppError;
use korafs_core::http_stream::{
    build_content_disposition, parse_byte_range, serve_file_read_optimal_for_user,
    serve_resolved_optimal,
};
use serde::{Deserialize, Serialize};
use sqlx::Row;
use tokio_util::io::ReaderStream;

fn check_link_rate_limit(
    core: &CoreState,
    headers: &HeaderMap,
    peer: Option<&RequestPeerInfo>,
) -> Result<(), AppError> {
    let ip = extract_client_ip_with_peer(
        headers,
        peer.map(|p| p.peer_ip),
        &core.config.server.trusted_proxies,
    );
    let now = chrono::Utc::now().timestamp();
    let (count, _) = korafs_core::context::record_bounded_rate_limit(&core.link_limiter, &ip, now, 60, 16_384);
    if count > 240 {
        return Err(AppError::TooManyRequests("请求过于频繁".into()));
    }
    Ok(())
}

/// 生成不含敏感关键词的中性 URL 文件尾缀（防止迅雷等客户端通过 URL 正则触发误报拦截）
fn build_neutral_slug(token: &str, real_name: &str, is_dir: bool) -> String {
    let short = &token[..token.len().min(8)];
    if is_dir {
        return format!("archive_{short}.zip");
    }
    let ext = real_name
        .rsplit_once('.')
        .map(|(_, e)| e.trim().to_ascii_lowercase())
        .filter(|e| !e.is_empty() && e.len() <= 10 && e.chars().all(|c| c.is_ascii_alphanumeric()))
        .unwrap_or_else(|| "bin".into());
    format!("package_{short}.{ext}")
}

const MULTI_SHARE_PREFIX: &str = "::multi::";

fn encode_multi_paths(paths: &[String]) -> String {
    let mut normalized: Vec<String> = paths
        .iter()
        .map(|s| s.trim_matches('/').to_string())
        .filter(|s| !s.is_empty())
        .collect();
    normalized.sort();
    normalized.dedup();
    format!("{}{}", MULTI_SHARE_PREFIX, serde_json::to_string(&normalized).unwrap_or_else(|_| "[]".into()))
}

fn decode_multi_paths(rel_path: &str) -> Option<Vec<String>> {
    let json = rel_path.strip_prefix(MULTI_SHARE_PREFIX)?;
    let list: Vec<String> = serde_json::from_str(json).ok()?;
    if list.is_empty() { None } else { Some(list) }
}

fn multi_share_filename(paths: &[String]) -> String {
    let first = paths
        .first()
        .and_then(|p| p.rsplit('/').next())
        .filter(|s| !s.is_empty())
        .unwrap_or("archive");
    let stem = first
        .rsplit_once('.')
        .filter(|(s, e)| !s.is_empty() && !e.is_empty() && e.len() <= 10)
        .map(|(s, _)| s)
        .unwrap_or(first);
    format!("{}_等{}项.zip", stem, paths.len())
}

#[derive(Deserialize)]
pub struct CreateShareReq {
    pub mount: String,
    #[serde(default)]
    pub path: String,
    /// 多文件/文件夹联合打包分享路径列表（>=2 项时生成单一流式 ZIP 分享链接）
    #[serde(default)]
    pub paths: Option<Vec<String>>,
    /// <=0 或 None 代表永久有效；正数代表有效小时数（如 24=1天, 168=7天, 720=30天）
    pub ttl_hours: Option<i64>,
}

#[derive(Serialize)]
pub struct ShareResponse {
    pub token: String,
    pub filename: String,
    pub expires_at: Option<i64>,
    pub direct_url: String,
    pub safe_url: String,
    pub is_dir: bool,
}

#[derive(Serialize)]
pub struct ManagedShareItem {
    pub token: String,
    pub filename: String,
    pub rel_path: String,
    pub is_dir: bool,
    pub expires_at: Option<i64>,
    pub download_count: i64,
    pub created_at: i64,
    pub direct_url: String,
    pub safe_url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub created_by_username: Option<String>,
}

fn build_share_urls(base: &str, token: &str, slug: &str, exp: i64, secret: &str) -> (String, String) {
    let sig = sign_share(token, exp, secret);
    let direct_url = format!("{base}/d/{token}/{slug}?exp={exp}&sign={sig}");
    let short = &token[..token.len().min(8)];
    let safe_url = format!("{base}/d/{token}/data_{short}.bin?exp={exp}&sign={sig}&dl=thunder");
    (direct_url, safe_url)
}

fn compute_share_exp(ttl_hours: Option<i64>, now: i64) -> (i64, Option<i64>) {
    let exp = ttl_hours
        .filter(|&h| h > 0)
        .map(|h| now.saturating_add(h.clamp(1, 24 * 365 * 10).saturating_mul(3600)))
        .unwrap_or(0);
    let exp_opt = if exp > 0 { Some(exp) } else { None };
    (exp, exp_opt)
}

fn split_stored_mount(mount_name: &str) -> (&str, &str) {
    if let Some(dir) = mount_name.strip_prefix("dir:") {
        ("root", dir)
    } else {
        (mount_name, "")
    }
}

pub async fn create_share(
    user: AuthUser,
    headers: HeaderMap,
    peer: Option<Extension<RequestPeerInfo>>,
    State(core): State<CoreState>,
    Json(req): Json<CreateShareReq>,
) -> Result<Json<ShareResponse>, AppError> {
    if user.readonly {
        return Err(AppError::Forbidden("只读账号无权创建分享".into()));
    }
    let raw_multi: Vec<String> = req
        .paths
        .as_ref()
        .map(|list| list.iter().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect())
        .unwrap_or_default();
    if raw_multi.len() > 500 {
        return Err(AppError::BadRequest("单次联合分享数量超出上限（500）".into()));
    }

    let (resolved_mount_name, stored_rel, is_dir, filename) = if raw_multi.len() >= 2 {
        let mut clean_rels = Vec::with_capacity(raw_multi.len());
        let mut resolved_name = String::new();
        for p in &raw_multi {
            let (m, full, clean_rel) = core.mounts.resolve_for_user(&req.mount, p, &user.root_dir, user.readonly, user.can_access_hidden())?;
            if resolved_name.is_empty() {
                resolved_name = m.name;
            }
            let meta = tokio::fs::metadata(&full).await.ok();
            if !meta.is_some_and(|md| md.is_dir() || md.is_file()) {
                return Err(AppError::BadRequest("分享目标必须是文件或文件夹".into()));
            }
            if clean_rel.is_empty() {
                return Err(AppError::BadRequest("不能直接分享整个根目录".into()));
            }
            clean_rels.push(clean_rel);
        }
        let encoded = encode_multi_paths(&clean_rels);
        let decoded = decode_multi_paths(&encoded).unwrap_or(clean_rels);
        let fname = multi_share_filename(&decoded);
        (resolved_name, encoded, true, fname)
    } else {
        let target_path = raw_multi.first().map(|s| s.as_str()).unwrap_or(req.path.as_str());
        let (m, full, clean_rel) = core.mounts.resolve_for_user(&req.mount, target_path, &user.root_dir, user.readonly, user.can_access_hidden())?;
        if clean_rel.is_empty() {
            return Err(AppError::BadRequest("不能直接分享整个根目录".into()));
        }
        let meta = tokio::fs::metadata(&full).await.ok();
        let is_dir = meta.as_ref().is_some_and(|md| md.is_dir());
        if !meta.is_some_and(|md| md.is_dir() || md.is_file()) {
            return Err(AppError::BadRequest("分享目标必须是文件或文件夹".into()));
        }
        let base_name = full
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|s| !s.is_empty())
            .unwrap_or(if is_dir { "archive" } else { "file" });
        let fname = if is_dir { format!("{base_name}.zip") } else { base_name.to_string() };
        (m.name, clean_rel, is_dir, fname)
    };

    let now = chrono::Utc::now().timestamp();
    let (exp, exp_opt) = compute_share_exp(req.ttl_hours, now);
    // 严格持久化已解析的规范挂载名（严禁原样落库客户端传入的 req.mount，防止 "dir:" 前缀注入）
    let stored_mount = if !user.root_dir.trim().is_empty() {
        format!("dir:{}", user.root_dir.trim())
    } else {
        resolved_mount_name
    };

    // 先清理过期分享，再查询同一账号对同一路径（或同一多选集合）是否已存在分享：存在则静默复用并刷新有效期
    let _ = sqlx::query("DELETE FROM shares WHERE expires_at IS NOT NULL AND expires_at > 0 AND expires_at < ?1")
        .bind(now)
        .execute(&core.db)
        .await;

    let existing_token: Option<String> = sqlx::query_scalar(
        "SELECT token FROM shares WHERE created_by = ?1 AND mount = ?2 AND rel_path = ?3 LIMIT 1",
    )
    .bind(user.user_id)
    .bind(&stored_mount)
    .bind(&stored_rel)
    .fetch_optional(&core.db)
    .await?;

    let token = if let Some(tok) = existing_token {
        sqlx::query("UPDATE shares SET expires_at = ?1, max_downloads = NULL, download_count = 0 WHERE token = ?2 AND created_by = ?3")
            .bind(exp_opt)
            .bind(&tok)
            .bind(user.user_id)
            .execute(&core.db)
            .await?;
        core.dl_dedup.retain(|(t, _), _| t != &tok);
        tok
    } else {
        let tok = format!("{}{}", uuid::Uuid::new_v4().simple(), &uuid::Uuid::new_v4().simple().to_string()[..8]);
        sqlx::query("INSERT INTO shares (token, mount, rel_path, expires_at, max_downloads, created_by, created_at) VALUES (?1,?2,?3,?4,NULL,?5,?6)")
            .bind(&tok)
            .bind(&stored_mount)
            .bind(&stored_rel)
            .bind(exp_opt)
            .bind(user.user_id)
            .bind(now)
            .execute(&core.db)
            .await?;
        tok
    };

    let slug = build_neutral_slug(&token, &filename, is_dir);
    let base = resolve_server_base_url(
        &headers,
        peer.as_ref().map(|e| &e.0),
        &core.config.server.trusted_proxies,
        &core.config.server.listen,
    );
    let (direct_url, safe_url) = build_share_urls(&base, &token, &slug, exp, &core.config.auth.share_hmac_secret);

    Ok(Json(ShareResponse {
        token,
        filename,
        expires_at: exp_opt,
        direct_url,
        safe_url,
        is_dir,
    }))
}

pub async fn list_my_shares(
    user: AuthUser,
    headers: HeaderMap,
    peer: Option<Extension<RequestPeerInfo>>,
    State(core): State<CoreState>,
) -> Result<Json<Vec<ManagedShareItem>>, AppError> {
    let now = chrono::Utc::now().timestamp();
    let _ = sqlx::query("DELETE FROM shares WHERE expires_at IS NOT NULL AND expires_at > 0 AND expires_at < ?1")
        .bind(now)
        .execute(&core.db)
        .await;

    let rows = if user.is_admin() {
        sqlx::query(
            "SELECT s.token, s.mount, s.rel_path, s.expires_at, s.download_count, s.created_at, u.username AS created_by_username
             FROM shares s LEFT JOIN users u ON s.created_by = u.id
             ORDER BY s.created_at DESC",
        )
        .fetch_all(&core.db)
        .await?
    } else {
        sqlx::query(
            "SELECT s.token, s.mount, s.rel_path, s.expires_at, s.download_count, s.created_at, u.username AS created_by_username
             FROM shares s LEFT JOIN users u ON s.created_by = u.id
             WHERE s.created_by = ?1
             ORDER BY s.created_at DESC",
        )
        .bind(user.user_id)
        .fetch_all(&core.db)
        .await?
    };

    let base = resolve_server_base_url(
        &headers,
        peer.as_ref().map(|e| &e.0),
        &core.config.server.trusted_proxies,
        &core.config.server.listen,
    );
    let mut out = Vec::with_capacity(rows.len());
    for r in rows {
        let token: String = r.get("token");
        let mount_name: String = r.get("mount");
        let rel_path: String = r.get("rel_path");
        let expires_at: Option<i64> = r.get("expires_at");
        let download_count: i64 = r.get("download_count");
        let created_at: i64 = r.get("created_at");

        let (eff_mount, user_root) = split_stored_mount(&mount_name);
        let (is_dir, filename) = if let Some(multi_paths) = decode_multi_paths(&rel_path) {
            let mut any_exists = false;
            let mut all_missing = true;
            for mp in &multi_paths {
                match core.mounts.resolve_read_for_user(eff_mount, mp, user_root, true) {
                    Ok((_, p, _)) => {
                        match tokio::fs::metadata(&p).await {
                            Ok(_) => {
                                any_exists = true;
                                all_missing = false;
                            }
                            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                            Err(_) => {
                                all_missing = false;
                            }
                        }
                    }
                    Err(AppError::NotFound(_)) => {}
                    Err(_) => {
                        all_missing = false;
                    }
                }
            }
            if !any_exists && all_missing {
                let _ = sqlx::query("DELETE FROM shares WHERE token = ?1").bind(&token).execute(&core.db).await;
                continue;
            }
            (true, multi_share_filename(&multi_paths))
        } else {
            let is_dir = match core.mounts.resolve_read_for_user(eff_mount, &rel_path, user_root, true) {
                Ok((_, p, _)) => match tokio::fs::metadata(&p).await {
                    Ok(md) => md.is_dir(),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                        let _ = sqlx::query("DELETE FROM shares WHERE token = ?1").bind(&token).execute(&core.db).await;
                        continue;
                    }
                    Err(_) => false,
                },
                Err(AppError::NotFound(_)) => {
                    let _ = sqlx::query("DELETE FROM shares WHERE token = ?1").bind(&token).execute(&core.db).await;
                    continue;
                }
                Err(_) => false,
            };
            let raw_name = rel_path.rsplit('/').next().filter(|s| !s.is_empty()).unwrap_or("root");
            let filename = if is_dir { format!("{raw_name}.zip") } else { raw_name.to_string() };
            (is_dir, filename)
        };
        let slug = build_neutral_slug(&token, &filename, is_dir);
        let exp = expires_at.unwrap_or(0);
        let (direct_url, safe_url) = build_share_urls(&base, &token, &slug, exp, &core.config.auth.share_hmac_secret);

        let created_by_username: Option<String> = r.try_get("created_by_username").ok().flatten();
        out.push(ManagedShareItem {
            token,
            filename,
            rel_path,
            is_dir,
            expires_at,
            download_count,
            created_at,
            direct_url,
            safe_url,
            created_by_username,
        });
    }
    Ok(Json(out))
}

#[derive(Deserialize)]
pub struct UpdateShareReq {
    pub ttl_hours: Option<i64>,
}

pub async fn update_my_share(
    user: AuthUser,
    headers: HeaderMap,
    peer: Option<Extension<RequestPeerInfo>>,
    State(core): State<CoreState>,
    Path(token): Path<String>,
    Json(req): Json<UpdateShareReq>,
) -> Result<Json<ManagedShareItem>, AppError> {
    if user.readonly {
        return Err(AppError::Forbidden("只读账号无权修改分享".into()));
    }
    let row = if user.is_admin() {
        sqlx::query(
            "SELECT s.mount, s.rel_path, s.download_count, s.created_at, u.username AS created_by_username
             FROM shares s LEFT JOIN users u ON s.created_by = u.id
             WHERE s.token = ?1",
        )
        .bind(&token)
        .fetch_optional(&core.db)
        .await?
    } else {
        sqlx::query(
            "SELECT s.mount, s.rel_path, s.download_count, s.created_at, u.username AS created_by_username
             FROM shares s LEFT JOIN users u ON s.created_by = u.id
             WHERE s.token = ?1 AND s.created_by = ?2",
        )
        .bind(&token)
        .bind(user.user_id)
        .fetch_optional(&core.db)
        .await?
    }
    .ok_or_else(|| AppError::NotFound("分享记录不存在".into()))?;

    let now = chrono::Utc::now().timestamp();
    let (exp, exp_opt) = compute_share_exp(req.ttl_hours, now);

    if user.is_admin() {
        sqlx::query("UPDATE shares SET expires_at = ?1 WHERE token = ?2")
            .bind(exp_opt)
            .bind(&token)
            .execute(&core.db)
            .await?;
    } else {
        sqlx::query("UPDATE shares SET expires_at = ?1 WHERE token = ?2 AND created_by = ?3")
            .bind(exp_opt)
            .bind(&token)
            .bind(user.user_id)
            .execute(&core.db)
            .await?;
    }

    let mount_name: String = row.get("mount");
    let rel_path: String = row.get("rel_path");
    let download_count: i64 = row.get("download_count");
    let created_at: i64 = row.get("created_at");
    let (eff_mount, user_root) = split_stored_mount(&mount_name);
    let (is_dir, filename) = if let Some(multi_paths) = decode_multi_paths(&rel_path) {
        (true, multi_share_filename(&multi_paths))
    } else {
        let is_dir = match core
            .mounts
            .resolve_read_for_user(eff_mount, &rel_path, user_root, true)
        {
            Ok((_, p, _)) => tokio::fs::metadata(&p).await.is_ok_and(|md| md.is_dir()),
            Err(_) => false,
        };
        let raw_name = rel_path.rsplit('/').next().filter(|s| !s.is_empty()).unwrap_or("root");
        let filename = if is_dir { format!("{raw_name}.zip") } else { raw_name.to_string() };
        (is_dir, filename)
    };
    let slug = build_neutral_slug(&token, &filename, is_dir);
    let base = resolve_server_base_url(
        &headers,
        peer.as_ref().map(|e| &e.0),
        &core.config.server.trusted_proxies,
        &core.config.server.listen,
    );
    let (direct_url, safe_url) = build_share_urls(&base, &token, &slug, exp, &core.config.auth.share_hmac_secret);

    let created_by_username: Option<String> = row.try_get("created_by_username").ok().flatten();
    Ok(Json(ManagedShareItem {
        token,
        filename,
        rel_path,
        is_dir,
        expires_at: exp_opt,
        download_count,
        created_at,
        direct_url,
        safe_url,
        created_by_username,
    }))
}

pub async fn delete_my_share(
    user: AuthUser,
    State(core): State<CoreState>,
    Path(token): Path<String>,
) -> Result<Json<serde_json::Value>, AppError> {
    if user.readonly {
        return Err(AppError::Forbidden("只读账号无权删除分享".into()));
    }
    let res = if user.is_admin() {
        sqlx::query("DELETE FROM shares WHERE token = ?1")
            .bind(&token)
            .execute(&core.db)
            .await?
    } else {
        sqlx::query("DELETE FROM shares WHERE token = ?1 AND created_by = ?2")
            .bind(&token)
            .bind(user.user_id)
            .execute(&core.db)
            .await?
    };
    if res.rows_affected() == 0 {
        return Err(AppError::NotFound("分享记录不存在".into()));
    }
    Ok(Json(serde_json::json!({ "ok": true })))
}

#[derive(Deserialize)]
pub struct BatchDeleteSharesReq {
    pub tokens: Vec<String>,
}

pub async fn batch_delete_shares(
    user: AuthUser,
    State(core): State<CoreState>,
    Json(req): Json<BatchDeleteSharesReq>,
) -> Result<Json<serde_json::Value>, AppError> {
    if user.readonly {
        return Err(AppError::Forbidden("只读账号无权删除分享".into()));
    }
    if req.tokens.len() > 500 {
        return Err(AppError::BadRequest("单次批量删除分享数量超出上限（500）".into()));
    }
    let mut deleted = 0u64;
    let mut tx = core.db.begin().await?;
    for tok in req.tokens {
        let t = tok.trim();
        if t.is_empty() {
            continue;
        }
        let res = if user.is_admin() {
            sqlx::query("DELETE FROM shares WHERE token = ?1")
                .bind(t)
                .execute(&mut *tx)
                .await?
        } else {
            sqlx::query("DELETE FROM shares WHERE token = ?1 AND created_by = ?2")
                .bind(t)
                .bind(user.user_id)
                .execute(&mut *tx)
                .await?
        };
        deleted += res.rows_affected();
    }
    tx.commit().await?;
    Ok(Json(serde_json::json!({ "ok": true, "deleted": deleted })))
}

#[derive(Deserialize, Default)]
pub struct ShareQuery {
    #[serde(default)]
    pub exp: i64,
    #[serde(default)]
    pub sign: String,
    #[serde(default)]
    pub dl: String,
}

pub async fn download_shared(
    method: Method,
    headers: HeaderMap,
    peer: Option<Extension<RequestPeerInfo>>,
    State(core): State<CoreState>,
    Path((token, _slug_name)): Path<(String, String)>,
    Query(q): Query<ShareQuery>,
) -> Result<Response, AppError> {
    check_link_rate_limit(&core, &headers, peer.as_ref().map(|e| &e.0))?;
    if !verify_share(&token, q.exp, &q.sign, &core.config.auth.share_hmac_secret) {
        return Err(AppError::Forbidden("分享链接无效或已过期".into()));
    }
    let now = chrono::Utc::now().timestamp();
    let row = sqlx::query("SELECT mount, rel_path, expires_at, max_downloads, download_count, created_by FROM shares WHERE token = ?1")
        .bind(&token)
        .fetch_optional(&core.db)
        .await?
        .ok_or_else(|| AppError::NotFound("分享链接不存在或已失效".into()))?;

    if let Some(db_exp) = row.get::<Option<i64>, _>("expires_at")
        && db_exp > 0
        && now > db_exp
    {
        let _ = sqlx::query("DELETE FROM shares WHERE token = ?1").bind(&token).execute(&core.db).await;
        return Err(AppError::Forbidden("分享链接已到期失效".into()));
    }
    if db_exp_mismatch(row.get::<Option<i64>, _>("expires_at"), q.exp) {
        return Err(AppError::Forbidden("分享链接已更新或失效".into()));
    }

    let mount_name: String = row.get("mount");
    let rel_path: String = row.get("rel_path");
    let created_by: i64 = row.get("created_by");
    let Some(creator) = korafs_auth::jwt::load_cached_user_row(&core, created_by)
        .await
        .ok()
        .flatten()
    else {
        return Err(AppError::Forbidden("分享创建账号已不存在".into()));
    };
    let (eff_mount, user_root) = split_stored_mount(&mount_name);
    if creator.role != "admin" {
        if mount_name.starts_with("dir:") {
            if creator.root_dir.trim() != user_root.trim() {
                return Err(AppError::Forbidden("创建者目录权限已变更，分享已失效".into()));
            }
        } else if !creator.root_dir.trim().is_empty() {
            return Err(AppError::Forbidden("创建者目录权限已变更，分享已失效".into()));
        }
    }
    let creator_can_hidden = creator.role == "admin" || (!creator.readonly && creator.allow_hidden);

    if !creator_can_hidden {
        let has_hidden = if let Some(multi) = decode_multi_paths(&rel_path) {
            multi.iter().any(|p| korafs_core::sandbox::has_hidden_segment(p))
        } else {
            korafs_core::sandbox::has_hidden_segment(&rel_path)
        };
        if has_hidden {
            return Err(AppError::Forbidden("分享包含隐藏文件且创建者权限已变更".into()));
        }
    }

    let is_thunder_dl = q.dl.eq_ignore_ascii_case("thunder");
    let multi_opt = decode_multi_paths(&rel_path);
    let mut pre_entries: Vec<(std::path::PathBuf, String)> = Vec::new();
    let mut single_full: Option<(std::path::PathBuf, bool)> = None;
    if let Some(ref multi_paths) = multi_opt {
        pre_entries.reserve(multi_paths.len());
        let mut all_missing = true;
        for mp in multi_paths {
            match core.mounts.resolve_read_for_user(eff_mount, mp, user_root, creator_can_hidden) {
                Ok((_, full, _)) => match tokio::fs::metadata(&full).await {
                    Ok(_) => {
                        all_missing = false;
                        let label = full
                            .file_name()
                            .and_then(|n| n.to_str())
                            .filter(|s| !s.is_empty())
                            .unwrap_or("item")
                            .to_string();
                        pre_entries.push((full, label));
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(_) => {
                        all_missing = false;
                    }
                },
                Err(AppError::NotFound(_)) => {}
                Err(_) => {
                    all_missing = false;
                }
            }
        }
        if pre_entries.is_empty() {
            if all_missing {
                let _ = sqlx::query("DELETE FROM shares WHERE token = ?1").bind(&token).execute(&core.db).await;
                return Err(AppError::NotFound("分享文件已不存在，链接已自动移除".into()));
            }
            return Err(AppError::Forbidden("分享文件当前无法访问".into()));
        }
    } else {
        let (_, full, _) = core.mounts.resolve_read_for_user(eff_mount, &rel_path, user_root, creator_can_hidden)?;
        let meta = match tokio::fs::metadata(&full).await {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let _ = sqlx::query("DELETE FROM shares WHERE token = ?1").bind(&token).execute(&core.db).await;
                return Err(AppError::NotFound("分享文件已不存在，链接已自动移除".into()));
            }
            Err(e) => return Err(e.into()),
        };
        single_full = Some((full, meta.is_dir()));
    }

    let max_downloads = row.get::<Option<i64>, _>("max_downloads");
    let current_dl_count: i64 = row.get("download_count");
    let ip = extract_client_ip_with_peer(
        &headers,
        peer.as_ref().map(|p| p.0.peer_ip),
        &core.config.server.trusted_proxies,
    );
    let dedup_key = (token.clone(), ip);
    let in_dedup_window = core
        .dl_dedup
        .get(&dedup_key)
        .is_some_and(|last| now - *last <= 60);

    if let Some(limit) = max_downloads
        && current_dl_count >= limit
        && !in_dedup_window
    {
        return Err(AppError::Forbidden("分享下载次数已达上限".into()));
    }

    if method == Method::GET {
        let range_hdr = headers.get(header::RANGE).and_then(|v| v.to_str().ok()).unwrap_or("");
        // 仅忽略纯探测性质的 1 字节 Range=bytes=0-0；任意实质下载请求（含 bytes=1- 等分段续传）均受 60s IP 去重保护并原子计入次数
        if range_hdr.trim() != "bytes=0-0" {
            if core.dl_dedup.len() > 2048 {
                core.dl_dedup.retain(|_, last| now - *last <= 60);
                if core.dl_dedup.len() > 16_384 {
                    core.dl_dedup.clear();
                }
            }
            if !in_dedup_window {
                let res = sqlx::query(
                    "UPDATE shares SET download_count = download_count + 1 WHERE token = ?1 AND (max_downloads IS NULL OR download_count < max_downloads)",
                )
                .bind(&token)
                .execute(&core.db)
                .await?;
                if res.rows_affected() == 0 {
                    return Err(AppError::Forbidden("分享下载次数已达上限".into()));
                }
                core.dl_dedup.insert(dedup_key, now);
            }
        }
    }

    let mut resp = if let Some(multi_paths) = multi_opt {
        let zip_name = multi_share_filename(&multi_paths);
        stream_multi_zip(pre_entries, zip_name, false, method, &headers).await?
    } else {
        let (full, is_dir) = single_full.expect("single_full populated");
        if is_dir {
            let dir_label = full
                .file_name()
                .and_then(|n| n.to_str())
                .filter(|s| !s.is_empty())
                .unwrap_or("archive")
                .to_string();
            let zip_name = format!("{dir_label}.zip");
            stream_directory_zip(full, dir_label, zip_name, false, method, &headers).await?
        } else {
            serve_file_read_optimal_for_user(&core, eff_mount, &rel_path, user_root, creator_can_hidden, method, &headers, true).await?
        }
    };
    if is_thunder_dl {
        resp.headers_mut().insert(
            header::CONTENT_TYPE,
            header::HeaderValue::from_static("application/octet-stream"),
        );
        resp.headers_mut().insert(
            header::CACHE_CONTROL,
            header::HeaderValue::from_static("private, no-store, no-transform"),
        );
        resp.headers_mut().remove(header::ETAG);
        resp.headers_mut().remove(header::LAST_MODIFIED);
    }
    Ok(resp)
}

fn db_exp_mismatch(db_exp: Option<i64>, query_exp: i64) -> bool {
    match db_exp {
        Some(e) if e > 0 => e != query_exp,
        _ => query_exp != 0,
    }
}

async fn stream_directory_zip(
    full: std::path::PathBuf,
    dir_label: String,
    zip_name: String,
    include_hidden: bool,
    method: Method,
    headers: &HeaderMap,
) -> Result<Response, AppError> {
    let plan = tokio::task::spawn_blocking(move || ZipPlan::from_dir(&full, &dir_label, include_hidden))
        .await
        .map_err(|e| AppError::Internal(e.to_string()))??;
    stream_zip_plan(plan, zip_name, method, headers)
}

async fn stream_multi_zip(
    entries: Vec<(std::path::PathBuf, String)>,
    zip_name: String,
    include_hidden: bool,
    method: Method,
    headers: &HeaderMap,
) -> Result<Response, AppError> {
    let plan = tokio::task::spawn_blocking(move || ZipPlan::from_entries(&entries, include_hidden))
        .await
        .map_err(|e| AppError::Internal(e.to_string()))??;
    stream_zip_plan(plan, zip_name, method, headers)
}

fn stream_zip_plan(
    plan: ZipPlan,
    zip_name: String,
    method: Method,
    headers: &HeaderMap,
) -> Result<Response, AppError> {
    let total_zip = plan.total_size;
    let raw_neg_zero = headers
        .get(header::RANGE)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().strip_prefix("bytes="))
        .is_some_and(|spec| spec.trim() == "-0");
    let (mut start, mut end, mut is_partial) = parse_byte_range(headers, total_zip);
    if raw_neg_zero || (total_zip > 0 && (start >= total_zip || start > end)) {
        return Response::builder()
            .status(StatusCode::RANGE_NOT_SATISFIABLE)
            .header(header::CONTENT_RANGE, format!("bytes */{total_zip}"))
            .body(Body::empty())
            .map_err(|e| AppError::Internal(e.to_string()));
    }
    // 防止超大流式 ZIP 被尾部 Range 或 Data Descriptor 区间放大为全盘 CRC32 重算 DoS：按 RFC 9110 回退完整 200 流
    if is_partial {
        let req_len = end.saturating_sub(start);
        let hits_cd_tail = total_zip > 64 * 1024 * 1024
            && start > 0
            && end >= plan.cd_offset
            && req_len < total_zip / 2;
        let hits_large_dd = !hits_cd_tail && plan.entries.iter().any(|e| {
            if e.is_dir || e.size <= 16 * 1024 * 1024 {
                return false;
            }
            let lfh_len = 30 + e.archive_name.len() as u64 + if e.is_zip64_size { 20 } else { 0 };
            let dd_start = e.local_offset + lfh_len + e.size;
            let dd_end = dd_start + if e.is_zip64_size { 24 } else { 16 };
            dd_end > start && dd_start <= end && req_len < e.size / 2
        });
        if hits_cd_tail || hits_large_dd {
            start = 0;
            end = total_zip.saturating_sub(1);
            is_partial = false;
        }
    }
    let content_len = if total_zip == 0 { 0 } else { end.saturating_sub(start) + 1 };

    let mut builder = Response::builder()
        .status(if is_partial { StatusCode::PARTIAL_CONTENT } else { StatusCode::OK })
        .header(header::CONTENT_TYPE, "application/zip")
        .header(header::CONTENT_DISPOSITION, build_content_disposition(&zip_name, true))
        .header(header::ACCEPT_RANGES, "bytes")
        .header(header::CONTENT_LENGTH, content_len)
        .header(header::CACHE_CONTROL, "no-store")
        .header("X-Content-Type-Options", "nosniff");
    if is_partial {
        builder = builder.header(header::CONTENT_RANGE, format!("bytes {start}-{end}/{total_zip}"));
    }

    if method == Method::HEAD || total_zip == 0 {
        return builder.body(Body::empty()).map_err(|e| AppError::Internal(e.to_string()));
    }

    let (writer, reader) = tokio::io::duplex(256 * 1024);
    tokio::spawn(async move {
        let _ = write_store_zip_range(plan, start, end, writer).await;
    });
    builder
        .body(Body::from_stream(ReaderStream::with_capacity(reader, 256 * 1024)))
        .map_err(|e| AppError::Internal(e.to_string()))
}

// ======================= 直接下载防复用直链票据（10min 未启动过期 + 2h 闲置过期 + 实时权限核验） =======================

#[derive(Deserialize)]
pub struct DirectTicketReq {
    pub mount: String,
    pub path: String,
}

#[derive(Serialize)]
pub struct DirectTicketResp {
    pub ticket: String,
    pub url: String,
}

pub async fn create_direct_ticket(
    user: AuthUser,
    headers: HeaderMap,
    peer: Option<Extension<RequestPeerInfo>>,
    State(core): State<CoreState>,
    Json(req): Json<DirectTicketReq>,
) -> Result<Json<DirectTicketResp>, AppError> {
    let (mount, full, clean_rel) = core.mounts.resolve_for_user(&req.mount, &req.path, &user.root_dir, user.readonly, user.can_access_hidden())?;
    let meta = tokio::fs::metadata(&full).await.ok();
    let is_dir = meta.as_ref().is_some_and(|md| md.is_dir());
    if !meta.is_some_and(|md| md.is_dir() || md.is_file()) {
        return Err(AppError::BadRequest("下载目标不存在".into()));
    }

    let ticket = format!("{}{}", uuid::Uuid::new_v4().simple(), &uuid::Uuid::new_v4().simple().to_string()[..8]);
    let now = chrono::Utc::now().timestamp();
    sqlx::query(
        "INSERT INTO direct_tickets (ticket, mount, rel_path, user_root, created_at, first_access_at, last_active_at, created_by)
         VALUES (?1,?2,?3,?4,?5,NULL,?5,?6)",
    )
    .bind(&ticket)
    .bind(&mount.name)
    .bind(&clean_rel)
    .bind(user.root_dir.trim())
    .bind(now)
    .bind(user.user_id)
    .execute(&core.db)
    .await?;

    let raw_name = full
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(if is_dir { "archive" } else { "file" });
    let slug = build_neutral_slug(&ticket, raw_name, is_dir);
    let sig = sign_share(&format!("dl:{ticket}"), 0, &core.config.auth.share_hmac_secret);
    let base = resolve_server_base_url(
        &headers,
        peer.as_ref().map(|e| &e.0),
        &core.config.server.trusted_proxies,
        &core.config.server.listen,
    );
    let url = format!("{base}/dl/{ticket}/{slug}?sign={sig}");

    Ok(Json(DirectTicketResp { ticket, url }))
}

#[derive(Deserialize, Default)]
pub struct DirectDownloadQuery {
    #[serde(default)]
    pub sign: String,
}

async fn stream_dir_as_zip_response(
    full: &std::path::Path,
    include_hidden: bool,
    method: Method,
    headers: &HeaderMap,
) -> Result<Response, AppError> {
    let dir_label = full
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("archive")
        .to_string();
    let zip_name = format!("{dir_label}.zip");
    stream_directory_zip(full.to_path_buf(), dir_label, zip_name, include_hidden, method, headers).await
}

pub async fn download_direct_ticket(
    method: Method,
    headers: HeaderMap,
    peer: Option<Extension<RequestPeerInfo>>,
    State(core): State<CoreState>,
    Path((ticket, _slug)): Path<(String, String)>,
    Query(q): Query<DirectDownloadQuery>,
) -> Result<Response, AppError> {
    check_link_rate_limit(&core, &headers, peer.as_ref().map(|e| &e.0))?;
    if !verify_share(&format!("dl:{ticket}"), 0, &q.sign, &core.config.auth.share_hmac_secret) {
        return Err(AppError::Forbidden("下载链接签名无效".into()));
    }

    let row = sqlx::query(
        "SELECT mount, rel_path, user_root, created_at, first_access_at, last_active_at, created_by FROM direct_tickets WHERE ticket = ?1",
    )
    .bind(&ticket)
    .fetch_optional(&core.db)
    .await?
    .ok_or_else(|| AppError::NotFound("直链已过期，请重新点击下载".into()))?;

    let now = chrono::Utc::now().timestamp();
    let created_at: i64 = row.get("created_at");
    let first_access_at: Option<i64> = row.get("first_access_at");
    let last_active: i64 = row.get("last_active_at");
    // 首次未启动超过 10 分钟或活跃后闲置超过 2 小时自动销毁（兼容 IDM / 迅雷 / Motrix 多线程接管与断点续传）
    if (first_access_at.is_none() && now - created_at > 600) || now - last_active > 7200 {
        let _ = sqlx::query("DELETE FROM direct_tickets WHERE ticket = ?1").bind(&ticket).execute(&core.db).await;
        return Err(AppError::Forbidden("下载直链已过期，请重新点击下载".into()));
    }
    if first_access_at.is_none() || now - last_active >= 60 {
        let _ = sqlx::query("UPDATE direct_tickets SET first_access_at = COALESCE(first_access_at, ?1), last_active_at = ?1 WHERE ticket = ?2")
            .bind(now)
            .bind(&ticket)
            .execute(&core.db)
            .await;
    }

    let mount_name: String = row.get("mount");
    let rel_path: String = row.get("rel_path");
    let user_root: String = row.get("user_root");
    let created_by: i64 = row.try_get("created_by").unwrap_or(0);
    let (live_root, _live_ro, live_allow_hidden) = korafs_auth::jwt::load_user_scope_by_id(&core, created_by).await?;
    if live_root.trim() != user_root.trim() {
        return Err(AppError::Forbidden("账号授权范围已变更，请重新获取下载链接".into()));
    }
    let (_, full, _) = core.mounts.resolve_read_for_user(&mount_name, &rel_path, &live_root, live_allow_hidden)?;

    let meta = tokio::fs::metadata(&full).await?;
    if meta.is_dir() {
        return stream_dir_as_zip_response(&full, live_allow_hidden, method, &headers).await;
    }

    let mut resp = korafs_core::http_stream::serve_path_with_range(&full, method, &headers, true).await?;
    resp.headers_mut()
        .insert(header::CACHE_CONTROL, header::HeaderValue::from_static("no-store"));
    Ok(resp)
}

#[derive(Deserialize)]
pub struct RawFileQuery {
    pub mount: String,
    pub path: String,
    #[serde(default)]
    pub download: String,
}

pub async fn download_authenticated(
    user: AuthUser,
    method: Method,
    headers: HeaderMap,
    State(core): State<CoreState>,
    Query(q): Query<RawFileQuery>,
) -> Result<Response, AppError> {
    let as_attachment = q.download == "1" || q.download.eq_ignore_ascii_case("true");
    let can_hidden = user.can_access_hidden();
    let (mount, full, clean_rel) =
        core.mounts.resolve_for_user(&q.mount, &q.path, &user.root_dir, user.readonly, can_hidden)?;
    if as_attachment && tokio::fs::metadata(&full).await.is_ok_and(|m| m.is_dir()) {
        return stream_dir_as_zip_response(&full, can_hidden, method, &headers).await;
    }
    serve_resolved_optimal(&core, &mount, &full, &clean_rel, &user.root_dir, method, &headers, as_attachment).await
}
