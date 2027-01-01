use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous};
use sqlx::SqlitePool;
use std::collections::HashSet;
use std::path::Path;

pub async fn init_pool(db_path: &str) -> Result<SqlitePool, Box<dyn std::error::Error>> {
    let is_memory = db_path.starts_with(":memory:");
    if !is_memory && let Some(parent) = Path::new(db_path).parent() && !parent.as_os_str().is_empty() {
        std::fs::create_dir_all(parent)?;
    }
    #[cfg(unix)]
    if !is_memory {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        let p = Path::new(db_path);
        if !p.exists() {
            let _ = std::fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .mode(0o600)
                .open(p);
        }
        let _ = std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o600));
    }
    let opts = if is_memory {
        SqliteConnectOptions::new()
            .in_memory(true)
            .journal_mode(SqliteJournalMode::Memory)
    } else {
        SqliteConnectOptions::new()
            .filename(db_path)
            .journal_mode(SqliteJournalMode::Wal)
    }
        .create_if_missing(true)
        .synchronous(SqliteSynchronous::Normal)
        .busy_timeout(std::time::Duration::from_secs(5))
        .pragma("mmap_size", "268435456")
        .pragma("cache_size", "-8000")
        .pragma("temp_store", "MEMORY")
        .pragma("journal_size_limit", "67108864")
        .pragma("foreign_keys", "ON");

    let pool = if is_memory {
        SqlitePoolOptions::new()
            .max_connections(1)
            .idle_timeout(None)
            .max_lifetime(None)
            .connect_with(opts)
            .await?
    } else {
        let max_conns = std::thread::available_parallelism()
            .map(|n| (n.get() as u32 * 2).clamp(4, 12))
            .unwrap_or(8);
        SqlitePoolOptions::new()
            .max_connections(max_conns)
            .connect_with(opts)
            .await?
    };
    sqlx::migrate!("./migrations").run(&pool).await?;
    #[cfg(unix)]
    if !is_memory {
        use std::os::unix::fs::PermissionsExt;
        for suffix in ["", "-wal", "-shm"] {
            let fp = format!("{db_path}{suffix}");
            if Path::new(&fp).exists() {
                let _ = std::fs::set_permissions(&fp, std::fs::Permissions::from_mode(0o600));
            }
        }
    }
    Ok(pool)
}

/// 记录生成的缩略图与源文件的映射关系
pub async fn register_thumb(db: &SqlitePool, cache_rel: &str, source_path: &Path) {
    let src = source_path.to_string_lossy().to_string();
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
    let _ = sqlx::query(
        "INSERT OR REPLACE INTO thumb_cache (cache_rel, source_path, created_at) VALUES (?1, ?2, ?3)",
    )
    .bind(cache_rel)
    .bind(src)
    .bind(now)
    .execute(db)
    .await;
}

async fn delete_thumb_rows_batched(db: &SqlitePool, rels: &[String]) {
    if rels.is_empty() {
        return;
    }
    let Ok(mut tx) = db.begin().await else {
        return;
    };
    for chunk in rels.chunks(200) {
        let mut qb = sqlx::QueryBuilder::<sqlx::Sqlite>::new("DELETE FROM thumb_cache WHERE cache_rel IN (");
        let mut sep = qb.separated(", ");
        for rel in chunk {
            sep.push_bind(rel);
        }
        sep.push_unseparated(")");
        let _ = qb.build().execute(&mut *tx).await;
    }
    let _ = tx.commit().await;
}

/// 当文件或目录被覆写、删除、移动或重命名时，按规范物理路径跨挂载失效受影响的分享记录
pub async fn purge_shares_for_canonical_path(
    db: &SqlitePool,
    mounts: &crate::sandbox::MountTable,
    full_path: &Path,
) {
    if full_path.as_os_str().is_empty() || full_path == Path::new("/") {
        return;
    }
    let rows: Vec<(String, String, String)> = match sqlx::query_as(
        "SELECT token, mount, rel_path FROM shares",
    )
    .fetch_all(db)
    .await
    {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!("purge_shares_for_canonical_path query failed: {e}");
            return;
        }
    };
    if rows.is_empty() {
        return;
    }
    let mount_list = mounts.list_mounts();
    let mount_canons: std::collections::HashMap<String, std::path::PathBuf> = mount_list
        .into_iter()
        .map(|m| {
            let c = mounts.canonical_path(&m.name).unwrap_or(m.path);
            (m.name, c)
        })
        .collect();
    let full_path_owned = full_path.to_path_buf();
    let to_delete: Vec<String> = tokio::task::spawn_blocking(move || {
        let target = full_path_owned
            .canonicalize()
            .unwrap_or(full_path_owned);
        if target.as_os_str().is_empty() || target == Path::new("/") {
            return Vec::new();
        }
        let mut matched = Vec::new();
        for (token, stored_mount, rel_path) in rows {
            let base = if let Some(raw_dir) = stored_mount.strip_prefix("dir:") {
                let p = Path::new(raw_dir.trim());
                p.canonicalize().unwrap_or_else(|_| p.to_path_buf())
            } else if let Some(c) = mount_canons.get(&stored_mount) {
                c.canonicalize().unwrap_or_else(|_| c.clone())
            } else {
                continue;
            };
            let hit = if let Some(raw_json) = rel_path.strip_prefix("::multi::") {
                serde_json::from_str::<Vec<String>>(raw_json)
                    .ok()
                    .is_some_and(|items| {
                        items.into_iter().any(|item| {
                            let clean_item = item.trim_matches('/');
                            if clean_item.is_empty() {
                                return false;
                            }
                            let joined = base.join(clean_item);
                            let resolved = joined.canonicalize().unwrap_or(joined);
                            resolved == target
                                || resolved.starts_with(&target)
                                || target.starts_with(&resolved)
                        })
                    })
            } else {
                let clean_rel = rel_path.trim_matches('/');
                if clean_rel.is_empty() {
                    false
                } else {
                    let joined = base.join(clean_rel);
                    let resolved = joined.canonicalize().unwrap_or(joined);
                    resolved == target
                        || resolved.starts_with(&target)
                        || target.starts_with(&resolved)
                }
            };
            if hit {
                matched.push(token);
            }
        }
        matched
    })
    .await
    .unwrap_or_default();
    if to_delete.is_empty() {
        return;
    }
    let Ok(mut tx) = db.begin().await else {
        return;
    };
    for chunk in to_delete.chunks(200) {
        let mut qb = sqlx::QueryBuilder::<sqlx::Sqlite>::new("DELETE FROM shares WHERE token IN (");
        let mut sep = qb.separated(", ");
        for tok in chunk {
            sep.push_bind(tok);
        }
        sep.push_unseparated(")");
        let _ = qb.build().execute(&mut *tx).await;
    }
    let _ = tx.commit().await;
}

/// 当源文件或目录被删除、移动或重命名时，同步删除对应所有缩略图缓存文件与索引记录
pub async fn purge_thumbs_for_path(db: &SqlitePool, thumbs_dir: &Path, full_path: &Path) {
    let exact = full_path.to_string_lossy().trim_end_matches('/').to_string();
    if exact.is_empty() {
        return;
    }
    let escaped = exact
        .replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_");
    let prefix = format!("{escaped}/%");
    let prefix_exact = format!("{exact}/");
    // SQLite LIKE 默认对 ASCII 大小写不敏感，取回后在 Rust 层精确按区分大小写匹配，防止 Linux 大小写不同文件误删
    let raw_rows: Vec<(String, String)> = sqlx::query_as(
        "SELECT cache_rel, source_path FROM thumb_cache WHERE source_path = ?1 OR source_path LIKE ?2 ESCAPE '\\'",
    )
    .bind(&exact)
    .bind(&prefix)
    .fetch_all(db)
    .await
    .unwrap_or_default();

    let rows: Vec<String> = raw_rows
        .into_iter()
        .filter(|(_, src)| src == &exact || src.starts_with(&prefix_exact))
        .map(|(rel, _)| rel)
        .collect();

    let thumbs_owned = thumbs_dir.to_path_buf();
    let rows_fs = rows.clone();
    let _ = tokio::task::spawn_blocking(move || {
        for rel in &rows_fs {
            let p = thumbs_owned.join(rel);
            let _ = std::fs::remove_file(&p);
            if let Some(parent) = p.parent()
                && parent != thumbs_owned
            {
                let _ = std::fs::remove_dir(parent);
            }
        }
    })
    .await;
    delete_thumb_rows_batched(db, &rows).await;
}

/// 启动/定期清理：移除源文件已不存在的缩略图，以及无索引记录的孤立旧缩略图文件
pub async fn sweep_orphan_thumbs(db: &SqlitePool, thumbs_dir: &Path) {
    let sweep_cutoff = std::time::SystemTime::now()
        .checked_sub(std::time::Duration::from_secs(30))
        .unwrap_or(std::time::UNIX_EPOCH);
    let rows: Vec<(String, String)> = match sqlx::query_as("SELECT cache_rel, source_path FROM thumb_cache")
        .fetch_all(db)
        .await
    {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!("sweep_orphan_thumbs skipped due to SQLite error: {e}");
            return;
        }
    };

    // 在阻塞池检查源文件是否存在，避免阻塞 Tokio 异步工作线程；任务异常时中止清理以防误删全库缩略图
    let (valid_rels, stale_rels) = match tokio::task::spawn_blocking(move || {
        let mut valid = HashSet::with_capacity(rows.len());
        let mut stale = Vec::new();
        for (rel, src) in rows {
            if Path::new(&src).exists() {
                valid.insert(rel);
            } else {
                stale.push(rel);
            }
        }
        (valid, stale)
    })
    .await
    {
        Ok(res) => res,
        Err(e) => {
            tracing::warn!("sweep_orphan_thumbs aborted due to blocking task error: {e}");
            return;
        }
    };

    delete_thumb_rows_batched(db, &stale_rels).await;

    // 在阻塞池批量删除失效缩略图并扫描无数据库索引的孤立旧缓存文件（跳过 30 秒内刚写入的缩略图）
    let thumbs_owned = thumbs_dir.to_path_buf();
    let _ = tokio::task::spawn_blocking(move || {
        for rel in stale_rels {
            let _ = std::fs::remove_file(thumbs_owned.join(&rel));
        }
        let Ok(top_rd) = std::fs::read_dir(&thumbs_owned) else {
            return;
        };
        for sub in top_rd.flatten() {
            let sub_path = sub.path();
            if sub.file_type().is_ok_and(|ft| ft.is_dir()) {
                let sub_name = sub.file_name().to_string_lossy().into_owned();
                let mut has_files = false;
                if let Ok(rd) = std::fs::read_dir(&sub_path) {
                    for ent in rd.flatten() {
                        let fname = ent.file_name().to_string_lossy().into_owned();
                        let rel = format!("{sub_name}/{fname}");
                        if !valid_rels.contains(&rel) {
                            let recent = ent
                                .metadata()
                                .ok()
                                .and_then(|m| m.modified().ok())
                                .is_some_and(|t| t >= sweep_cutoff);
                            if recent {
                                has_files = true;
                            } else {
                                let _ = std::fs::remove_file(ent.path());
                            }
                        } else {
                            has_files = true;
                        }
                    }
                }
                if !has_files {
                    let _ = std::fs::remove_dir(&sub_path);
                }
            } else {
                let _ = std::fs::remove_file(&sub_path);
            }
        }
    })
    .await;
}
