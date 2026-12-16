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
pub struct Claims {
    pub sub: i64,
    pub username: String,
    pub role: String,
    pub exp: usize,
    #[serde(default)]
    pub pwv: String,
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

pub fn password_fingerprint(password_hash: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(password_hash.as_bytes());
    hex::encode(hasher.finalize())[..16].to_string()
}

pub fn sign_token(
    user_id: i64,
    username: &str,
    role: &str,
    password_hash: &str,
    cfg: &AuthConfig,
) -> Result<String, AppError> {
    let exp = (chrono::Utc::now().timestamp() + (cfg.token_ttl_hours as i64) * 3600) as usize;
    let claims = Claims {
        sub: user_id,
        username: username.into(),
        role: role.into(),
        exp,
        pwv: password_fingerprint(password_hash),
    };
    encode(
        &Header::new(Algorithm::HS256),
        &claims,
        &EncodingKey::from_secret(cfg.jwt_secret.as_bytes()),
    )
    .map_err(|e| AppError::Internal(e.to_string()))
}

fn verify_headers(headers: &axum::http::HeaderMap, cfg: &AuthConfig) -> Result<(AuthUser, String), AppError> {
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
    ))
}

pub async fn load_user_scope_by_id(core: &CoreState, uid: i64) -> Result<(String, bool, bool), AppError> {
    use sqlx::Row;
    let row = sqlx::query("SELECT role, root_dir, readonly, allow_hidden FROM users WHERE id = ?1")
        .bind(uid)
        .fetch_optional(&core.db)
        .await?
        .ok_or_else(|| AppError::Unauthorized("Unauthorized".into()))?;
    let role: String = row.get("role");
    let root_dir: String = row.get("root_dir");
    let readonly = row.get::<i64, _>("readonly") != 0 && role != "admin";
    let allow_hidden = role == "admin" || (!readonly && row.get::<i64, _>("allow_hidden") != 0);
    Ok((root_dir, readonly, allow_hidden))
}

pub async fn load_auth_user_from_headers(
    core: &CoreState,
    headers: &axum::http::HeaderMap,
) -> Result<AuthUser, AppError> {
    use sqlx::Row;
    let (mut user, token_pwv) = verify_headers(headers, &core.config.auth)?;
    let row = sqlx::query("SELECT username, password_hash, role, root_dir, readonly, allow_hidden FROM users WHERE id = ?1")
        .bind(user.user_id)
        .fetch_optional(&core.db)
        .await?
        .ok_or_else(|| AppError::Unauthorized("Unauthorized".into()))?;
    let db_hash: String = row.get("password_hash");
    let expected_pwv = password_fingerprint(&db_hash);
    if token_pwv.len() != expected_pwv.len()
        || token_pwv
            .bytes()
            .zip(expected_pwv.bytes())
            .fold(0u8, |acc, (a, b)| acc | (a ^ b))
            != 0
    {
        return Err(AppError::Unauthorized("会话已失效，请重新登录".into()));
    }
    user.username = row.get("username");
    user.role = row.get("role");
    user.root_dir = row.get::<String, _>("root_dir");
    user.readonly = row.get::<i64, _>("readonly") != 0 && user.role != "admin";
    user.allow_hidden = user.role == "admin" || (!user.readonly && row.get::<i64, _>("allow_hidden") != 0);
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
        let tok = sign_token(7, "alice", "user", hash1, &cfg).unwrap();

        let mut headers = axum::http::HeaderMap::new();
        headers.insert(
            axum::http::header::AUTHORIZATION,
            format!("Bearer {tok}").parse().unwrap(),
        );
        let (user, pwv) = verify_headers(&headers, &cfg).unwrap();
        assert_eq!(user.user_id, 7);
        assert_eq!(pwv, password_fingerprint(hash1));
        assert_ne!(pwv, password_fingerprint(hash2));

        let wrong_cfg = AuthConfig { jwt_secret: "wrong_secret".into(), ..cfg };
        assert!(verify_headers(&headers, &wrong_cfg).is_err());
    }
}
