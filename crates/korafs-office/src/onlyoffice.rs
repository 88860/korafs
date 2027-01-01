use axum::{
    extract::{Query, State},
    http::{HeaderMap, Method},
    response::Response,
    Json,
};
use jsonwebtoken::{encode, EncodingKey, Header};
use korafs_auth::jwt::AuthUser;
use korafs_auth::share_sign::{sign_share, verify_share};
use korafs_core::context::{resolve_server_base_url, CoreState, RequestPeerInfo};
use korafs_core::error::AppError;
use korafs_core::http_stream::serve_file_optimal_for_user;
use percent_encoding::{utf8_percent_encode, NON_ALPHANUMERIC};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::time::UNIX_EPOCH;

#[derive(Deserialize)]
pub struct OfficeQuery {
    pub mount: String,
    pub path: String,
    #[serde(default)]
    pub mode: Option<String>,
}

#[derive(Serialize)]
pub struct OfficeInitResponse {
    pub server_url: String,
    pub editor_config: serde_json::Value,
    pub token: String,
}

fn classify_office_doc(ext: &str) -> Option<&'static str> {
    match ext {
        "docx" | "doc" | "odt" | "rtf" | "txt" => Some("word"),
        "xlsx" | "xls" | "ods" | "csv" => Some("cell"),
        "pptx" | "ppt" | "odp" => Some("slide"),
        _ => None,
    }
}

pub async fn get_editor_config(
    user: AuthUser,
    headers: HeaderMap,
    peer: Option<axum::Extension<RequestPeerInfo>>,
    State(core): State<CoreState>,
    Query(q): Query<OfficeQuery>,
) -> Result<Json<OfficeInitResponse>, AppError> {
    if !core.config.office.enabled {
        return Err(AppError::BadRequest("OnlyOffice 未启用".into()));
    }
    if core.config.office.jwt_secret.trim().len() < 32 {
        return Err(AppError::Internal("OnlyOffice jwt_secret 长度不足 32 字节".into()));
    }
    let (mount, full, clean_rel) =
        core.mounts.resolve_for_user(&q.mount, &q.path, &user.root_dir, user.readonly, user.can_access_hidden())?;
    let meta = tokio::fs::metadata(&full).await?;
    if !meta.is_file() {
        return Err(AppError::BadRequest("目标不是有效文档文件".into()));
    }
    let filename = full.file_name().and_then(|n| n.to_str()).unwrap_or("document");
    let ext = filename.rsplit_once('.').map(|(_, e)| e.to_lowercase()).unwrap_or_default();
    let doc_type = classify_office_doc(&ext)
        .ok_or_else(|| AppError::BadRequest(format!("不支持的文档格式: .{ext}")))?;
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0);

    let canon_full = tokio::fs::canonicalize(&full).await.unwrap_or_else(|_| full.clone());
    let doc_key = format!("{:x}", doc_key_hash(&canon_full, mtime, meta.len()));
    let now = chrono::Utc::now().timestamp();
    let exp = now + 86_400;
    let raw_token = format!("office-raw:{}:{}:{}", user.user_id, mount.name, clean_rel);
    let raw_sig = sign_share(&raw_token, exp, &core.config.auth.share_hmac_secret);
    let base = resolve_server_base_url(
        &headers,
        peer.as_ref().map(|e| &e.0),
        &core.config.server.trusted_proxies,
        &core.config.server.listen,
    );
    let enc_mount = utf8_percent_encode(&mount.name, NON_ALPHANUMERIC).to_string();
    let enc_path = utf8_percent_encode(&clean_rel, NON_ALPHANUMERIC).to_string();
    let file_url = format!(
        "{}/api/v1/office/raw?uid={}&mount={}&path={}&exp={}&sign={}",
        base, user.user_id, enc_mount, enc_path, exp, raw_sig
    );

    let can_edit = !mount.readonly && !user.readonly;
    let requested_edit = q.mode.as_deref() == Some("edit") && can_edit;
    let editor_mode = if requested_edit { "edit" } else { "view" };

    let mut inner_cfg = json!({
        "mode": editor_mode,
        "lang": "zh-CN",
        "user": { "id": user.user_id.to_string(), "name": user.username }
    });
    if requested_edit && let Some(obj) = inner_cfg.as_object_mut() {
        let cb_token = format!("office-cb:{}:{}:{}:{}", user.user_id, mount.name, clean_rel, doc_key);
        let cb_sig = sign_share(&cb_token, exp, &core.config.auth.share_hmac_secret);
        let callback_url = format!(
            "{}/api/v1/office/callback?uid={}&mount={}&path={}&k={}&exp={}&sign={}",
            base, user.user_id, enc_mount, enc_path, doc_key, exp, cb_sig
        );
        obj.insert("callbackUrl".into(), json!(callback_url));
    }

    let editor_config = json!({
        "documentType": doc_type,
        "document": {
            "fileType": ext,
            "key": doc_key,
            "title": filename,
            "url": file_url,
            "permissions": { "edit": requested_edit, "download": true, "print": true }
        },
        "editorConfig": inner_cfg
    });
    let mut jwt_claims = editor_config.clone();
    if let Some(obj) = jwt_claims.as_object_mut() {
        obj.insert("iat".into(), json!(now));
        obj.insert("exp".into(), json!(exp));
    }
    let jwt_token = encode(
        &Header::default(),
        &jwt_claims,
        &EncodingKey::from_secret(core.config.office.jwt_secret.as_bytes()),
    )
    .map_err(|e| AppError::Internal(e.to_string()))?;

    Ok(Json(OfficeInitResponse {
        server_url: core.config.office.server_url.clone(),
        editor_config,
        token: jwt_token,
    }))
}

#[derive(Deserialize)]
pub struct OfficeSignedQuery {
    #[serde(default)]
    pub uid: i64,
    #[serde(default)]
    pub mount: String,
    #[serde(default)]
    pub path: String,
    #[serde(default)]
    pub k: String,
    #[serde(default)]
    pub exp: i64,
    #[serde(default)]
    pub sign: String,
}

#[derive(Deserialize)]
pub struct OnlyOfficeCallback {
    pub status: i32,
    #[serde(default)]
    pub token: Option<String>,
}

pub async fn serve_office_raw(
    method: Method,
    headers: HeaderMap,
    State(core): State<CoreState>,
    Query(q): Query<OfficeSignedQuery>,
) -> Result<Response, AppError> {
    if !core.config.office.enabled {
        return Err(AppError::Forbidden("OnlyOffice 未启用".into()));
    }
    let raw_token = format!("office-raw:{}:{}:{}", q.uid, q.mount, q.path);
    if q.uid <= 0 || q.mount.is_empty() || q.sign.is_empty() || !verify_share(&raw_token, q.exp, &q.sign, &core.config.auth.share_hmac_secret) {
        return Err(AppError::Unauthorized("Unauthorized".into()));
    }
    let (user_root, user_readonly, user_allow_hidden) = korafs_auth::jwt::load_user_scope_by_id(&core, q.uid).await?;
    serve_file_optimal_for_user(&core, &q.mount, &q.path, &user_root, user_readonly, user_allow_hidden, method, &headers, false).await
}

fn is_allowed_office_callback_url(callback_url: &str, configured_server_url: &str) -> bool {
    let Ok(cb) = reqwest::Url::parse(callback_url) else {
        return false;
    };
    let Ok(srv) = reqwest::Url::parse(configured_server_url) else {
        return false;
    };
    if !(matches!(cb.scheme(), "http" | "https")
        && cb.username().is_empty()
        && cb.password().is_none()
        && cb.scheme() == srv.scheme()
        && cb.host_str() == srv.host_str()
        && cb.port_or_known_default() == srv.port_or_known_default()
        && !cb.path().split('/').any(|s| s == ".."))
    {
        return false;
    }
    let srv_prefix = srv.path().trim_end_matches('/');
    if !srv_prefix.is_empty() {
        let cb_path = cb.path();
        if cb_path != srv_prefix && !cb_path.starts_with(&format!("{srv_prefix}/")) {
            return false;
        }
    }
    true
}

pub async fn office_callback(
    headers: HeaderMap,
    State(core): State<CoreState>,
    Query(q): Query<OfficeSignedQuery>,
    Json(payload): Json<OnlyOfficeCallback>,
) -> Result<Json<serde_json::Value>, AppError> {
    if !core.config.office.enabled {
        return Err(AppError::Forbidden("OnlyOffice 未启用".into()));
    }
    let cb_token = format!("office-cb:{}:{}:{}:{}", q.uid, q.mount, q.path, q.k);
    if q.uid <= 0
        || q.mount.is_empty()
        || q.k.is_empty()
        || q.sign.is_empty()
        || !verify_share(&cb_token, q.exp, &q.sign, &core.config.auth.share_hmac_secret)
    {
        return Err(AppError::Unauthorized("Unauthorized".into()));
    }
    if core.config.office.jwt_secret.trim().len() < 32 {
        return Err(AppError::Internal("OnlyOffice jwt_secret 长度不足 32 字节".into()));
    }
    let jwt_raw = headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.strip_prefix("Bearer "))
        .map(str::trim)
        .or_else(|| payload.token.as_deref().map(str::trim))
        .filter(|s| !s.is_empty())
        .ok_or_else(|| AppError::Unauthorized("缺少 OnlyOffice JWT 签名".into()))?;
    let validation = jsonwebtoken::Validation::new(jsonwebtoken::Algorithm::HS256);
    let token_data = jsonwebtoken::decode::<serde_json::Value>(
        jwt_raw,
        &jsonwebtoken::DecodingKey::from_secret(core.config.office.jwt_secret.as_bytes()),
        &validation,
    )
    .map_err(|_| AppError::Unauthorized("OnlyOffice JWT 校验失败".into()))?;
    let claims = token_data
        .claims
        .get("payload")
        .unwrap_or(&token_data.claims);
    let verified_status = claims
        .get("status")
        .and_then(|v| v.as_i64())
        .ok_or_else(|| AppError::Unauthorized("OnlyOffice JWT 缺少有效 status".into()))?;
    if verified_status != payload.status as i64 {
        return Err(AppError::Unauthorized("OnlyOffice JWT status 不匹配".into()));
    }
    let verified_url = claims
        .get("url")
        .and_then(|v| v.as_str())
        .map(ToString::to_string);
    if matches!(verified_status, 2 | 6) {
        let verified_key = claims.get("key").and_then(|v| v.as_str()).unwrap_or("");
        if verified_key != q.k {
            return Err(AppError::Unauthorized("OnlyOffice JWT key 不匹配".into()));
        }
        let Some(url) = verified_url else {
            return Err(AppError::BadRequest("OnlyOffice 回调缺少下载地址".into()));
        };
        if !is_allowed_office_callback_url(&url, &core.config.office.server_url) {
            return Err(AppError::Forbidden("回调下载地址与配置的 OnlyOffice 服务不匹配".into()));
        }
        let (user_root, user_readonly, user_allow_hidden) = korafs_auth::jwt::load_user_scope_by_id(&core, q.uid).await?;
        let (mount, _, full, _) = core.mounts.resolve_logical_leaf_for_user(&q.mount, &q.path, &user_root, user_readonly, user_allow_hidden)?;
        if mount.readonly || user_readonly {
            return Err(AppError::Forbidden("只读目录不允许写入".into()));
        }
        let meta = tokio::fs::symlink_metadata(&full)
            .await
            .map_err(|_| AppError::NotFound("原文档已不存在".into()))?;
        if meta.file_type().is_symlink() || !meta.is_file() {
            return Err(AppError::Forbidden("回调目标不是有效的普通文件".into()));
        }
        static OFFICE_HTTP_CLIENT: std::sync::OnceLock<reqwest::Client> =
            std::sync::OnceLock::new();
        let client = OFFICE_HTTP_CLIENT.get_or_init(|| {
            reqwest::Client::builder()
                .connect_timeout(std::time::Duration::from_secs(10))
                .read_timeout(std::time::Duration::from_secs(30))
                .timeout(std::time::Duration::from_secs(180))
                .redirect(reqwest::redirect::Policy::none())
                .user_agent(korafs_core::build_info::USER_AGENT)
                .build()
                .expect("failed to build OnlyOffice HTTP client")
        });
        const MAX_OFFICE_BYTES: u64 = 128 * 1024 * 1024;
        let mut resp = client
            .get(&url)
            .send()
            .await
            .map_err(|e| AppError::Internal(e.to_string()))?;
        if resp.status().is_redirection() {
            return Err(AppError::Forbidden("回调下载地址不允许重定向".into()));
        }
        if !resp.status().is_success() {
            return Err(AppError::BadRequest(format!(
                "文档服务器回调下载失败 (HTTP {})",
                resp.status().as_u16()
            )));
        }
        if resp.content_length().is_some_and(|n| n > MAX_OFFICE_BYTES) {
            return Err(AppError::BadRequest("文档体积超过 128MB 回调限制".into()));
        }
        use tokio::io::AsyncWriteExt;
        struct TempCleanup(Option<std::path::PathBuf>);
        impl Drop for TempCleanup {
            fn drop(&mut self) {
                if let Some(p) = self.0.take() {
                    let _ = std::fs::remove_file(p);
                }
            }
        }
        let tmp = full.with_file_name(format!(".korafs_tmp_office_{}", uuid::Uuid::new_v4().simple()));
        let mut guard = TempCleanup(Some(tmp.clone()));
        let mut tmp_file = tokio::fs::File::create(&tmp).await?;
        let mut written: u64 = 0;
        while let Some(chunk) = resp
            .chunk()
            .await
            .map_err(|e| AppError::Internal(e.to_string()))?
        {
            written = written.saturating_add(chunk.len() as u64);
            if written > MAX_OFFICE_BYTES {
                return Err(AppError::BadRequest("文档体积超过 128MB 回调限制".into()));
            }
            tmp_file.write_all(&chunk).await?;
        }
        tmp_file.flush().await?;
        drop(tmp_file);
        tokio::fs::rename(&tmp, &full).await?;
        guard.0 = None;
        core.emit_fs_change(&full);
        korafs_core::db::purge_shares_for_canonical_path(&core.db, &core.mounts, &full).await;
        korafs_core::db::purge_thumbs_for_path(&core.db, &core.config.media.thumbs_dir, &full).await;
    }
    Ok(Json(json!({ "error": 0 })))
}

fn doc_key_hash(canon_full: &std::path::Path, mtime: u64, size: u64) -> u128 {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(canon_full.as_os_str().as_encoded_bytes());
    h.update(b":");
    h.update(mtime.to_be_bytes());
    h.update(b":");
    h.update(size.to_be_bytes());
    u128::from_be_bytes(h.finalize()[..16].try_into().unwrap())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn office_callback_url_must_match_configured_origin() {
        let srv = "https://office.example.com:8443";
        assert!(is_allowed_office_callback_url(
            "https://office.example.com:8443/cache/files/abc/output.docx",
            srv
        ));
        assert!(!is_allowed_office_callback_url("http://127.0.0.1:8080/secret", srv));
        assert!(!is_allowed_office_callback_url("https://evil.example.com:8443/x", srv));
        assert!(!is_allowed_office_callback_url("https://office.example.com:9000/x", srv));
        assert!(!is_allowed_office_callback_url("https://user:pass@office.example.com:8443/x", srv));
        let prefixed = "https://app.example.com/onlyoffice";
        assert!(is_allowed_office_callback_url(
            "https://app.example.com/onlyoffice/cache/files/abc/out.docx",
            prefixed
        ));
        assert!(!is_allowed_office_callback_url(
            "https://app.example.com/api/v1/settings",
            prefixed
        ));
        assert!(!is_allowed_office_callback_url(
            "https://app.example.com/onlyoffice-other/x",
            prefixed
        ));
    }
}
