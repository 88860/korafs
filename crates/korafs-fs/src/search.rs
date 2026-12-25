use axum::{extract::{Query, State}, Json};
use korafs_auth::jwt::AuthUser;
use korafs_core::context::CoreState;
use korafs_core::error::AppError;
use serde::{Deserialize, Serialize};
use std::time::UNIX_EPOCH;

#[derive(Deserialize)]
pub struct SearchQuery {
    pub q: String,
    #[serde(default)]
    pub mount: Option<String>,
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default = "default_limit")]
    pub limit: i64,
    #[serde(default)]
    pub show_hidden: bool,
}
fn default_limit() -> i64 { 80 }

#[derive(Serialize)]
pub struct SearchHit {
    pub mount: String,
    pub path: String,
    pub name: String,
    pub is_dir: bool,
    pub is_hidden: bool,
    pub size: u64,
    pub mtime: i64,
    pub mime: String,
    pub item_count: Option<u64>,
}

/// 实时搜索当前目录（含子目录）：不依赖 20s 后台索引延迟，新建/改名文件即时可搜
pub async fn search_files(
    user: AuthUser,
    State(core): State<CoreState>,
    Query(q): Query<SearchQuery>,
) -> Result<Json<Vec<SearchHit>>, AppError> {
    let needle = q.q.trim().to_lowercase();
    if needle.is_empty() {
        return Ok(Json(vec![]));
    }
    let limit = q.limit.clamp(1, 200) as usize;
    let mount_name = q.mount.as_deref().unwrap_or("root");
    let base_rel = q.path.as_deref().unwrap_or("");
    let can_hidden = user.can_access_hidden();
    let (mount, start_dir, _clean_base) = core.mounts.resolve_for_user(mount_name, base_rel, &user.root_dir, user.readonly, can_hidden)?;
    let show_hidden = q.show_hidden && can_hidden;
    let Ok(start_meta) = tokio::fs::metadata(&start_dir).await else {
        return Ok(Json(vec![]));
    };
    if !start_meta.is_dir() {
        return Ok(Json(vec![]));
    }

    let canon_root = tokio::fs::canonicalize(&mount.path)
        .await
        .unwrap_or_else(|_| mount.path.clone());
    let mut hits = Vec::new();
    let mut stack = vec![start_dir];
    let mut visited = 0usize;

    while let Some(dir) = stack.pop() {
        if hits.len() >= limit || visited >= 8000 {
            break;
        }
        let Ok(mut rd) = tokio::fs::read_dir(&dir).await else { continue };
        while let Ok(Some(ent)) = rd.next_entry().await {
            if visited >= 8000 {
                break;
            }
            visited += 1;
            let p = ent.path();
            let fname = ent.file_name().to_string_lossy().into_owned();
            if korafs_core::sandbox::is_forbidden_segment(&fname) {
                continue;
            }
            let is_hidden = fname.starts_with('.');
            if !show_hidden && is_hidden {
                continue;
            }
            let Ok(ft) = ent.file_type().await else { continue };
            if ft.is_symlink() {
                continue;
            }
            let is_dir = ft.is_dir();
            if fname.to_lowercase().contains(&needle) {
                let Ok(meta) = ent.metadata().await else { continue };
                let is_dir_meta = meta.is_dir();
                let Ok(rel_p) = p.strip_prefix(&canon_root) else { continue };
                let rel = rel_p.to_string_lossy().replace('\\', "/");
                let mtime = meta.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_secs() as i64).unwrap_or(0);
                let mime = if is_dir_meta {
                    "inode/directory".to_string()
                } else {
                    mime_guess::from_path(&fname).first_or_octet_stream().to_string()
                };
                hits.push(SearchHit {
                    mount: mount.name.clone(),
                    path: rel,
                    name: fname,
                    is_dir: is_dir_meta,
                    is_hidden,
                    size: meta.len(),
                    mtime,
                    mime,
                    item_count: None,
                });
                if hits.len() >= limit {
                    break;
                }
            }
            if is_dir {
                stack.push(p);
            }
        }
    }

    hits.sort_by(|a, b| b.is_dir.cmp(&a.is_dir).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
    Ok(Json(hits))
}
