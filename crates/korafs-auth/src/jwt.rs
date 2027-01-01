use axum::extract::{FromRef, FromRequestParts};
use axum::http::request::Parts;
use axum_extra::extract::CookieJar;
use jsonwebtoken::{decode, encode, Algorithm, DecodingKey, EncodingKey, Header, Validation};
use korafs_core::config::AuthConfig;
use korafs_core::context::CoreState;
use korafs_core::error::AppError;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

#[derive(Debug, Serialize, Deserialize)]
struct Claims {
    pub sub: i64,
    pub username: String,
    pub role: String,
    pub exp: usize,
    #[serde(default)]
    pub pwv: String,
    #[serde(default)]
    pub sv: i64,
}

#[derive(Debug, Clone)]
pub struct AuthUser {
    pub user_id: i64,
    pub username: String,
    pub role: String,
    pub root_dir: String,
    pub readonly: bool,
    pub allow_hidden: bool,
}

impl AuthUser {
    pub fn is_admin(&self) -> bool {
        self.role == "admin"
    }

    /// 管理员永久拥有隐藏文件查看与管理权限；只读账号绝对无权；普通读写账号需管理员在设置中单独授权
    pub fn can_access_hidden(&self) -> bool {
        self.is_admin() || (!self.readonly && self.allow_hidden)
    }
}

fn password_fingerprint(password_hash: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(password_hash.as_bytes());
    hex::encode(hasher.finalize())[..16].to_string()
}

pub fn sign_token(
    user_id: i64,
    username: &str,
    role: &str,
    password_hash: &str,
    session_version: i64,
    cfg: &AuthConfig,
) -> Result<String, AppError> {
    let ttl_secs = (cfg.token_ttl_hours.clamp(1, 87_600) as i64).saturating_mul(3600);
    let exp_i64 = chrono::Utc::now().timestamp().saturating_add(ttl_secs).max(0);
    let exp = usize::try_from(exp_i64).unwrap_or(usize::MAX);
    let claims = Claims {
        sub: user_id,
        username: username.into(),
        role: role.into(),
        exp,
        pwv: password_fingerprint(password_hash),
        sv: session_version,
    };
    encode(
        &Header::new(Algorithm::HS256),
        &claims,
        &EncodingKey::from_secret(cfg.jwt_secret.as_bytes()),
    )
    .map_err(|e| AppError::Internal(e.to_string()))
}

fn verify_headers(headers: &axum::http::HeaderMap, cfg: &AuthConfig) -> Result<(AuthUser, String, i64), AppError> {
    let jar = CookieJar::from_headers(headers);
    let token = jar
        .get("korafs_token")
        .map(|c| c.value().to_string())
        .or_else(|| {
            headers
                .get(axum::http::header::AUTHORIZATION)
                .and_then(|v| v.to_str().ok())
                .and_then(|s| s.strip_prefix("Bearer "))
                .map(|s| s.to_string())
        })
        .ok_or_else(|| AppError::Unauthorized("Unauthorized".into()))?;

    let validation = Validation::new(Algorithm::HS256);
    let data = decode::<Claims>(
        &token,
        &DecodingKey::from_secret(cfg.jwt_secret.as_bytes()),
        &validation,
    )
    .map_err(|_| AppError::Unauthorized("Unauthorized".into()))?;

    Ok((
        AuthUser {
            user_id: data.claims.sub,
            username: data.claims.username,
            role: data.claims.role,
            root_dir: String::new(),
            readonly: false,
            allow_hidden: false,
        },
        data.claims.pwv,
        data.claims.sv,
    ))
}

const AUTH_CACHE_TTL: std::time::Duration = std::time::Duration::from_secs(10);

pub async fn load_cached_user_row(
    core: &CoreState,
    uid: i64,
) -> Result<Option<korafs_core::context::CachedAuthUser>, AppError> {
    if let Some(hit) = core.get_cached_auth_user(uid, AUTH_CACHE_TTL) {
        return Ok(Some(hit));
    }
    let epoch = core.auth_cache_epoch();
    use sqlx::Row;
    let Some(row) = sqlx::query(
        "SELECT username, password_hash, session_version, role, root_dir, readonly, allow_hidden FROM users WHERE id = ?1",
    )
    .bind(uid)
    .fetch_optional(&core.db)
    .await?
    else {
        return Ok(None);
    };
    let role: String = row.get("role");
    let readonly = row.get::<i64, _>("readonly") != 0 && role != "admin";
    let allow_hidden = role == "admin" || (!readonly && row.get::<i64, _>("allow_hidden") != 0);
    let password_hash: String = row.get("password_hash");
    let fp = password_fingerprint(&password_hash);
    let cached = korafs_core::context::CachedAuthUser {
        username: row.get("username"),
        password_fingerprint: fp,
        session_version: row.get("session_version"),
        role,
        root_dir: row.get("root_dir"),
        readonly,
        allow_hidden,
        cached_at: std::time::Instant::now(),
    };
    core.put_cached_auth_user(uid, cached.clone(), epoch);
    Ok(Some(cached))
}

pub async fn load_user_scope_by_id(core: &CoreState, uid: i64) -> Result<(String, bool, bool), AppError> {
    let cached = load_cached_user_row(core, uid)
        .await?
        .ok_or_else(|| AppError::Unauthorized("Unauthorized".into()))?;
    Ok((cached.root_dir, cached.readonly, cached.allow_hidden))
}

pub(crate) async fn load_auth_user_from_headers(
    core: &CoreState,
    headers: &axum::http::HeaderMap,
) -> Result<AuthUser, AppError> {
    let (mut user, token_pwv, token_sv) = verify_headers(headers, &core.config.auth)?;
    let cached = load_cached_user_row(core, user.user_id)
        .await?
        .ok_or_else(|| AppError::Unauthorized("Unauthorized".into()))?;
    if !crate::password::ct_eq_bytes(token_pwv.as_bytes(), cached.password_fingerprint.as_bytes())
        || token_sv != cached.session_version
    {
        return Err(AppError::Unauthorized("会话已失效，请重新登录".into()));
    }
    user.username = cached.username;
    user.role = cached.role;
    user.root_dir = cached.root_dir;
    user.readonly = cached.readonly;
    user.allow_hidden = cached.allow_hidden;
    Ok(user)
}

impl<S> FromRequestParts<S> for AuthUser
where
    CoreState: FromRef<S>,
    S: Send + Sync,
{
    type Rejection = AppError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        let core = CoreState::from_ref(state);
        load_auth_user_from_headers(&core, &parts.headers).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jwt_sign_verify_and_password_fingerprint_revocation() {
        let cfg = AuthConfig {
            jwt_secret: "unit_test_jwt_secret_1234567890".into(),
            share_hmac_secret: "unit_test_hmac_secret".into(),
            token_ttl_hours: 24,
        };
        let hash1 = "$argon2id$v=19$m=19456,t=2,p=1$salt1$hash1";
        let hash2 = "$argon2id$v=19$m=19456,t=2,p=1$salt2$hash2";
        let tok = sign_token(7, "alice", "user", hash1, 2, &cfg).unwrap();

        let mut headers = axum::http::HeaderMap::new();
        headers.insert(
            axum::http::header::AUTHORIZATION,
            format!("Bearer {tok}").parse().unwrap(),
        );
        let (user, pwv, sv) = verify_headers(&headers, &cfg).unwrap();
        assert_eq!(user.user_id, 7);
        assert_eq!(sv, 2);
        assert_eq!(pwv, password_fingerprint(hash1));
        assert_ne!(pwv, password_fingerprint(hash2));

        let wrong_cfg = AuthConfig { jwt_secret: "wrong_secret".into(), ..cfg };
        assert!(verify_headers(&headers, &wrong_cfg).is_err());
    }

    #[tokio::test]
    async fn auth_cache_hits_and_invalidates_immediately() {
        let db = korafs_core::db::init_pool(":memory:").await.unwrap();
        sqlx::query(
            "INSERT INTO users (id, username, password_hash, role, root_dir, readonly, allow_hidden, created_at)
             VALUES (1, 'alice', 'hash_v1', 'user', '', 0, 0, 1)",
        )
        .execute(&db)
        .await
        .unwrap();
        let cfg = korafs_core::config::Config::default_local();
        let mounts = std::sync::Arc::new(korafs_core::sandbox::MountTable::from_config(&cfg.mounts));
        let (fs_events, _) = tokio::sync::broadcast::channel(4);
        let core = CoreState {
            config: std::sync::Arc::new(cfg.clone()),
            config_path: std::path::PathBuf::from("config.yaml"),
            live_config: std::sync::Arc::new(tokio::sync::RwLock::new(cfg)),
            db: db.clone(),
            mounts,
            dl_dedup: std::sync::Arc::new(Default::default()),
            task_tokens: std::sync::Arc::new(Default::default()),
            login_limiter: std::sync::Arc::new(Default::default()),
            link_limiter: std::sync::Arc::new(Default::default()),
            auth_cache: std::sync::Arc::new(Default::default()),
            auth_cache_epoch: std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)),
            last_media_stream_at: std::sync::Arc::new(std::sync::atomic::AtomicI64::new(0)),
            fs_events,
            shutdown_token: Default::default(),
        };
        let u1 = load_cached_user_row(&core, 1).await.unwrap().unwrap();
        assert_eq!(u1.password_fingerprint, password_fingerprint("hash_v1"));

        sqlx::query("UPDATE users SET password_hash = 'hash_v2' WHERE id = 1")
            .execute(&db)
            .await
            .unwrap();
        assert_eq!(load_cached_user_row(&core, 1).await.unwrap().unwrap().password_fingerprint, password_fingerprint("hash_v1"));
        core.invalidate_auth_cache(1);
        assert_eq!(load_cached_user_row(&core, 1).await.unwrap().unwrap().password_fingerprint, password_fingerprint("hash_v2"));
    }
}
