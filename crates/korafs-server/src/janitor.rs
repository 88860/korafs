use korafs_core::context::CoreState;
use std::collections::HashSet;
use std::sync::Arc;

/// 7x24 小时长期稳定运行定期清理守护协程：自动清理过期分享、闲置直链、残留上传分片、临时暂存目录与限流缓存
pub(crate) fn spawn_janitor(
    core: CoreState,
    downloaders: Arc<korafs_downloader::hub::DownloaderHub>,
    hls: Arc<korafs_media::hls::HlsManager>,
) {
    tokio::spawn(async move {
        let mut tick_count: u64 = 0;
        loop {
            tokio::select! {
                _ = core.shutdown_token.cancelled() => break,
                _ = tokio::time::sleep(std::time::Duration::from_secs(300)) => {}
            }
            tick_count = tick_count.wrapping_add(1);
            let now = chrono::Utc::now().timestamp();

            // 1. 清理到期分享链接
            let _ = sqlx::query("DELETE FROM shares WHERE expires_at > 0 AND expires_at < ?1")
                .bind(now)
                .execute(&core.db)
                .await;

            // 2. 清理 24 小时无连接或超过 10 分钟未启动的直接下载 Ticket（可命中列索引）
            let _ = sqlx::query(
                "DELETE FROM direct_tickets WHERE last_active_at < ?1 OR (first_access_at IS NULL AND created_at < ?2)",
            )
            .bind(now - 86400)
            .bind(now - 600)
            .execute(&core.db)
            .await;

            // 3. 清理过期上传会话与残留分片目录 (.korafs_uploads)
            let _ = sqlx::query("DELETE FROM upload_sessions WHERE expires_at < ?1")
                .bind(now)
                .execute(&core.db)
                .await;

            let active_uploads: Option<HashSet<String>> =
                match sqlx::query_scalar::<_, String>("SELECT id FROM upload_sessions")
                    .fetch_all(&core.db)
                    .await
                {
                    Ok(rows) => Some(rows.into_iter().collect()),
                    Err(e) => {
                        tracing::warn!("janitor skipped upload sweep due to SQLite error: {e}");
                        None
                    }
                };

            let mut cleanup_roots: Vec<std::path::PathBuf> =
                core.mounts.list_mounts().into_iter().map(|m| m.path).collect();
            if let Ok(user_roots) = sqlx::query_scalar::<_, String>(
                "SELECT DISTINCT root_dir FROM users WHERE trim(root_dir) != ''",
            )
            .fetch_all(&core.db)
            .await
            {
                for r in user_roots {
                    let p = std::path::PathBuf::from(r.trim());
                    if tokio::fs::metadata(&p).await.is_ok_and(|m| m.is_dir())
                        && !cleanup_roots.iter().any(|x| x == &p)
                    {
                        cleanup_roots.push(p);
                    }
                }
            }

            if let Some(active_uploads) = active_uploads {
                for root in &cleanup_roots {
                    let up_root = root.join(".korafs_uploads");
                    if let Ok(mut rd) = tokio::fs::read_dir(&up_root).await {
                        while let Ok(Some(ent)) = rd.next_entry().await {
                            let id = ent.file_name().to_string_lossy().into_owned();
                            if !active_uploads.contains(&id) {
                                let stale = ent
                                    .metadata()
                                    .await
                                    .ok()
                                    .and_then(|md| md.modified().ok())
                                    .and_then(|mt| mt.elapsed().ok())
                                    .map(|el| el.as_secs() > 600)
                                    .unwrap_or(false);
                                if stale {
                                    let _ = tokio::fs::remove_dir_all(ent.path()).await;
                                }
                            }
                        }
                    }
                }
            }

            // 4. 清理超过 1 小时的孤儿临时目录（每 5 分钟扫根层，每 30 分钟扫深度 4），跳过活跃任务前缀
            let active_prefixes: std::collections::HashSet<String> = core
                .task_tokens
                .iter()
                .map(|entry| entry.key().chars().take(8).collect::<String>())
                .collect();
            let sweep_depth = if tick_count.is_multiple_of(6) { 4 } else { 0 };
            for root in cleanup_roots {
                let prefixes = active_prefixes.clone();
                let _ = tokio::task::spawn_blocking(move || {
                    korafs_fs::tasks::remove_stale_tmp_artifacts(&root, sweep_depth, 3600, &prefixes);
                })
                .await;
            }

            // 5. 清理超过 24 小时的历史已完成/已取消/失败任务记录
            let _ = sqlx::query(
                "DELETE FROM tasks WHERE status IN ('done', 'failed', 'cancelled') AND updated_at < ?1",
            )
            .bind(now - 86400)
            .execute(&core.db)
            .await;

            // 6. 安全清理下载器内部残留的孤儿 .torrent / .fastresume / .resume 元数据（不影响任何活跃/做种任务）
            let cleaned =
                korafs_downloader::provision::cleanup_orphan_torrent_metadata(&downloaders).await;
            if cleaned > 0 {
                tracing::info!(
                    "Cleaned {} orphaned downloader torrent metadata files",
                    cleaned
                );
            }

            // 7. 清理源文件已删除或无索引的孤立缩略图缓存
            korafs_core::db::sweep_orphan_thumbs(&core.db, &core.config.media.thumbs_dir).await;

            // 8. 清理超过 2 小时的孤儿 HLS 转码临时目录（跳过仍在活跃播放的会话，同时覆盖 /tmp/korafs_hls 回退目录）
            for hls_base in [
                core.config.media.hls_tmp_dir.clone(),
                std::env::temp_dir().join("korafs_hls"),
            ] {
                if let Ok(mut rd) = tokio::fs::read_dir(&hls_base).await {
                    while let Ok(Some(ent)) = rd.next_entry().await {
                        let name = ent.file_name().to_string_lossy().into_owned();
                        if hls.is_session_active(&name) {
                            continue;
                        }
                        let stale = ent
                            .metadata()
                            .await
                            .ok()
                            .and_then(|md| md.modified().ok())
                            .and_then(|mt| mt.elapsed().ok())
                            .map(|el| el.as_secs() > 7200)
                            .unwrap_or(false);
                        if stale {
                            let _ = tokio::fs::remove_dir_all(ent.path()).await;
                        }
                    }
                }
            }

            // 9. 清理内存限流与去重缓存中的过期项，并触发非阻塞 PASSIVE 检查点（停机时执行 TRUNCATE）
            core.dl_dedup.retain(|_, ts| now - *ts < 60);
            core.login_limiter.retain(|_, (_, ts)| now - *ts < 600);
            core.link_limiter.retain(|_, (_, ts)| now - *ts < 300);
            let _ = sqlx::query("PRAGMA wal_checkpoint(PASSIVE)")
                .execute(&core.db)
                .await;
        }
    });
}

/// 同步活跃下载路径至缩略图引擎，防止对未完成下载文件生成损坏缩略图
pub(crate) fn spawn_active_download_sync(
    dl_hub: Arc<korafs_downloader::hub::DownloaderHub>,
    thumbs_sync: Arc<korafs_media::thumb::ThumbManager>,
    shutdown: tokio_util::sync::CancellationToken,
) {
    tokio::spawn(async move {
        let mut idle_secs: u64 = 4;
        loop {
            if shutdown.is_cancelled() {
                break;
            }
            let sleep_secs = if dl_hub.enabled_engines().is_empty() {
                thumbs_sync.set_active_download_paths(Vec::new());
                idle_secs = 30;
                30
            } else {
                let active_paths = dl_hub.active_download_paths().await;
                let has_active = !active_paths.is_empty();
                thumbs_sync.set_active_download_paths(active_paths);
                if has_active {
                    idle_secs = 4;
                    4
                } else {
                    let cur = idle_secs;
                    idle_secs = (idle_secs * 2).min(30);
                    cur
                }
            };
            tokio::select! {
                _ = shutdown.cancelled() => break,
                _ = tokio::time::sleep(std::time::Duration::from_secs(sleep_secs)) => {}
                _ = dl_hub.wait_activity() => {
                    idle_secs = 4;
                }
            }
        }
    });
}
