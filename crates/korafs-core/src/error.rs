use axum::{
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use serde_json::json;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum AppError {
    #[error("{0}")]
    Unauthorized(String),
    #[error("{0}")]
    Forbidden(String),
    #[error("{0}")]
    NotFound(String),
    #[error("{0}")]
    Conflict(String),
    #[error("{0}")]
    BadRequest(String),
    #[error("{0}")]
    TooManyRequests(String),
    #[error("{message}")]
    StaleVersion {
        message: String,
        current_version: Option<String>,
        current_mtime: Option<i64>,
        current_size: Option<u64>,
        deleted: bool,
    },
    #[error("{0}")]
    Internal(String),
}

impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        if let AppError::StaleVersion {
            message,
            current_version,
            current_mtime,
            current_size,
            deleted,
        } = self
        {
            return (
                StatusCode::CONFLICT,
                Json(json!({
                    "code": "STALE_VERSION",
                    "message": message,
                    "current_version": current_version,
                    "current_mtime": current_mtime,
                    "current_size": current_size,
                    "deleted": deleted,
                })),
            )
                .into_response();
        }
        let (status, code, msg) = match &self {
            AppError::Unauthorized(m) => (StatusCode::UNAUTHORIZED, "UNAUTHORIZED", m.clone()),
            AppError::Forbidden(m) => (StatusCode::FORBIDDEN, "FORBIDDEN", m.clone()),
            AppError::NotFound(m) => (StatusCode::NOT_FOUND, "NOT_FOUND", m.clone()),
            AppError::Conflict(m) => (StatusCode::CONFLICT, "CONFLICT", m.clone()),
            AppError::BadRequest(m) => (StatusCode::BAD_REQUEST, "BAD_REQUEST", m.clone()),
            AppError::TooManyRequests(m) => (StatusCode::TOO_MANY_REQUESTS, "RATE_LIMITED", m.clone()),
            AppError::StaleVersion { message, .. } => (StatusCode::CONFLICT, "STALE_VERSION", message.clone()),
            AppError::Internal(m) => {
                tracing::error!("Internal error sanitized: {}", m);
                (StatusCode::INTERNAL_SERVER_ERROR, "INTERNAL_ERROR", "服务器内部处理异常".into())
            }
        };
        (status, Json(json!({ "code": code, "message": msg }))).into_response()
    }
}

impl From<sqlx::Error> for AppError {
    fn from(e: sqlx::Error) -> Self {
        tracing::error!("SQLite error sanitized: {}", e);
        AppError::Internal("db_error".into())
    }
}

impl From<std::io::Error> for AppError {
    fn from(e: std::io::Error) -> Self {
        match e.kind() {
            std::io::ErrorKind::NotFound => AppError::NotFound("目标不存在".into()),
            std::io::ErrorKind::PermissionDenied => AppError::Forbidden("系统文件权限不足（运行用户无该路径读写权限）".into()),
            std::io::ErrorKind::AlreadyExists => AppError::Conflict("目标已存在".into()),
            std::io::ErrorKind::DirectoryNotEmpty => AppError::Conflict("目标目录非空，无法覆盖".into()),
            std::io::ErrorKind::InvalidInput => AppError::BadRequest("无效的文件路径或名称".into()),
            _ => {
                tracing::error!("I/O error sanitized: {}", e);
                AppError::Internal("io_error".into())
            }
        }
    }
}
