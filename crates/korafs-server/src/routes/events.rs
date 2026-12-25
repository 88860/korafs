use axum::{
    extract::State,
    response::{
        sse::{Event, KeepAlive, Sse},
        IntoResponse, Response,
    },
};
use korafs_auth::jwt::AuthUser;
use korafs_core::context::CoreState;
use std::convert::Infallible;

/// 实时文件系统变更 SSE 推送流（供 FileBrowser 自动无感刷新，支持 Nginx 零缓冲透传）
pub(crate) async fn fs_events_sse(
    user: AuthUser,
    State(core): State<CoreState>,
) -> Response {
    use sqlx::Row;
    let uid = user.user_id;
    let initial_pw_hash: Option<String> = sqlx::query_scalar("SELECT password_hash FROM users WHERE id = ?1")
        .bind(uid)
        .fetch_optional(&core.db)
        .await
        .ok()
        .flatten();
    let rx = core.fs_events.subscribe();
    let shutdown = core.shutdown_token.clone();
    let stream = futures_util::stream::unfold(
        (rx, core, initial_pw_hash, shutdown),
        move |(mut rx, core, initial_pw_hash, shutdown)| async move {
            loop {
                let recv = tokio::select! {
                    biased;
                    _ = shutdown.cancelled() => return None,
                    res = rx.recv() => res,
                };
                match recv {
                    Ok(payload) => {
                        // 实时校验账号仍存在、密码未吊销，并获取最新权限快照（防止删号/改密/降权后长连接继续泄密）
                        let Ok(Some(row)) = sqlx::query(
                            "SELECT password_hash, role, root_dir, readonly, allow_hidden FROM users WHERE id = ?1",
                        )
                        .bind(uid)
                        .fetch_optional(&core.db)
                        .await
                        else {
                            return None;
                        };
                        let cur_hash: String = row.get("password_hash");
                        if initial_pw_hash.as_deref() != Some(cur_hash.as_str()) {
                            return None;
                        }
                        let role: String = row.get("role");
                        let root_dir: String = row.get("root_dir");
                        let readonly = row.get::<i64, _>("readonly") != 0 && role != "admin";
                        let is_admin = role == "admin";
                        let allow_hidden = is_admin || (!readonly && row.get::<i64, _>("allow_hidden") != 0);
                        let has_scoped_root = !root_dir.trim().is_empty();

                        // 剥离 "<mount>:" 前缀后再校验隐藏段与禁止段，根除顶层隐藏目录名（如 "root:.secret"）绕过过滤
                        let rel_part = payload.split_once(':').map(|(_, r)| r).unwrap_or(&payload);
                        if rel_part
                            .split(['/', '\\'])
                            .any(korafs_core::sandbox::is_forbidden_segment)
                        {
                            continue;
                        }
                        let safe_payload = if is_admin {
                            payload
                        } else if has_scoped_root {
                            // 隔离目录账号绝不暴露全局原始路径，仅下发通用刷新信号
                            "*".to_string()
                        } else if !allow_hidden && korafs_core::sandbox::has_hidden_segment(rel_part) {
                            continue;
                        } else {
                            payload
                        };
                        let ev = Event::default().event("fs").data(safe_payload);
                        return Some((Ok::<Event, Infallible>(ev), (rx, core, initial_pw_hash, shutdown)));
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                        let cur_hash: Option<String> = sqlx::query_scalar("SELECT password_hash FROM users WHERE id = ?1")
                            .bind(uid)
                            .fetch_optional(&core.db)
                            .await
                            .ok()
                            .flatten();
                        if cur_hash.is_none() || cur_hash.as_deref() != initial_pw_hash.as_deref() {
                            return None;
                        }
                        let ev = Event::default().event("fs").data("*");
                        return Some((Ok::<Event, Infallible>(ev), (rx, core, initial_pw_hash, shutdown)));
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => return None,
                }
            }
        },
    );

    let mut resp = Sse::new(stream)
        .keep_alive(
            KeepAlive::new()
                .interval(std::time::Duration::from_secs(20))
                .text("ping"),
        )
        .into_response();
    resp.headers_mut().insert(
        axum::http::header::HeaderName::from_static("x-accel-buffering"),
        axum::http::HeaderValue::from_static("no"),
    );
    resp.headers_mut().insert(
        axum::http::header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("no-cache, no-transform"),
    );
    resp
}
