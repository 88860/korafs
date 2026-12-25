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

    for rel in &rows {
        let p = thumbs_dir.join(rel);
        let _ = tokio::fs::remove_file(&p).await;
        if let Some(parent) = p.parent()
            && parent != thumbs_dir
        {
            let _ = tokio::fs::remove_dir(parent).await;
        }
        let _ = sqlx::query("DELETE FROM thumb_cache WHERE cache_rel = ?1")
            .bind(rel)
            .execute(db)
            .await;
    }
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

    // 在阻塞池检查源文件是否存在，避免阻塞 Tokio 异步工作线程
    let (valid_rels, stale_rels) = tokio::task::spawn_blocking(move || {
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
    .unwrap_or_default();

    for rel in stale_rels {
        let _ = tokio::fs::remove_file(thumbs_dir.join(&rel)).await;
        let _ = sqlx::query("DELETE FROM thumb_cache WHERE cache_rel = ?1")
            .bind(&rel)
            .execute(db)
            .await;
    }

    // 扫描缩略图目录，清理无数据库索引的孤立旧缓存文件（跳过 30 秒内刚写入的缩略图，消除并发生成竞态）
    if let Ok(mut top_rd) = tokio::fs::read_dir(thumbs_dir).await {
        while let Ok(Some(sub)) = top_rd.next_entry().await {
            let sub_path = sub.path();
            if sub.file_type().await.is_ok_and(|ft| ft.is_dir()) {
                let sub_name = sub.file_name().to_string_lossy().into_owned();
                let mut has_files = false;
                if let Ok(mut rd) = tokio::fs::read_dir(&sub_path).await {
                    while let Ok(Some(ent)) = rd.next_entry().await {
                        let fname = ent.file_name().to_string_lossy().into_owned();
                        let rel = format!("{sub_name}/{fname}");
                        if !valid_rels.contains(&rel) {
                            let recent = ent
                                .metadata()
                                .await
                                .ok()
                                .and_then(|m| m.modified().ok())
                                .is_some_and(|t| t >= sweep_cutoff);
                            if recent {
                                has_files = true;
                            } else {
                                let _ = tokio::fs::remove_file(ent.path()).await;
                            }
                        } else {
                            has_files = true;
                        }
                    }
                }
                if !has_files {
                    let _ = tokio::fs::remove_dir(&sub_path).await;
                }
            } else {
                let _ = tokio::fs::remove_file(&sub_path).await;
            }
        }
    }
}
