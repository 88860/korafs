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
    let is_admin = user.is_admin();
    let allow_hidden = user.can_access_hidden();
    let has_scoped_root = !user.root_dir.trim().is_empty();
    let rx = core.fs_events.subscribe();
    let stream = futures_util::stream::unfold(rx, move |mut rx| async move {
        loop {
            match rx.recv().await {
                Ok(payload) => {
                    let safe_payload = if is_admin {
                        payload
                    } else if has_scoped_root {
                        // 隔离目录账号绝不暴露全局原始路径，仅下发通用刷新信号
                        "*".to_string()
                    } else if !allow_hidden && korafs_core::sandbox::has_hidden_segment(&payload) {
                        continue;
                    } else {
                        payload
                    };
                    let ev = Event::default().event("fs").data(safe_payload);
                    return Some((Ok::<Event, Infallible>(ev), rx));
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                    let ev = Event::default().event("fs").data("*");
                    return Some((Ok::<Event, Infallible>(ev), rx));
                }
                Err(tokio::sync::broadcast::error::RecvError::Closed) => return None,
            }
        }
    });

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
