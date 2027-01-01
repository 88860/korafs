use axum::{
    extract::State,
    http::StatusCode,
    response::{
        sse::{Event, KeepAlive, Sse},
        IntoResponse, Response,
    },
};
use dashmap::DashMap;
use korafs_auth::jwt::AuthUser;
use korafs_core::context::CoreState;
use std::convert::Infallible;
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    LazyLock,
};

const MAX_SSE_PER_USER: usize = 8;
const MAX_SSE_GLOBAL: usize = 256;

static GLOBAL_SSE_COUNT: AtomicUsize = AtomicUsize::new(0);
static USER_SSE_COUNTS: LazyLock<DashMap<i64, usize>> = LazyLock::new(DashMap::new);

struct SsePermit {
    user_id: i64,
}

impl SsePermit {
    fn try_acquire(user_id: i64) -> Option<Self> {
        let cur = GLOBAL_SSE_COUNT.fetch_add(1, Ordering::AcqRel);
        if cur >= MAX_SSE_GLOBAL {
            GLOBAL_SSE_COUNT.fetch_sub(1, Ordering::AcqRel);
            return None;
        }
        let mut entry = USER_SSE_COUNTS.entry(user_id).or_insert(0);
        if *entry >= MAX_SSE_PER_USER {
            drop(entry);
            GLOBAL_SSE_COUNT.fetch_sub(1, Ordering::AcqRel);
            return None;
        }
        *entry += 1;
        Some(Self { user_id })
    }
}

impl Drop for SsePermit {
    fn drop(&mut self) {
        GLOBAL_SSE_COUNT.fetch_sub(1, Ordering::AcqRel);
        if let Some(mut entry) = USER_SSE_COUNTS.get_mut(&self.user_id) {
            if *entry <= 1 {
                drop(entry);
                USER_SSE_COUNTS.remove_if(&self.user_id, |_, v| *v <= 1);
            } else {
                *entry -= 1;
            }
        }
    }
}

fn filter_event_for_user(
    core: &CoreState,
    payload: &str,
    is_admin: bool,
    root_dir: &str,
    allow_hidden: bool,
) -> Option<String> {
    if is_admin {
        return Some(payload.to_string());
    }
    if payload == "*" {
        // 隔离用户不接收他人的全局活动通配符，避免跨租户侧信道
        return if root_dir.trim().is_empty() {
            Some("*".to_string())
        } else {
            None
        };
    }
    let (mount_name, rel_part) = payload.split_once(':')?;
    if rel_part
        .split(['/', '\\'])
        .any(korafs_core::sandbox::is_forbidden_segment)
    {
        return None;
    }
    if !root_dir.trim().is_empty() {
        let user_root = std::path::Path::new(root_dir.trim());
        let mount_canon = core.mounts.canonical_path(mount_name)?;
        let abs_dir = if rel_part.is_empty() {
            mount_canon
        } else {
            mount_canon.join(rel_part)
        };
        let user_canon = user_root
            .canonicalize()
            .unwrap_or_else(|_| user_root.to_path_buf());
        let sub_rel = abs_dir.strip_prefix(&user_canon).ok()?;
        let sub_str = sub_rel
            .to_string_lossy()
            .replace('\\', "/");
        let clean = sub_str.trim_matches('/');
        if !allow_hidden && korafs_core::sandbox::has_hidden_segment(clean) {
            return None;
        }
        return Some(format!("root:{clean}"));
    }
    // 未配置独立 root_dir 的普通用户仅可见主挂载（与 GET /api/v1/mounts 保持一致）
    let primary_name = core.mounts.list_mounts().into_iter().next().map(|m| m.name)?;
    if mount_name != primary_name {
        return None;
    }
    if !allow_hidden && korafs_core::sandbox::has_hidden_segment(rel_part) {
        return None;
    }
    Some(payload.to_string())
}

/// 实时文件系统变更 SSE 推送流（供 FileBrowser 自动无感刷新，支持 Nginx 零缓冲透传）
pub(crate) async fn fs_events_sse(
    user: AuthUser,
    State(core): State<CoreState>,
) -> Response {
    let uid = user.user_id;
    let Some(permit) = SsePermit::try_acquire(uid) else {
        return (StatusCode::TOO_MANY_REQUESTS, "SSE connection limit exceeded").into_response();
    };
    let initial_auth: Option<(String, i64)> = korafs_auth::jwt::load_cached_user_row(&core, uid)
        .await
        .ok()
        .flatten()
        .map(|u| (u.password_fingerprint, u.session_version));
    let rx = core.fs_events.subscribe();
    let shutdown = core.shutdown_token.clone();
    let stream = futures_util::stream::unfold(
        (rx, core, initial_auth, shutdown, permit),
        move |(mut rx, core, initial_auth, shutdown, permit)| async move {
            loop {
                let recv = tokio::select! {
                    biased;
                    _ = shutdown.cancelled() => return None,
                    res = rx.recv() => res,
                };
                match recv {
                    Ok(payload) => {
                        let Ok(Some(cached)) = korafs_auth::jwt::load_cached_user_row(&core, uid).await
                        else {
                            return None;
                        };
                        let cur_auth = (cached.password_fingerprint.as_str(), cached.session_version);
                        if initial_auth
                            .as_ref()
                            .map(|(fp, sv)| (fp.as_str(), *sv))
                            != Some(cur_auth)
                        {
                            return None;
                        }
                        let is_admin = cached.role == "admin";
                        let Some(safe_payload) = filter_event_for_user(
                            &core,
                            &payload,
                            is_admin,
                            &cached.root_dir,
                            cached.allow_hidden,
                        ) else {
                            continue;
                        };
                        let ev = Event::default().event("fs").data(safe_payload);
                        return Some((Ok::<Event, Infallible>(ev), (rx, core, initial_auth, shutdown, permit)));
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                        let cur_auth = korafs_auth::jwt::load_cached_user_row(&core, uid)
                            .await
                            .ok()
                            .flatten()
                            .map(|u| (u.password_fingerprint, u.session_version));
                        if cur_auth.is_none() || cur_auth != initial_auth {
                            return None;
                        }
                        let ev = Event::default().event("fs").data("*");
                        return Some((Ok::<Event, Infallible>(ev), (rx, core, initial_auth, shutdown, permit)));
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
