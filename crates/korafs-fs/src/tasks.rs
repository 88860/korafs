use axum::{
    extract::{Path, State},
    Json,
};
use korafs_auth::jwt::AuthUser;
use korafs_core::context::CoreState;
use korafs_core::error::AppError;
use sqlx::Row;
use std::path::Path as StdPath;

pub(crate) struct TaskCleanupGuard {
    core: CoreState,
    tid: String,
    finished: bool,
}

impl TaskCleanupGuard {
    pub(crate) fn new(core: CoreState, tid: String) -> Self {
        Self {
            core,
            tid,
            finished: false,
        }
    }

    pub(crate) fn finish(&mut self) {
        self.finished = true;
    }
}

impl Drop for TaskCleanupGuard {
    fn drop(&mut self) {
        self.core.task_tokens.remove(&self.tid);
        if !self.finished {
            let db = self.core.db.clone();
            let tid = self.tid.clone();
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                handle.spawn(async move {
                    update_task(&db, &tid, "failed", 0, "任务异常中断").await;
                });
            }
        }
    }
}

pub(crate) async fn create_task(
    core: &CoreState,
    user_id: i64,
    kind: &str,
    msg: &str,
) -> Result<String, AppError> {
    let id = uuid::Uuid::new_v4().to_string();
    create_task_with_id(core, &id, user_id, kind, msg).await?;
    Ok(id)
}

pub(crate) async fn create_task_with_id(
    core: &CoreState,
    id: &str,
    user_id: i64,
    kind: &str,
    msg: &str,
) -> Result<(), AppError> {
    let now = chrono::Utc::now().timestamp();
    sqlx::query(
        "INSERT INTO tasks (id, user_id, kind, status, progress, message, created_at, updated_at) VALUES (?1,?2,?3,'running',0,?4,?5,?5)",
    )
    .bind(id)
    .bind(user_id)
    .bind(kind)
    .bind(msg)
    .bind(now)
    .execute(&core.db)
    .await?;
    Ok(())
}

pub(crate) async fn update_task(
    db: &sqlx::SqlitePool,
    id: &str,
    status: &str,
    progress: i64,
    msg: &str,
) {
    let _ = sqlx::query(
        "UPDATE tasks SET status=?1, progress=?2, message=?3, updated_at=?4 WHERE id=?5 AND status='running'",
    )
    .bind(status)
    .bind(progress)
    .bind(msg)
    .bind(chrono::Utc::now().timestamp())
    .bind(id)
    .execute(db)
    .await;
}

pub async fn list_tasks(
    user: AuthUser,
    State(core): State<CoreState>,
) -> Result<Json<Vec<serde_json::Value>>, AppError> {
    if user.readonly {
        return Ok(Json(vec![]));
    }
    let cutoff = chrono::Utc::now().timestamp() - 600;
    let rows = if user.is_admin() {
        sqlx::query(
            "SELECT id, user_id, kind, status, progress, message, updated_at FROM tasks WHERE status='running' OR updated_at >= ?1 ORDER BY CASE WHEN status='running' THEN 0 ELSE 1 END, updated_at DESC LIMIT 20",
        )
        .bind(cutoff)
        .fetch_all(&core.db)
        .await?
    } else {
        sqlx::query(
            "SELECT id, user_id, kind, status, progress, message, updated_at FROM tasks WHERE user_id = ?1 AND (status='running' OR updated_at >= ?2) ORDER BY CASE WHEN status='running' THEN 0 ELSE 1 END, updated_at DESC LIMIT 20",
        )
        .bind(user.user_id)
        .bind(cutoff)
        .fetch_all(&core.db)
        .await?
    };

    Ok(Json(
        rows.into_iter()
            .map(|row| {
                let id: String = row.get("id");
                let status: String = row.get("status");
                serde_json::json!({
                    "id": id,
                    "user_id": row.get::<i64, _>("user_id"),
                    "kind": row.get::<String, _>("kind"),
                    "status": status,
                    "cancellable": status == "running" && core.task_tokens.contains_key(&id),
                    "progress": row.get::<i64, _>("progress"),
                    "message": row.get::<String, _>("message"),
                    "updated_at": row.get::<i64, _>("updated_at"),
                })
            })
            .collect(),
    ))
}

pub async fn get_task(
    user: AuthUser,
    State(core): State<CoreState>,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, AppError> {
    if user.readonly {
        return Err(AppError::Forbidden("只读账号无权访问后台写任务".into()));
    }
    let row = if user.is_admin() {
        sqlx::query("SELECT id, user_id, kind, status, progress, message FROM tasks WHERE id=?1")
            .bind(&id)
            .fetch_optional(&core.db)
            .await?
    } else {
        sqlx::query(
            "SELECT id, user_id, kind, status, progress, message FROM tasks WHERE id=?1 AND user_id=?2",
        )
        .bind(&id)
        .bind(user.user_id)
        .fetch_optional(&core.db)
        .await?
    }
    .ok_or_else(|| AppError::NotFound("Task not found".into()))?;
    let status: String = row.get("status");
    Ok(Json(serde_json::json!({
        "id": row.get::<String, _>("id"),
        "user_id": row.get::<i64, _>("user_id"),
        "kind": row.get::<String, _>("kind"),
        "status": status,
        "cancellable": status == "running" && core.task_tokens.contains_key(&id),
        "progress": row.get::<i64, _>("progress"),
        "message": row.get::<String, _>("message"),
    })))
}

pub async fn cancel_task(
    user: AuthUser,
    State(core): State<CoreState>,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, AppError> {
    if user.readonly {
        return Err(AppError::Forbidden("当前账号仅有只读权限".into()));
    }
    let row = sqlx::query("SELECT user_id, status FROM tasks WHERE id=?1")
        .bind(&id)
        .fetch_optional(&core.db)
        .await?
        .ok_or_else(|| AppError::NotFound("Task not found".into()))?;
    let owner_id: i64 = row.get("user_id");
    let status: String = row.get("status");
    if !user.is_admin() && owner_id != user.user_id {
        return Err(AppError::Forbidden("无权操作他人的后台任务".into()));
    }
    if status != "running" {
        return Ok(Json(serde_json::json!({
            "ok": false,
            "already_finished": true,
            "status": status,
        })));
    }
    if let Some((_, tok)) = core.task_tokens.remove(&id) {
        tok.cancel();
        let latest_st: Option<String> =
            sqlx::query_scalar("SELECT status FROM tasks WHERE id=?1")
                .bind(&id)
                .fetch_optional(&core.db)
                .await
                .ok()
                .flatten();
        if let Some(st) = latest_st.as_deref()
            && st != "running"
        {
            return Ok(Json(serde_json::json!({
                "ok": false,
                "already_finished": true,
                "status": st,
            })));
        }
        return Ok(Json(serde_json::json!({ "ok": true })));
    }
    let res = sqlx::query(
        "UPDATE tasks SET status='cancelled', progress=0, message='任务已取消', updated_at=?1 WHERE id=?2 AND status='running'",
    )
    .bind(chrono::Utc::now().timestamp())
    .bind(&id)
    .execute(&core.db)
    .await;
    let updated = res.map(|r| r.rows_affected() > 0).unwrap_or(false);
    Ok(Json(serde_json::json!({ "ok": updated, "already_finished": !updated })))
}

pub async fn cleanup_stale_tasks(
    db: &sqlx::SqlitePool,
    mounts: &korafs_core::sandbox::MountTable,
) {
    let _ = sqlx::query(
        "UPDATE tasks SET status='failed', message='服务重启前任务已中断', updated_at=?1 WHERE status='running'",
    )
    .bind(chrono::Utc::now().timestamp())
    .execute(db)
    .await;

    let mut roots: std::collections::HashSet<std::path::PathBuf> = mounts
        .list_mounts()
        .into_iter()
        .map(|m| m.path)
        .collect();
    if let Ok(user_roots) = sqlx::query_scalar::<_, String>(
        "SELECT DISTINCT root_dir FROM users WHERE TRIM(root_dir) != ''",
    )
    .fetch_all(db)
    .await
    {
        for r in user_roots {
            let p = std::path::PathBuf::from(r.trim());
            if p.is_absolute() {
                roots.insert(p);
            }
        }
    }
    let empty = std::collections::HashSet::new();
    for root in roots {
        let skip = empty.clone();
        let _ = tokio::task::spawn_blocking(move || remove_stale_tmp_artifacts(&root, 16, 0, &skip)).await;
    }
}

pub fn remove_stale_tmp_artifacts(
    dir: &StdPath,
    depth: usize,
    min_age_secs: u64,
    active_task_prefixes: &std::collections::HashSet<String>,
) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    let now_sys = std::time::SystemTime::now();
    for entry in rd.flatten() {
        let path = entry.path();
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
            if name.starts_with(".korafs_tmp_") || name.starts_with(".korafs_trash_") {
                let is_active = active_task_prefixes
                    .iter()
                    .any(|p| !p.is_empty() && name.contains(p.as_str()));
                if is_active {
                    continue;
                }
                let old_enough = if min_age_secs == 0 {
                    true
                } else {
                    std::fs::symlink_metadata(&path)
                        .ok()
                        .and_then(|m| m.modified().ok())
                        .and_then(|t| now_sys.duration_since(t).ok())
                        .is_some_and(|d| d.as_secs() >= min_age_secs)
                };
                if old_enough {
                    if ft.is_dir() && !ft.is_symlink() {
                        let _ = std::fs::remove_dir_all(&path);
                    } else {
                        let _ = std::fs::remove_file(&path);
                    }
                }
                continue;
            }
            if depth > 0
                && ft.is_dir()
                && !ft.is_symlink()
                && !korafs_core::sandbox::is_forbidden_segment(name)
            {
                remove_stale_tmp_artifacts(&path, depth - 1, min_age_secs, active_task_prefixes);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn update_task_never_overwrites_terminal_state() {
        let pool = korafs_core::db::init_pool(":memory:").await.unwrap();
        let now = chrono::Utc::now().timestamp();
        sqlx::query(
            "INSERT INTO tasks (id, user_id, kind, status, progress, message, created_at, updated_at) VALUES ('t1', 1, 'copy', 'running', 10, 'init', ?1, ?1)",
        )
        .bind(now)
        .execute(&pool)
        .await
        .unwrap();

        update_task(&pool, "t1", "done", 100, "complete").await;
        update_task(&pool, "t1", "running", 40, "stale progress").await;
        update_task(&pool, "t1", "cancelled", 0, "late cancel").await;

        let row = sqlx::query("SELECT status, progress, message FROM tasks WHERE id='t1'")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(row.get::<String, _>("status"), "done");
        assert_eq!(row.get::<i64, _>("progress"), 100);
        assert_eq!(row.get::<String, _>("message"), "complete");
    }
}
