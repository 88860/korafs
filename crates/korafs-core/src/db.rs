use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous};
use sqlx::SqlitePool;
use std::collections::HashSet;
use std::path::Path;
use std::str::FromStr;

pub async fn init_pool(db_path: &str) -> Result<SqlitePool, Box<dyn std::error::Error>> {
    if let Some(parent) = Path::new(db_path).parent() {
        std::fs::create_dir_all(parent)?;
    }
    let opts = SqliteConnectOptions::from_str(&format!("sqlite://{db_path}"))?
        .create_if_missing(true)
        .journal_mode(SqliteJournalMode::Wal)
        .synchronous(SqliteSynchronous::Normal)
        .busy_timeout(std::time::Duration::from_secs(5))
        .pragma("mmap_size", "268435456")
        .pragma("cache_size", "-8000")
        .pragma("temp_store", "MEMORY")
        .pragma("journal_size_limit", "67108864")
        .pragma("foreign_keys", "ON");

    let max_conns = std::thread::available_parallelism()
        .map(|n| (n.get() as u32 * 2).clamp(4, 12))
        .unwrap_or(8);
    let pool = SqlitePoolOptions::new().max_connections(max_conns).connect_with(opts).await?;
    sqlx::migrate!("./migrations").run(&pool).await?;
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
    let rows: Vec<String> = sqlx::query_scalar(
        "SELECT cache_rel FROM thumb_cache WHERE source_path = ?1 OR source_path LIKE ?2 ESCAPE '\\'",
    )
    .bind(&exact)
    .bind(&prefix)
    .fetch_all(db)
    .await
    .unwrap_or_default();

    for rel in &rows {
        let p = thumbs_dir.join(rel);
        let _ = tokio::fs::remove_file(&p).await;
        if let Some(parent) = p.parent()
            && parent != thumbs_dir
        {
            let _ = tokio::fs::remove_dir(parent).await;
        }
    }
    if !rows.is_empty() {
        let _ = sqlx::query(
            "DELETE FROM thumb_cache WHERE source_path = ?1 OR source_path LIKE ?2 ESCAPE '\\'",
        )
        .bind(&exact)
        .bind(&prefix)
        .execute(db)
        .await;
    }
}

/// 启动/定期清理：移除源文件已不存在的缩略图，以及无索引记录的孤立旧缩略图文件
pub async fn sweep_orphan_thumbs(db: &SqlitePool, thumbs_dir: &Path) {
    let rows: Vec<(String, String)> =
        sqlx::query_as("SELECT cache_rel, source_path FROM thumb_cache")
            .fetch_all(db)
            .await
            .unwrap_or_default();

    let mut valid_rels = HashSet::with_capacity(rows.len());
    for (rel, src) in rows {
        if Path::new(&src).exists() {
            valid_rels.insert(rel);
        } else {
            let _ = tokio::fs::remove_file(thumbs_dir.join(&rel)).await;
            let _ = sqlx::query("DELETE FROM thumb_cache WHERE cache_rel = ?1")
                .bind(&rel)
                .execute(db)
                .await;
        }
    }

    // 扫描缩略图目录，清理无数据库索引的孤立缓存文件（防止历史遗留文件无限囤积）
    if let Ok(mut top_rd) = tokio::fs::read_dir(thumbs_dir).await {
        while let Ok(Some(sub)) = top_rd.next_entry().await {
            let sub_path = sub.path();
            if sub_path.is_dir() {
                let sub_name = sub.file_name().to_string_lossy().into_owned();
                let mut has_files = false;
                if let Ok(mut rd) = tokio::fs::read_dir(&sub_path).await {
                    while let Ok(Some(ent)) = rd.next_entry().await {
                        let fname = ent.file_name().to_string_lossy().into_owned();
                        let rel = format!("{sub_name}/{fname}");
                        if !valid_rels.contains(&rel) {
                            let _ = tokio::fs::remove_file(ent.path()).await;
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
