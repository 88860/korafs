use crate::{jwt, password};
use axum::{
    extract::{Extension, Path, State},
    http::HeaderMap,
    Json,
};
use axum_extra::extract::cookie::{Cookie, CookieJar, SameSite};
use korafs_core::context::{
    extract_client_ip_with_peer, is_https_request_with_peer, CoreState, RequestPeerInfo,
};
use korafs_core::error::AppError;
use serde::{Deserialize, Serialize};
use sqlx::Row;

// 固定高成本哑 Argon2id 哈希：在用户名不存在时执行同等耗时验证，消除用户名枚举时间差
const DUMMY_ARGON2_HASH: &str =
    "$argon2id$v=19$m=19456,t=2,p=1$c29tZXNhbHQxMjM0NTY3OA$RdescudvJCsgt3ub+b+dWRWJTmaaJObG";

#[derive(Deserialize)]
pub struct LoginRequest {
    pub username: String,
    pub password: String,
}

#[derive(Serialize)]
pub struct UserInfo {
    pub id: i64,
    pub username: String,
    pub role: String,
    pub root_dir: String,
    pub readonly: bool,
    pub allow_hidden: bool,
}

async fn verify_password_async(pw: String, hash: String) -> bool {
    tokio::task::spawn_blocking(move || password::verify_password(&pw, &hash))
        .await
        .unwrap_or(false)
}

async fn hash_password_async(pw: String) -> Result<String, AppError> {
    tokio::task::spawn_blocking(move || password::hash_password(&pw).map_err(|e| e.to_string()))
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?
        .map_err(AppError::Internal)
}

const MAX_PASSWORD_BYTES: usize = 1024;

fn is_unique_violation(err: &sqlx::Error) -> bool {
    matches!(err, sqlx::Error::Database(db_err) if db_err.message().contains("UNIQUE"))
}

pub async fn login(
    headers: HeaderMap,
    peer: Option<Extension<RequestPeerInfo>>,
    State(core): State<CoreState>,
    jar: CookieJar,
    Json(req): Json<LoginRequest>,
) -> Result<(CookieJar, Json<UserInfo>), AppError> {
    if req.password.len() > MAX_PASSWORD_BYTES {
        return Err(AppError::Unauthorized("用户名或密码错误".into()));
    }
    let peer_ref = peer.as_ref().map(|e| &e.0);
    let ip = extract_client_ip_with_peer(
        &headers,
        peer_ref.map(|p| p.peer_ip),
        &core.config.server.trusted_proxies,
    );
    let now = chrono::Utc::now().timestamp();
    let norm_user = req.username.trim().to_ascii_lowercase();
    let user_key = format!("{ip}\0{norm_user}");
    let global_user_key = format!("u\0{norm_user}");
    // 在异步 Argon2 校验前原子递增并判定上限，阻止并发请求绕过重试限制
    let (ip_count, _) = korafs_core::context::record_bounded_rate_limit(&core.login_limiter, &ip, now, 300, 16_384);
    let (acct_count, _) = korafs_core::context::record_bounded_rate_limit(&core.login_limiter, &user_key, now, 300, 16_384);
    let (global_count, _) = korafs_core::context::record_bounded_rate_limit(&core.login_limiter, &global_user_key, now, 300, 16_384);
    if ip_count > 20 || acct_count > 8 || global_count > 30 {
        return Err(AppError::TooManyRequests("登录尝试过于频繁，请 5 分钟后再试".into()));
    }

    let row_opt = sqlx::query("SELECT id, username, password_hash, session_version, role, root_dir, readonly, allow_hidden FROM users WHERE username = ?1")
        .bind(req.username.trim())
        .fetch_optional(&core.db)
        .await?;

    let Some(row) = row_opt else {
        let _ = verify_password_async(req.password.clone(), DUMMY_ARGON2_HASH.to_string()).await;
        return Err(AppError::Unauthorized("用户名或密码错误".into()));
    };

    let id: i64 = row.get("id");
    let username: String = row.get("username");
    let hash: String = row.get("password_hash");
    let session_version: i64 = row.get("session_version");
    let role: String = row.get("role");
    let root_dir: String = row.get("root_dir");
    let (readonly, allow_hidden) = normalize_user_flags(
        &role,
        row.get::<i64, _>("readonly") != 0,
        row.get::<i64, _>("allow_hidden") != 0,
    );

    if !verify_password_async(req.password.clone(), hash.clone()).await {
        return Err(AppError::Unauthorized("用户名或密码错误".into()));
    }

    // 仅清除当前 (ip, username) 成功账户计数，绝不让低权账号登录清零 IP 维度的失败记录
    core.login_limiter.remove(&user_key);
    for key in [&ip, &global_user_key] {
        if let Some(mut e) = core.login_limiter.get_mut(key)
            && e.value().0 > 0
        {
            e.value_mut().0 -= 1;
        }
    }
    let token = jwt::sign_token(id, &username, &role, &hash, session_version, &core.config.auth)?;
    let secure = is_https_request_with_peer(&headers, peer_ref, &core.config.server.trusted_proxies);
    let cookie = build_auth_cookie(token, secure);

    let visible_root = if role == "admin" { root_dir } else { String::new() };
    Ok((jar.add(cookie), Json(UserInfo { id, username, role, root_dir: visible_root, readonly, allow_hidden })))
}

fn normalize_user_flags(role: &str, raw_readonly: bool, raw_allow_hidden: bool) -> (bool, bool) {
    let readonly = raw_readonly && role != "admin";
    let allow_hidden = role == "admin" || (!readonly && raw_allow_hidden);
    (readonly, allow_hidden)
}

fn build_auth_cookie(token: String, secure: bool) -> Cookie<'static> {
    Cookie::build(("korafs_token", token))
        .path("/")
        .http_only(true)
        .secure(secure)
        .same_site(SameSite::Lax)
        .build()
}

pub async fn logout(
    headers: HeaderMap,
    peer: Option<Extension<RequestPeerInfo>>,
    State(core): State<CoreState>,
    jar: CookieJar,
) -> CookieJar {
    if let Ok(user) = jwt::load_auth_user_from_headers(&core, &headers).await {
        let _ = sqlx::query("UPDATE users SET session_version = session_version + 1 WHERE id = ?1")
            .bind(user.user_id)
            .execute(&core.db)
            .await;
        core.invalidate_auth_cache(user.user_id);
    }
    let secure = is_https_request_with_peer(
        &headers,
        peer.as_ref().map(|e| &e.0),
        &core.config.server.trusted_proxies,
    );
    let removal = build_auth_cookie(String::new(), secure);
    jar.remove(removal)
}

pub async fn me(user: jwt::AuthUser) -> Json<UserInfo> {
    let allow_hidden = user.can_access_hidden();
    let visible_root = if user.is_admin() { user.root_dir } else { String::new() };
    Json(UserInfo {
        id: user.user_id,
        username: user.username,
        role: user.role,
        root_dir: visible_root,
        readonly: user.readonly,
        allow_hidden,
    })
}

#[derive(Deserialize)]
pub struct UpdateAccountRequest {
    #[serde(default)]
    pub current_password: Option<String>,
    pub new_username: Option<String>,
    pub new_password: Option<String>,
}

pub async fn update_account(
    user: jwt::AuthUser,
    headers: HeaderMap,
    peer: Option<Extension<RequestPeerInfo>>,
    State(core): State<CoreState>,
    jar: CookieJar,
    Json(req): Json<UpdateAccountRequest>,
) -> Result<(CookieJar, Json<UserInfo>), AppError> {
    let peer_ref = peer.as_ref().map(|e| &e.0);
    let ip = extract_client_ip_with_peer(
        &headers,
        peer_ref.map(|p| p.peer_ip),
        &core.config.server.trusted_proxies,
    );
    let limit_key = format!("acct:{}:{ip}", user.user_id);
    let now = chrono::Utc::now().timestamp();
    let cur_pw = req
        .current_password
        .as_deref()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| AppError::Unauthorized("请输入当前密码".into()))?;
    if cur_pw.len() > MAX_PASSWORD_BYTES {
        return Err(AppError::Unauthorized("当前密码错误".into()));
    }
    // 在异步 Argon2 校验前原子递增计数，防止并发请求突破 8 次上限
    let (fails, _) = korafs_core::context::record_bounded_rate_limit(&core.login_limiter, &limit_key, now, 300, 16_384);
    if fails > 8 {
        return Err(AppError::TooManyRequests("密码校验失败次数过多，请 5 分钟后再试".into()));
    }

    let row = sqlx::query("SELECT id, username, password_hash, session_version, role, root_dir, readonly, allow_hidden FROM users WHERE id = ?1")
        .bind(user.user_id)
        .fetch_optional(&core.db)
        .await?
        .ok_or_else(|| AppError::NotFound("账号不存在".into()))?;

    let old_username: String = row.get("username");
    let old_hash: String = row.get("password_hash");
    let old_sv: i64 = row.get("session_version");
    let role: String = row.get("role");
    let root_dir: String = row.get("root_dir");
    let (readonly, allow_hidden) = normalize_user_flags(
        &role,
        row.get::<i64, _>("readonly") != 0,
        row.get::<i64, _>("allow_hidden") != 0,
    );
    if !verify_password_async(cur_pw.to_string(), old_hash.clone()).await {
        return Err(AppError::Unauthorized("当前密码错误".into()));
    }
    core.login_limiter.remove(&limit_key);

    // 非管理员仅允许修改自己的密码，不允许改用户名或其他权限
    let next_username = if role == "admin" {
        req.new_username
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string())
            .unwrap_or_else(|| old_username.clone())
    } else {
        old_username.clone()
    };

    if next_username.chars().count() < 2 {
        return Err(AppError::BadRequest("用户名长度至少 2 个字符".into()));
    }

    let mut pw_changed = false;
    let next_hash = if let Some(new_pw) = req.new_password.as_deref().filter(|s| !s.is_empty()) {
        if new_pw.len() > MAX_PASSWORD_BYTES {
            return Err(AppError::BadRequest("新密码过长".into()));
        }
        if new_pw.chars().count() < 6 {
            return Err(AppError::BadRequest("新密码长度至少 6 位".into()));
        }
        pw_changed = true;
        hash_password_async(new_pw.to_string()).await?
    } else {
        old_hash
    };
    let next_sv = if pw_changed { old_sv.saturating_add(1) } else { old_sv };

    if let Err(e) = sqlx::query("UPDATE users SET username = ?1, password_hash = ?2, session_version = ?3 WHERE id = ?4")
        .bind(&next_username)
        .bind(&next_hash)
        .bind(next_sv)
        .bind(user.user_id)
        .execute(&core.db)
        .await
    {
        if is_unique_violation(&e) {
            return Err(AppError::BadRequest("该用户名已被占用".into()));
        }
        return Err(e.into());
    }
    core.invalidate_auth_cache(user.user_id);

    let token = jwt::sign_token(user.user_id, &next_username, &role, &next_hash, next_sv, &core.config.auth)?;
    let secure = is_https_request_with_peer(&headers, peer_ref, &core.config.server.trusted_proxies);
    let cookie = build_auth_cookie(token, secure);

    let visible_root = if role == "admin" { root_dir } else { String::new() };
    Ok((jar.add(cookie), Json(UserInfo { id: user.user_id, username: next_username, role, root_dir: visible_root, readonly, allow_hidden })))
}

#[derive(Serialize)]
pub struct AdminUserItem {
    pub id: i64,
    pub username: String,
    pub role: String,
    pub root_dir: String,
    pub readonly: bool,
    pub allow_hidden: bool,
    pub created_at: i64,
}

#[derive(Deserialize)]
pub struct CreateUserReq {
    pub username: String,
    pub password: String,
    #[serde(default = "default_user_role")]
    pub role: String,
    #[serde(default)]
    pub root_dir: String,
    #[serde(default)]
    pub readonly: bool,
    #[serde(default)]
    pub allow_hidden: bool,
}
fn default_user_role() -> String { "user".into() }

#[derive(Deserialize)]
pub struct AdminUpdateUserReq {
    pub role: Option<String>,
    pub root_dir: Option<String>,
    pub readonly: Option<bool>,
    pub allow_hidden: Option<bool>,
    pub new_password: Option<String>,
}

async fn validate_optional_dir(raw: &str) -> Result<String, AppError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(String::new());
    }
    let meta = tokio::fs::metadata(trimmed)
        .await
        .map_err(|_| AppError::BadRequest(format!("目录不存在或无法访问: {trimmed}")))?;
    if !meta.is_dir() {
        return Err(AppError::BadRequest(format!("目标路径不是文件夹: {trimmed}")));
    }
    Ok(trimmed.to_string())
}

pub async fn list_users(
    user: jwt::AuthUser,
    State(core): State<CoreState>,
) -> Result<Json<Vec<AdminUserItem>>, AppError> {
    if !user.is_admin() {
        return Err(AppError::Forbidden("仅管理员可查看账号列表".into()));
    }
    let rows = sqlx::query("SELECT id, username, role, root_dir, readonly, allow_hidden, created_at FROM users ORDER BY id ASC")
        .fetch_all(&core.db)
        .await?;
    Ok(Json(
        rows.into_iter()
            .map(|r| {
                let role: String = r.get("role");
                let (readonly, allow_hidden) = normalize_user_flags(
                    &role,
                    r.get::<i64, _>("readonly") != 0,
                    r.get::<i64, _>("allow_hidden") != 0,
                );
                AdminUserItem {
                    id: r.get("id"),
                    username: r.get("username"),
                    readonly,
                    allow_hidden,
                    role,
                    root_dir: r.get("root_dir"),
                    created_at: r.get("created_at"),
                }
            })
            .collect(),
    ))
}

pub async fn create_user(
    user: jwt::AuthUser,
    State(core): State<CoreState>,
    Json(req): Json<CreateUserReq>,
) -> Result<Json<AdminUserItem>, AppError> {
    if !user.is_admin() {
        return Err(AppError::Forbidden("仅管理员可创建账号".into()));
    }
    let uname = req.username.trim();
    if uname.chars().count() < 2 {
        return Err(AppError::BadRequest("用户名长度至少 2 个字符".into()));
    }
    if req.password.len() > MAX_PASSWORD_BYTES {
        return Err(AppError::BadRequest("密码过长".into()));
    }
    if req.password.chars().count() < 6 {
        return Err(AppError::BadRequest("密码长度至少 6 位".into()));
    }
    let role = if req.role == "admin" { "admin".to_string() } else { "user".to_string() };
    let root_dir = validate_optional_dir(&req.root_dir).await?;
    let (readonly, allow_hidden) = normalize_user_flags(&role, req.readonly, req.allow_hidden);
    let hash = hash_password_async(req.password).await?;
    let now = chrono::Utc::now().timestamp();

    let res = match sqlx::query(
        "INSERT INTO users (username, password_hash, role, root_dir, readonly, allow_hidden, created_at) VALUES (?1,?2,?3,?4,?5,?6,?7)",
    )
    .bind(uname)
    .bind(&hash)
    .bind(&role)
    .bind(&root_dir)
    .bind(if readonly { 1i64 } else { 0i64 })
    .bind(if allow_hidden { 1i64 } else { 0i64 })
    .bind(now)
    .execute(&core.db)
    .await
    {
        Ok(r) => r,
        Err(e) if is_unique_violation(&e) => {
            return Err(AppError::BadRequest("该用户名已存在".into()));
        }
        Err(e) => return Err(e.into()),
    };

    Ok(Json(AdminUserItem {
        id: res.last_insert_rowid(),
        username: uname.to_string(),
        role,
        root_dir,
        readonly,
        allow_hidden,
        created_at: now,
    }))
}

pub async fn admin_update_user(
    user: jwt::AuthUser,
    State(core): State<CoreState>,
    Path(target_id): Path<i64>,
    Json(req): Json<AdminUpdateUserReq>,
) -> Result<Json<AdminUserItem>, AppError> {
    if !user.is_admin() {
        return Err(AppError::Forbidden("仅管理员可修改其他账号权限".into()));
    }
    let row = sqlx::query("SELECT id, username, password_hash, role, root_dir, readonly, allow_hidden, created_at FROM users WHERE id = ?1")
        .bind(target_id)
        .fetch_optional(&core.db)
        .await?
        .ok_or_else(|| AppError::NotFound("账号不存在".into()))?;

    let username: String = row.get("username");
    let mut hash: String = row.get("password_hash");
    let mut role: String = row.get("role");
    let mut root_dir: String = row.get("root_dir");
    let prev_root_dir = root_dir.clone();
    let prev_readonly: bool = row.get::<i64, _>("readonly") != 0;
    let prev_allow_hidden: bool = role == "admin" || (!prev_readonly && row.get::<i64, _>("allow_hidden") != 0);
    let mut readonly: bool = prev_readonly;
    let mut allow_hidden: bool = row.get::<i64, _>("allow_hidden") != 0;
    let created_at: i64 = row.get("created_at");

    if let Some(next_role) = req.role {
        let normalized = if next_role == "admin" { "admin".to_string() } else { "user".to_string() };
        if target_id == user.user_id && normalized != "admin" {
            return Err(AppError::BadRequest("不能取消当前登录管理员自身的管理员权限".into()));
        }
        role = normalized;
    }
    if let Some(dir) = req.root_dir {
        root_dir = validate_optional_dir(&dir).await?;
    }
    if let Some(ro) = req.readonly {
        readonly = ro;
    }
    if let Some(ah) = req.allow_hidden {
        allow_hidden = ah;
    }
    let (readonly, allow_hidden) = normalize_user_flags(&role, readonly, allow_hidden);
    if let Some(pw) = req.new_password.as_deref().filter(|s| !s.is_empty()) {
        if pw.len() > MAX_PASSWORD_BYTES {
            return Err(AppError::BadRequest("新密码过长".into()));
        }
        if pw.chars().count() < 6 {
            return Err(AppError::BadRequest("新密码长度至少 6 位".into()));
        }
        hash = hash_password_async(pw.to_string()).await?;
    }

    sqlx::query("UPDATE users SET password_hash = ?1, role = ?2, root_dir = ?3, readonly = ?4, allow_hidden = ?5 WHERE id = ?6")
        .bind(&hash)
        .bind(&role)
        .bind(&root_dir)
        .bind(if readonly { 1i64 } else { 0i64 })
        .bind(if allow_hidden { 1i64 } else { 0i64 })
        .bind(target_id)
        .execute(&core.db)
        .await?;
    core.invalidate_auth_cache(target_id);

    let root_changed = root_dir != prev_root_dir;
    let downgraded_ro = readonly && !prev_readonly;
    let revoked_hidden = prev_allow_hidden && !allow_hidden;
    if root_changed || downgraded_ro || revoked_hidden {
        let task_ids: Vec<String> = sqlx::query_scalar("SELECT id FROM tasks WHERE user_id = ?1 AND status = 'running'")
            .bind(target_id)
            .fetch_all(&core.db)
            .await
            .unwrap_or_default();
        for tid in &task_ids {
            if let Some((_, tok)) = core.task_tokens.remove(tid) {
                tok.cancel();
            }
        }
        // 先清理磁盘 .korafs_uploads/<id> 临时分片目录，再删除数据库记录
        if let Ok(rows) = sqlx::query("SELECT id, mount FROM upload_sessions WHERE user_id = ?1")
            .bind(target_id)
            .fetch_all(&core.db)
            .await
        {
            for r in rows {
                let uid: String = r.get("id");
                let mcol: String = r.get("mount");
                let base_path = if let Some(dir) = mcol.strip_prefix("dir:") {
                    Some(std::path::PathBuf::from(dir))
                } else if !prev_root_dir.trim().is_empty() {
                    Some(std::path::PathBuf::from(prev_root_dir.trim()))
                } else {
                    core.mounts.get(&mcol).ok().map(|m| m.path)
                };
                if let Some(bp) = base_path {
                    let _ = tokio::fs::remove_dir_all(bp.join(".korafs_uploads").join(&uid)).await;
                }
            }
        }
        let _ = sqlx::query("DELETE FROM upload_sessions WHERE user_id = ?1")
            .bind(target_id)
            .execute(&core.db)
            .await;
    }
    if root_changed {
        let _ = sqlx::query("DELETE FROM shares WHERE created_by = ?1")
            .bind(target_id)
            .execute(&core.db)
            .await;
        let _ = sqlx::query("DELETE FROM direct_tickets WHERE created_by = ?1")
            .bind(target_id)
            .execute(&core.db)
            .await;
    } else if revoked_hidden {
        // 撤销隐藏访问权时，同步清理该账号已创建的隐藏路径分享（含 ::multi:: 多文件分享）与直链票据
        let rel_contains_hidden = |rp: &str| -> bool {
            if let Some(json_part) = rp.strip_prefix("::multi::")
                && let Ok(paths) = serde_json::from_str::<Vec<String>>(json_part)
            {
                return paths.iter().any(|p| korafs_core::sandbox::has_hidden_segment(p));
            }
            korafs_core::sandbox::has_hidden_segment(rp)
        };
        if let Ok(share_rows) = sqlx::query("SELECT token, rel_path FROM shares WHERE created_by = ?1")
            .bind(target_id)
            .fetch_all(&core.db)
            .await
        {
            for r in share_rows {
                let tok: String = r.get("token");
                let rp: String = r.get("rel_path");
                if rel_contains_hidden(&rp) {
                    let _ = sqlx::query("DELETE FROM shares WHERE token = ?1").bind(&tok).execute(&core.db).await;
                }
            }
        }
        if let Ok(ticket_rows) = sqlx::query("SELECT ticket, rel_path FROM direct_tickets WHERE created_by = ?1")
            .bind(target_id)
            .fetch_all(&core.db)
            .await
        {
            for r in ticket_rows {
                let tk: String = r.get("ticket");
                let rp: String = r.get("rel_path");
                if rel_contains_hidden(&rp) {
                    let _ = sqlx::query("DELETE FROM direct_tickets WHERE ticket = ?1").bind(&tk).execute(&core.db).await;
                }
            }
        }
    }

    Ok(Json(AdminUserItem { id: target_id, username, role, root_dir, readonly, allow_hidden, created_at }))
}

pub async fn delete_user(
    user: jwt::AuthUser,
    State(core): State<CoreState>,
    Path(target_id): Path<i64>,
) -> Result<Json<serde_json::Value>, AppError> {
    if !user.is_admin() {
        return Err(AppError::Forbidden("仅管理员可删除账号".into()));
    }
    if target_id == user.user_id {
        return Err(AppError::BadRequest("不能删除当前登录账号".into()));
    }

    // 1. 立即终止该用户所有正在运行的后台任务（释放进程/句柄并触发临时目录自动回滚清理）
    let task_ids: Vec<String> = sqlx::query_scalar("SELECT id FROM tasks WHERE user_id = ?1")
        .bind(target_id)
        .fetch_all(&core.db)
        .await
        .unwrap_or_default();
    for tid in &task_ids {
        if let Some((_, tok)) = core.task_tokens.remove(tid) {
            tok.cancel();
        }
    }

    // 2. 查询该用户遗留的分片上传会话，准备彻底清理磁盘临时分片目录
    let upload_rows = sqlx::query("SELECT id, mount FROM upload_sessions WHERE user_id = ?1")
        .bind(target_id)
        .fetch_all(&core.db)
        .await
        .unwrap_or_default();
    let target_root: String = sqlx::query_scalar("SELECT root_dir FROM users WHERE id = ?1")
        .bind(target_id)
        .fetch_optional(&core.db)
        .await
        .ok()
        .flatten()
        .unwrap_or_default();

    // 3. 在同一事务中原子删除所有关联数据库记录（零数据库残留）
    let mut tx = core.db.begin().await?;
    sqlx::query("DELETE FROM shares WHERE created_by = ?1")
        .bind(target_id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM direct_tickets WHERE created_by = ?1")
        .bind(target_id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM tasks WHERE user_id = ?1")
        .bind(target_id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM upload_sessions WHERE user_id = ?1")
        .bind(target_id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM users WHERE id = ?1")
        .bind(target_id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    core.invalidate_auth_cache(target_id);

    // 4. 清理该用户未完成分片上传的磁盘临时目录
    for row in upload_rows {
        let upload_id: String = row.get("id");
        let mount_col: String = row.get("mount");
        let (eff_mount, eff_root) = if let Some(dir) = mount_col.strip_prefix("dir:") {
            ("root", dir)
        } else {
            (mount_col.as_str(), target_root.as_str())
        };
        if let Ok((mount, _, _)) = core.mounts.resolve_for_user(eff_mount, "", eff_root, true, false) {
            let part_dir = mount.path.join(".korafs_uploads").join(&upload_id);
            let _ = tokio::fs::remove_dir_all(&part_dir).await;
        }
    }

    Ok(Json(serde_json::json!({ "ok": true })))
}
