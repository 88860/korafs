use crate::model::DownloadTask;
use korafs_core::config::QbConfig;
use korafs_core::error::AppError;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use std::path::PathBuf;

struct QbInspectGuard {
    engine: QbEngine,
    hash: Option<String>,
    tag: String,
    added_torrent: bool,
    stage_dir: Option<PathBuf>,
    armed: bool,
}

impl Drop for QbInspectGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        QbEngine::spawn_inspect_cleanup(
            self.engine.clone(),
            self.hash.clone(),
            self.tag.clone(),
            self.added_torrent,
            self.stage_dir.clone(),
        );
    }
}

#[derive(Clone)]
pub struct QbEngine {
    cfg: QbConfig,
    client: reqwest::Client,
    logged_in: Arc<AtomicBool>,
    login_epoch: Arc<AtomicU64>,
    login_lock: Arc<tokio::sync::Mutex<()>>,
    prefs_enforced: Arc<AtomicBool>,
    video_cache: Arc<Mutex<HashMap<String, bool>>>,
    in_flight_video_probes: Arc<Mutex<HashSet<String>>>,
    file_seen_complete_map: Arc<Mutex<HashMap<String, i64>>>,
    inspected_stage_dirs: Arc<Mutex<HashMap<String, std::path::PathBuf>>>,
}

impl QbEngine {
    pub fn new(cfg: QbConfig) -> Self {
        let client = crate::common::build_engine_client(&cfg.url, 30, 3, true);
        Self {
            cfg,
            client,
            logged_in: Arc::new(AtomicBool::new(false)),
            login_epoch: Arc::new(AtomicU64::new(0)),
            login_lock: Arc::new(tokio::sync::Mutex::new(())),
            prefs_enforced: Arc::new(AtomicBool::new(false)),
            video_cache: Arc::new(Mutex::new(HashMap::new())),
            in_flight_video_probes: Arc::new(Mutex::new(HashSet::new())),
            file_seen_complete_map: Arc::new(Mutex::new(HashMap::new())),
            inspected_stage_dirs: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    async fn rename_root_in_place(
        &self,
        hash: &str,
        orig_title: &str,
        current_paths: &HashMap<usize, String>,
        target_title: Option<&str>,
        conflict_isolate: bool,
    ) -> Result<Option<(String, bool)>, AppError> {
        let is_single = current_paths.len() == 1
            && current_paths.values().next().is_some_and(|p| !p.contains('/'));
        let all_prefixed = !is_single
            && !current_paths.is_empty()
            && {
                let first_seg = current_paths
                    .values()
                    .next()
                    .and_then(|p| p.split('/').next())
                    .unwrap_or("");
                !first_seg.is_empty()
                    && current_paths
                        .values()
                        .all(|p| p.starts_with(&format!("{first_seg}/")))
            };
        let orig_root = if is_single {
            current_paths.values().next().cloned().unwrap_or_default()
        } else if all_prefixed {
            current_paths
                .values()
                .next()
                .and_then(|p| p.split('/').next())
                .unwrap_or("")
                .to_string()
        } else {
            orig_title.to_string()
        };
        if orig_root.is_empty() {
            return Ok(None);
        }
        let clean_title = target_title.and_then(crate::hub::sanitize_single_segment);
        let desired_root = if is_single {
            let base = clean_title.clone().unwrap_or_else(|| orig_root.clone());
            if conflict_isolate {
                crate::hub::append_engine_suffix_for_file(&base, "qb")
            } else {
                base
            }
        } else {
            let base = clean_title.clone().unwrap_or_else(|| orig_root.clone());
            if conflict_isolate {
                crate::hub::append_engine_suffix_for_dir(&base, "qb")
            } else {
                base
            }
        };
        if desired_root.is_empty() {
            return Ok(None);
        }
        if !is_single && !all_prefixed && (conflict_isolate || clean_title.is_some()) {
            let _ = self
                .post_qb_form("/api/v2/torrents/rename", &[("hash", hash), ("name", desired_root.as_str())])
                .await;
            let prefix = format!("{desired_root}/");
            let orig_prefix = (!orig_root.is_empty() && orig_root != desired_root)
                .then(|| format!("{orig_root}/"));
            let mut sorted_entries: Vec<(usize, String)> = current_paths.iter().map(|(k, v)| (*k, v.clone())).collect();
            sorted_entries.sort_by_key(|(k, _)| *k);
            for (_, old_rel) in sorted_entries {
                if !old_rel.is_empty() && !old_rel.starts_with(&prefix) {
                    let stripped = orig_prefix
                        .as_deref()
                        .and_then(|p| old_rel.strip_prefix(p))
                        .unwrap_or(old_rel.as_str());
                    let new_rel = format!("{desired_root}/{stripped}");
                    let _ = self
                        .post_qb_form(
                            "/api/v2/torrents/renameFile",
                            &[("hash", hash), ("oldPath", old_rel.as_str()), ("newPath", new_rel.as_str())],
                        )
                        .await;
                }
            }
            return Ok(Some((desired_root, false)));
        }
        if desired_root == orig_root {
            return Ok(None);
        }
        let _ = self
            .post_qb_form("/api/v2/torrents/rename", &[("hash", hash), ("name", desired_root.as_str())])
            .await;
        if is_single {
            let _ = self
                .post_qb_form(
                    "/api/v2/torrents/renameFile",
                    &[("hash", hash), ("oldPath", orig_root.as_str()), ("newPath", desired_root.as_str())],
                )
                .await;
        } else if all_prefixed {
            let _ = self
                .post_qb_form(
                    "/api/v2/torrents/renameFolder",
                    &[("hash", hash), ("oldPath", orig_root.as_str()), ("newPath", desired_root.as_str())],
                )
                .await;
        }
        Ok(Some((desired_root, is_single)))
    }

    async fn wait_root_renamed(&self, hash: &str, expected_root: &str, is_single: bool) {
        let dir_prefix = format!("{expected_root}/");
        let h_enc = crate::common::url_encode_component(hash);
        for _ in 0..25 {
            if let Ok(r) = self.get_qb(&format!("/api/v2/torrents/files?hash={h_enc}")).await
                && let Ok(items) = r.json::<Vec<serde_json::Value>>().await
                && !items.is_empty()
            {
                let matched = if is_single {
                    items.first().and_then(|v| v["name"].as_str()) == Some(expected_root)
                } else {
                    items.iter().all(|v| v["name"].as_str().is_some_and(|n| n.starts_with(&dir_prefix)))
                };
                if matched {
                    return;
                }
            }
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        }
    }

    async fn get_qb(&self, path_and_query: &str) -> Result<reqwest::Response, AppError> {
        let base = self.cfg.url.trim_end_matches('/');
        let url = format!("{base}{path_and_query}");
        let epoch = self.login_epoch.load(Ordering::Relaxed);
        let mut resp = self
            .client
            .get(&url)
            .send()
            .await
            .map_err(|e| AppError::BadRequest(format!("qBittorrent 连接失败: {e}")))?;
        if resp.status() == reqwest::StatusCode::FORBIDDEN {
            self.force_login_if_stale(epoch).await?;
            resp = self
                .client
                .get(&url)
                .send()
                .await
                .map_err(|e| AppError::BadRequest(format!("qBittorrent 连接失败: {e}")))?;
        }
        Ok(resp)
    }

    async fn relocate_from_stage_and_cleanup(
        &self,
        hash: &str,
        stage_dir: std::path::PathBuf,
        target_dir: &str,
        wait_initial_sync: bool,
    ) -> Result<(), AppError> {
        let loc_resp = self
            .post_qb_form("/api/v2/torrents/setLocation", &[("hashes", hash), ("location", target_dir)])
            .await?;
        if !loc_resp.status().is_success() {
            return Err(AppError::BadRequest(format!(
                "qBittorrent 切换保存目录失败 (HTTP {})",
                loc_resp.status().as_u16()
            )));
        }
        let sd_str = stage_dir.to_string_lossy().trim_end_matches('/').to_string();
        let target_trim = target_dir.trim_end_matches('/');
        let h_enc = crate::common::url_encode_component(hash);
        if wait_initial_sync {
            for i in 0..10 {
                tokio::time::sleep(std::time::Duration::from_millis(250)).await;
                if let Ok(ir) = self.get_qb(&format!("/api/v2/torrents/info?hashes={h_enc}")).await
                    && let Ok(list) = ir.json::<Vec<serde_json::Value>>().await
                    && let Some(info) = list.first()
                {
                    let cur_sp = info["save_path"].as_str().unwrap_or("").trim_end_matches('/');
                    let state = info["state"].as_str().unwrap_or("");
                    if !cur_sp.is_empty() && cur_sp != sd_str && cur_sp == target_trim && state != "moving" {
                        crate::hub::cleanup_meta_stage_dir(&stage_dir);
                        return Ok(());
                    }
                    if i == 3 && cur_sp == sd_str && state != "moving" {
                        let _ = self
                            .post_qb_form("/api/v2/torrents/setLocation", &[("hashes", hash), ("location", target_dir)])
                            .await;
                    }
                }
            }
        }
        let eng = self.clone();
        let h = hash.to_string();
        let target_owned = target_trim.to_string();
        tokio::spawn(async move {
            let mut relocated = false;
            let h_q = crate::common::url_encode_component(&h);
            for i in 0..60 {
                tokio::time::sleep(std::time::Duration::from_millis(500)).await;
                if let Ok(ir) = eng.get_qb(&format!("/api/v2/torrents/info?hashes={h_q}")).await
                    && let Ok(list) = ir.json::<Vec<serde_json::Value>>().await
                    && let Some(info) = list.first()
                {
                    let cur_sp = info["save_path"].as_str().unwrap_or("").trim_end_matches('/');
                    let state = info["state"].as_str().unwrap_or("");
                    if !cur_sp.is_empty() && cur_sp != sd_str && state != "moving" {
                        relocated = true;
                        break;
                    }
                    if i == 2 && cur_sp == sd_str && state != "moving" {
                        let _ = eng
                            .post_qb_form("/api/v2/torrents/setLocation", &[("hashes", h.as_str()), ("location", target_owned.as_str())])
                            .await;
                    }
                }
            }
            if relocated {
                crate::hub::cleanup_meta_stage_dir(&stage_dir);
            } else {
                eprintln!(
                    "qB stage dir retained because relocation was not confirmed: hash={h} stage={}",
                    stage_dir.display()
                );
            }
        });
        Ok(())
    }

    async fn find_torrent_by_hash_or_tag(
        &self,
        orig_hash: Option<&str>,
        tag: Option<&str>,
    ) -> Option<serde_json::Value> {
        if let Some(t) = tag.map(str::trim).filter(|s| !s.is_empty())
            && let Ok(r) = self.get_qb(&format!("/api/v2/torrents/info?tag={}", crate::common::url_encode_component(t))).await
            && r.status().is_success()
            && let Ok(list) = r.json::<Vec<serde_json::Value>>().await
            && let Some(first) = list.into_iter().next()
        {
            return Some(first);
        }
        if let Some(h) = orig_hash.map(str::trim).filter(|s| !s.is_empty()) {
            if let Ok(r) = self.get_qb(&format!("/api/v2/torrents/info?hashes={}", crate::common::url_encode_component(h))).await
                && r.status().is_success()
                && let Ok(list) = r.json::<Vec<serde_json::Value>>().await
                && let Some(first) = list.into_iter().next()
            {
                return Some(first);
            }
            if let Ok(r) = self.get_qb("/api/v2/torrents/info").await
                && r.status().is_success()
                && let Ok(list) = r.json::<Vec<serde_json::Value>>().await
            {
                return list.into_iter().find(|v| qb_item_matches_hash(v, h));
            }
        }
        None
    }

    async fn remove_temp_tag(&self, hash: &str, tag: &str) {
        let _ = self
            .post_qb_form(
                "/api/v2/torrents/removeTags",
                &[("hashes", hash), ("tags", tag)],
            )
            .await;
        // 同步彻底删除 qBittorrent 全局标签定义，防止 Session\Tags 无限累积 korafs_iso_* 残留
        let _ = self
            .post_qb_form("/api/v2/torrents/deleteTags", &[("tags", tag)])
            .await;
    }

    async fn finalize_isolated_magnet(
        &self,
        orig_hash: &str,
        tag: Option<&str>,
        stage_dir: &std::path::Path,
        target_dir: &str,
        target_title: Option<&str>,
    ) {
        for iter in 0..360 {
            if let Some(info) = self.find_torrent_by_hash_or_tag(Some(orig_hash), tag).await {
                let active_hash = info["hash"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .unwrap_or(orig_hash);
                let orig_title = info["name"].as_str().unwrap_or("");
                if let Ok(r) = self.get_qb(&format!("/api/v2/torrents/files?hash={}", crate::common::url_encode_component(active_hash))).await
                    && let Ok(items) = r.json::<Vec<serde_json::Value>>().await
                    && !items.is_empty()
                {
                    let _ = self.action(active_hash, "pause").await;
                    tokio::time::sleep(std::time::Duration::from_millis(150)).await;
                    let mut current_paths = HashMap::new();
                    for (i, v) in items.iter().enumerate() {
                        let idx = v["index"].as_u64().map(|n| n as usize).unwrap_or(i);
                        if let Some(name) = v["name"].as_str() {
                            current_paths.insert(idx, name.to_string());
                        }
                    }
                    if let Ok(Some((exp, is_single))) = self
                        .rename_root_in_place(active_hash, orig_title, &current_paths, target_title, true)
                        .await
                    {
                        self.wait_root_renamed(active_hash, &exp, is_single).await;
                    }
                    let _ = self
                        .relocate_from_stage_and_cleanup(active_hash, stage_dir.to_path_buf(), target_dir, false)
                        .await;
                    let _ = self.action(active_hash, "resume").await;
                    if let Some(t) = tag {
                        self.remove_temp_tag(active_hash, t).await;
                    }
                    return;
                }
            } else if iter >= 10 {
                crate::hub::cleanup_meta_stage_dir(stage_dir);
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        }
    }

    fn base_origin(&self) -> String {
        let raw = self.cfg.url.trim_end_matches('/');
        if let Ok(u) = reqwest::Url::parse(raw) {
            return u.origin().ascii_serialization();
        }
        raw.to_string()
    }

    fn post_qb(&self, path: &str) -> reqwest::RequestBuilder {
        let base = self.cfg.url.trim_end_matches('/');
        let origin = self.base_origin();
        let url = format!("{base}{path}");
        self.client
            .post(url)
            .header(reqwest::header::REFERER, format!("{base}/"))
            .header(reqwest::header::ORIGIN, origin)
    }

    async fn post_qb_form(&self, path: &str, params: &[(&str, &str)]) -> Result<reqwest::Response, AppError> {
        let epoch = self.login_epoch.load(Ordering::Acquire);
        let mut resp = self
            .post_qb(path)
            .form(params)
            .send()
            .await
            .map_err(|e| AppError::BadRequest(format!("qBittorrent 连接失败: {e}")))?;
        if resp.status() == reqwest::StatusCode::FORBIDDEN {
            self.force_login_if_stale(epoch).await?;
            resp = self
                .post_qb(path)
                .form(params)
                .send()
                .await
                .map_err(|e| AppError::BadRequest(format!("qBittorrent 连接失败: {e}")))?;
        }
        Ok(resp)
    }

    async fn post_qb_multipart(
        &self,
        path: &str,
        ctype: String,
        body: Vec<u8>,
    ) -> Result<reqwest::Response, AppError> {
        let epoch = self.login_epoch.load(Ordering::Acquire);
        let mut resp = self
            .post_qb(path)
            .header(reqwest::header::CONTENT_TYPE, ctype.clone())
            .body(body.clone())
            .send()
            .await
            .map_err(|e| AppError::BadRequest(format!("qBittorrent 连接失败: {e}")))?;
        if resp.status() == reqwest::StatusCode::FORBIDDEN {
            self.force_login_if_stale(epoch).await?;
            resp = self
                .post_qb(path)
                .header(reqwest::header::CONTENT_TYPE, ctype)
                .body(body)
                .send()
                .await
                .map_err(|e| AppError::BadRequest(format!("qBittorrent 连接失败: {e}")))?;
        }
        Ok(resp)
    }

    async fn post_qb_with_fallback(
        &self,
        primary: &str,
        fallback: &str,
        params: &[(&str, &str)],
    ) -> Result<reqwest::Response, AppError> {
        let r = self.post_qb_form(primary, params).await?;
        if r.status() == reqwest::StatusCode::NOT_FOUND {
            self.post_qb_form(fallback, params).await
        } else {
            Ok(r)
        }
    }

    async fn fetch_torrent_files_map(&self, hash: &str) -> HashMap<usize, String> {
        let mut map = HashMap::new();
        let h_enc = crate::common::url_encode_component(hash);
        if let Ok(r) = self.get_qb(&format!("/api/v2/torrents/files?hash={h_enc}")).await
            && let Ok(items) = r.json::<Vec<serde_json::Value>>().await
        {
            for (i, v) in items.iter().enumerate() {
                let idx = v["index"].as_u64().map(|n| n as usize).unwrap_or(i);
                if let Some(name) = v["name"].as_str() {
                    map.insert(idx, name.to_string());
                }
            }
        }
        map
    }

    fn build_multipart(
        torrent: Option<(&[u8], &str)>,
        fields: &[(&str, String)],
    ) -> (String, Vec<u8>) {
        let boundary = format!("----KoraFSBoundary{}", chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0));
        let extra = torrent.map_or(0, |(bytes, _)| bytes.len() + 256);
        let mut body = Vec::with_capacity(extra + 512);
        if let Some((torrent_bytes, filename)) = torrent {
            let safe_name = filename.replace(['"', '\r', '\n', '\\', '/'], "_");
            let safe_name = if safe_name.trim().is_empty() { "upload.torrent" } else { safe_name.as_str() };
            body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
            body.extend_from_slice(
                format!(
                    "Content-Disposition: form-data; name=\"torrents\"; filename=\"{safe_name}\"\r\nContent-Type: application/x-bittorrent\r\n\r\n"
                )
                .as_bytes(),
            );
            body.extend_from_slice(torrent_bytes);
            body.extend_from_slice(b"\r\n");
        }
        for (k, v) in fields {
            body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
            body.extend_from_slice(
                format!("Content-Disposition: form-data; name=\"{k}\"\r\n\r\n{v}\r\n").as_bytes(),
            );
        }
        body.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
        (format!("multipart/form-data; boundary={boundary}"), body)
    }

    fn spawn_inspect_cleanup(
        engine: QbEngine,
        hash: Option<String>,
        tag: String,
        added_torrent: bool,
        stage_dir: Option<std::path::PathBuf>,
    ) {
        tokio::spawn(async move {
            let lookup_hash = hash.clone();
            if added_torrent {
                let resolved = if let Some(h) = hash {
                    Some(h)
                } else {
                    engine
                        .find_torrent_by_hash_or_tag(None, Some(&tag))
                        .await
                        .and_then(|v| v["hash"].as_str().filter(|s| !s.is_empty()).map(String::from))
                };
                if let Some(ref h) = resolved {
                    let active = if lookup_hash.is_some() {
                        engine
                            .find_torrent_by_hash_or_tag(Some(h), Some(&tag))
                            .await
                            .and_then(|v| v["hash"].as_str().filter(|s| !s.is_empty()).map(String::from))
                            .unwrap_or_else(|| h.clone())
                    } else {
                        h.clone()
                    };
                    engine.remove_temp_tag(&active, &tag).await;
                    let _ = engine.action_with_opts(&active, "delete", true).await;
                    if let Ok(mut map) = engine.inspected_stage_dirs.lock() {
                        map.remove(&active);
                    }
                } else {
                    let _ = engine
                        .post_qb_form("/api/v2/torrents/deleteTags", &[("tags", tag.as_str())])
                        .await;
                }
            } else {
                let _ = engine
                    .post_qb_form("/api/v2/torrents/deleteTags", &[("tags", tag.as_str())])
                    .await;
            }
            if let Some(ref h) = lookup_hash
                && let Ok(mut map) = engine.inspected_stage_dirs.lock()
            {
                map.remove(h);
            }
            if let Some(sd) = stage_dir {
                crate::hub::cleanup_meta_stage_dir(&sd);
            }
        });
    }

    async fn ensure_login(&self) -> Result<(), AppError> {
        if self.logged_in.load(Ordering::Relaxed) {
            return Ok(());
        }
        self.force_login().await
    }

    async fn force_login(&self) -> Result<(), AppError> {
        let epoch = self.login_epoch.load(Ordering::Relaxed);
        self.force_login_if_stale(epoch).await
    }

    async fn force_login_if_stale(&self, seen_epoch: u64) -> Result<(), AppError> {
        let need_prefs = {
            let _guard = self.login_lock.lock().await;
            if self.logged_in.load(Ordering::Relaxed) && self.login_epoch.load(Ordering::Acquire) != seen_epoch {
                return Ok(());
            }
            let resp = self.post_qb("/api/v2/auth/login")
                .form(&[("username", &self.cfg.username), ("password", &self.cfg.password)])
                .send().await.map_err(|e| AppError::BadRequest(format!("qBittorrent 连接失败: {e}")))?;
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            // qBittorrent v5.x returns HTTP 204 No Content (empty body) when WebUI\LocalHostAuth=false
            let ok = status == reqwest::StatusCode::NO_CONTENT || text.trim() == "Ok.";
            if !ok {
                self.logged_in.store(false, Ordering::Relaxed);
                return Err(AppError::BadRequest(format!(
                    "qBittorrent 登录被拒绝 (HTTP {}): {}",
                    status.as_u16(),
                    text.trim()
                )));
            }
            self.logged_in.store(true, Ordering::Relaxed);
            self.login_epoch.fetch_add(1, Ordering::Release);
            !self.prefs_enforced.load(Ordering::Relaxed)
        };
        if need_prefs && self.ensure_no_temp_prefs().await {
            self.prefs_enforced.store(true, Ordering::Relaxed);
        }
        Ok(())
    }

    /// 禁用 qBittorrent 临时目录与 .!qB 临时后缀，确保正在下载任务直接位于目标目录的真实文件夹中
    async fn ensure_no_temp_prefs(&self) -> bool {
        let mut prefs = serde_json::json!({
            "temp_path_enabled": false,
            "incomplete_files_ext": false,
            "preallocate_all": false,
            "export_dir": "",
            "export_dir_fin": "",
            "max_ratio_enabled": true,
            "max_ratio": 0,
            "max_seeding_time_enabled": true,
            "max_seeding_time": 0,
            "max_ratio_act": 0,
        });
        let save_dir = self.cfg.save_path.trim();
        if !save_dir.is_empty() {
            prefs["save_path"] = serde_json::json!(save_dir);
        }
        matches!(
            self.post_qb("/api/v2/app/setPreferences").form(&[("json", &prefs.to_string())]).send().await,
            Ok(resp) if resp.status().is_success()
        )
    }

    /// 每次添加新任务前实时拉取最新 trackers 并写入 qBittorrent 全局自动附加 trackers 配置（qBittorrent v5.x）
    pub async fn sync_trackers(&self) -> Vec<String> {
        let trackers = if self.cfg.auto_trackers { crate::trackers::fetch_latest_trackers_fast().await } else { Vec::new() };
        if trackers.is_empty() {
            return trackers;
        }
        let joined = crate::trackers::join_for_qb(&trackers);
        let this = self.clone();
        tokio::spawn(async move {
            let prefs = serde_json::json!({
                "add_trackers_enabled": true,
                "add_trackers": joined,
            });
            let _ = this.post_qb_form("/api/v2/app/setPreferences", &[("json", &prefs.to_string())]).await;
        });
        trackers
    }

    async fn add_trackers_to_torrent(&self, hash: &str, trackers: &[String]) {
        if hash.is_empty() || trackers.is_empty() {
            return;
        }
        let joined = crate::trackers::join_for_qb(trackers);
        let _ = self
            .post_qb_form("/api/v2/torrents/addTrackers", &[("hash", hash), ("urls", &joined)])
            .await;
    }

    /// 立即通过 WebUI API 同步默认保存目录与元数据策略（无需重启 qBittorrent）
    pub async fn sync_save_path(&self) {
        let save_dir = self.cfg.save_path.trim();
        if save_dir.is_empty() {
            return;
        }
        let Ok(_) = self.ensure_login().await else { return };
        let prefs = serde_json::json!({
            "save_path": save_dir,
            "temp_path_enabled": false,
            "export_dir": "",
            "export_dir_fin": "",
            "max_ratio_enabled": true,
            "max_ratio": 0,
            "max_seeding_time_enabled": true,
            "max_seeding_time": 0,
            "max_ratio_act": 0,
            "max_connec": 1000,
            "max_connec_per_torrent": 250,
            "max_uploads_per_torrent": 4,
            "connection_speed": 120,
            "hashing_threads": 2,
        });
        let _ = self
            .post_qb_form("/api/v2/app/setPreferences", &[("json", &prefs.to_string())])
            .await;
    }

    pub async fn test_connection(&self) -> Result<String, String> {
        self.ensure_login().await.map_err(|e| e.to_string())?;
        let resp = self.get_qb("/api/v2/app/version").await.map_err(|e| e.to_string())?;
        if !resp.status().is_success() {
            return Err(format!("HTTP {}", resp.status()));
        }
        let ver = resp.text().await.unwrap_or_default();
        Ok(format!("qBittorrent {}", ver.trim()))
    }

    /// 轻量拉取单个未完成任务的磁盘路径（仅请求 `/torrents/files`，跳过 `/torrents/info` 与广告分类）。
    pub(crate) async fn list_incomplete_paths(&self, hash: &str, save_path: &str) -> Vec<std::path::PathBuf> {
        let base = std::path::PathBuf::from(save_path.trim());
        let h_enc = crate::common::url_encode_component(hash);
        let Ok(resp) = self.get_qb(&format!("/api/v2/torrents/files?hash={h_enc}")).await else {
            return Vec::new();
        };
        if !resp.status().is_success() {
            return Vec::new();
        }
        let Ok(files) = resp.json::<Vec<serde_json::Value>>().await else {
            return Vec::new();
        };
        files
            .into_iter()
            .filter(|f| f["priority"].as_i64().unwrap_or(1) > 0 && f["progress"].as_f64().unwrap_or(0.0) < 0.9995)
            .filter_map(|f| {
                let rel = f["name"].as_str().map(|s| s.trim().trim_start_matches('/'))?;
                if rel.is_empty() { None } else { Some(base.join(rel)) }
            })
            .collect()
    }

    pub async fn list(&self) -> Result<Vec<DownloadTask>, AppError> {
        self.ensure_login().await?;
        let resp = self.get_qb("/api/v2/torrents/info").await?;
        if !resp.status().is_success() {
            return Err(AppError::BadRequest(format!("qBittorrent 查询列表失败 (HTTP {})", resp.status().as_u16())));
        }
        let items: Vec<serde_json::Value> = resp.json().await.map_err(|e| AppError::BadRequest(format!("qBittorrent 连接失败: {e}")))?;

        let mut out = Vec::with_capacity(items.len());
        let mut probe_indices: Vec<(usize, String)> = Vec::new();
        for v in items {
            let st = v["state"].as_str().unwrap_or("");
            let st_low = st.to_ascii_lowercase();
            let prog_val = v["progress"].as_f64().unwrap_or(0.0);
            let size_val = v["size"].as_u64().unwrap_or(0);
            let amount_left = v["amount_left"].as_u64().unwrap_or(u64::MAX);
            let pieces_have = v["pieces_have"].as_u64().unwrap_or(0);
            let pieces_num = v["pieces_num"].as_u64().unwrap_or(0);
            let (mut status, error_message) = map_qb_state(st, prog_val, size_val, amount_left);
            let awaiting_v2_verify = status == "downloading"
                && prog_val >= 0.9999
                && pieces_num > 0
                && pieces_have < pieces_num;
            if awaiting_v2_verify {
                status = "checking";
            }
            let seen_complete = v["seen_complete"]
                .as_i64()
                .filter(|&t| t > 0)
                .or_else(|| v["completion_on"].as_i64().filter(|&t| t > 0))
                .map(|t| t.saturating_mul(1000));
            let hash = v["hash"].as_str().unwrap_or("").to_string();
            let name = v["name"].as_str().unwrap_or("torrent").to_string();
            let has_video = if crate::model::is_video_filename(&name) {
                true
            } else if crate::model::has_known_non_video_ext(&name) {
                false
            } else if let Some(cached) = self.video_cache.lock().ok().and_then(|m| m.get(&hash).copied()) {
                cached
            } else {
                if !hash.is_empty()
                    && !st_low.contains("metadl")
                    && v["total_size"].as_i64().unwrap_or(0) > 0
                    && probe_indices.len() < 8
                {
                    probe_indices.push((out.len(), hash.clone()));
                }
                false
            };
            let dl_speed = if status == "downloading" || awaiting_v2_verify {
                v["dlspeed"].as_u64().unwrap_or(0)
            } else {
                0
            };
            let ul_speed = if status == "downloading" || status == "seeding" || awaiting_v2_verify {
                v["upspeed"].as_u64().unwrap_or(0)
            } else {
                0
            };
            let progress = if status == "completed" || status == "seeding" {
                100.0
            } else if awaiting_v2_verify {
                ((pieces_have as f64 / pieces_num as f64) * 100.0).clamp(0.0, 99.9)
            } else {
                (prog_val * 100.0).clamp(0.0, 99.9)
            };
            let raw_completed = v["completed"].as_u64().unwrap_or(0);
            let completed_size = if status == "completed" || status == "seeding" {
                size_val
            } else if awaiting_v2_verify && size_val > 0 {
                (((size_val as f64) * (progress / 100.0)).round() as u64).min(size_val)
            } else if size_val > 0 {
                raw_completed.min(size_val)
            } else {
                raw_completed
            };
            let info_hash = v["infohash_v1"]
                .as_str()
                .filter(|s| s.len() >= 32)
                .map(|s| s.to_ascii_lowercase())
                .or_else(|| (hash.len() >= 32).then(|| hash.to_ascii_lowercase()));
            out.push(DownloadTask {
                id: hash,
                engine: "qb".into(),
                name,
                status: status.into(),
                progress,
                total_size: size_val,
                completed_size,
                dl_speed,
                ul_speed,
                save_path: v["save_path"].as_str().unwrap_or("").into(),
                has_video,
                created_at: v["added_on"].as_i64().unwrap_or(0).saturating_mul(1000),
                seen_complete,
                error_message,
                info_hash,
            });
        }

        if !probe_indices.is_empty() {
            let eng = self.clone();
            let to_probe: Vec<String> = {
                let mut infl = self.in_flight_video_probes.lock().unwrap_or_else(|e| e.into_inner());
                probe_indices
                    .into_iter()
                    .filter_map(|(_, h)| if infl.insert(h.clone()) { Some(h) } else { None })
                    .collect()
            };
            if !to_probe.is_empty() {
                tokio::spawn(async move {
                    let mut join_set = tokio::task::JoinSet::new();
                    for h in to_probe {
                        let eng_c = eng.clone();
                        join_set.spawn(async move {
                            let found = if let Ok(Ok(r)) = tokio::time::timeout(
                                std::time::Duration::from_secs(4),
                                eng_c.get_qb(&format!("/api/v2/torrents/files?hash={}", crate::common::url_encode_component(&h))),
                            )
                            .await
                                && r.status().is_success()
                                && let Ok(files) = r.json::<Vec<serde_json::Value>>().await
                                && !files.is_empty()
                            {
                                Some(files.iter().any(|f| {
                                    f["name"].as_str().is_some_and(crate::model::is_video_filename)
                                }))
                            } else {
                                None
                            };
                            (h, found)
                        });
                    }
                    while let Some(res) = join_set.join_next().await {
                        if let Ok((h, found)) = res {
                            if let Some(ok) = found
                                && let Ok(mut m) = eng.video_cache.lock()
                            {
                                if m.len() > 2048 {
                                    let keys: Vec<String> = m.keys().take(512).cloned().collect();
                                    for k in keys {
                                        m.remove(&k);
                                    }
                                }
                                m.insert(h.clone(), ok);
                            }
                            if let Ok(mut infl) = eng.in_flight_video_probes.lock() {
                                infl.remove(&h);
                            }
                        }
                    }
                });
            }
        }
        Ok(out)
    }

    pub async fn add(&self, urls: &str, save_path: Option<&str>, rename: Option<&str>) -> Result<(), AppError> {
        self.ensure_login().await?;
        let trackers = self.sync_trackers().await;
        self.add_with_trackers(urls, save_path, rename, &trackers).await
    }

    async fn add_with_trackers(&self, urls: &str, save_path: Option<&str>, rename: Option<&str>, trackers: &[String]) -> Result<(), AppError> {
        let single_hash = if !urls.contains('\n') {
            crate::hub::extract_infohash(urls)
        } else {
            None
        };
        if let Some(ref hash) = single_hash
            && self.find_torrent_by_hash_or_tag(Some(hash), None).await.is_some()
        {
            return Err(AppError::BadRequest("该任务已存在于 qBittorrent 下载列表中".into()));
        }
        let mut fields = vec![
            ("urls", urls.to_string()),
            ("stopped", "false".to_string()),
            ("paused", "false".to_string()),
            ("useDownloadPath", "false".to_string()),
            ("contentLayout", "Original".to_string()),
        ];
        let dir = crate::common::resolve_optional_dir(save_path, &self.cfg.save_path);
        let clean_rename = rename.map(str::trim).filter(|s| !s.is_empty());
        let stage_dir = if clean_rename.is_some() && single_hash.is_some() {
            dir.as_deref().and_then(|p| crate::hub::make_meta_stage_dir(p, "qb"))
        } else {
            None
        };
        let iso_tag = stage_dir
            .as_ref()
            .map(|_| format!("korafs_iso_{}", uuid::Uuid::new_v4().simple()));
        if let Some(ref t) = iso_tag {
            fields.push(("tags", t.clone()));
        }
        if let Some(ref sd) = stage_dir {
            fields.push(("autoTMM", "false".to_string()));
            fields.push(("savepath", sd.to_string_lossy().into_owned()));
        } else if let Some(ref p) = dir {
            fields.push(("autoTMM", "false".to_string()));
            fields.push(("savepath", p.clone()));
        }
        // 冲突隔离磁力任务不提前传递 rename，避免元信息到达后 orig_title 与 desired_root 相等而跳过目录重命名
        if stage_dir.is_none()
            && let Some(r) = clean_rename
        {
            fields.push(("rename", r.to_string()));
        }
        let (ctype, body) = Self::build_multipart(None, &fields);
        let resp = self.post_qb_multipart("/api/v2/torrents/add", ctype, body).await?;
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        if !status.is_success() || text.trim().eq_ignore_ascii_case("Fails.") {
            if let Some(ref sd) = stage_dir {
                crate::hub::cleanup_meta_stage_dir(sd);
            }
            return Err(AppError::Internal(format!(
                "qBittorrent 添加任务失败 (HTTP {}): {}",
                status.as_u16(),
                text.trim()
            )));
        }
        // 提交成功后在后台异步补挂 trackers；若存在跨引擎冲突则等元数据就绪后原地改目录/单文件名并移回目标目录
        if let Some(hash) = single_hash {
            if !trackers.is_empty() {
                let eng = self.clone();
                let trs = trackers.to_vec();
                let h = hash.clone();
                let tag_clone = iso_tag.clone();
                tokio::spawn(async move {
                    tokio::time::sleep(std::time::Duration::from_millis(250)).await;
                    let active_h = eng
                        .find_torrent_by_hash_or_tag(Some(&h), tag_clone.as_deref())
                        .await
                        .and_then(|v| v["hash"].as_str().filter(|s| !s.is_empty()).map(String::from))
                        .unwrap_or(h);
                    eng.add_trackers_to_torrent(&active_h, &trs).await;
                });
            }
            if let (Some(sd), Some(target_dir)) = (stage_dir, dir) {
                let eng = self.clone();
                let td = target_dir.to_string();
                let title_owned = clean_rename.map(String::from);
                tokio::spawn(async move {
                    eng.finalize_isolated_magnet(&hash, iso_tag.as_deref(), &sd, &td, title_owned.as_deref()).await;
                });
            }
        }
        Ok(())
    }

    /// 批量分块提交下载链接（每批 100 条通过单个 HTTP 请求提交，轻松应对数千条链接）
    pub async fn add_batch(&self, urls: &[String], save_path: Option<&str>) -> Result<(usize, usize), AppError> {
        self.ensure_login().await?;
        let trackers = self.sync_trackers().await;
        if urls.len() == 1 {
            self.add_with_trackers(&urls[0], save_path, None, &trackers).await?;
            return Ok((1, 0));
        }
        let mut added = 0usize;
        let mut failed = 0usize;
        for chunk in urls.chunks(100) {
            let joined = chunk.join("\n");
            match self.add_with_trackers(&joined, save_path, None, &trackers).await {
                Ok(()) => added += chunk.len(),
                Err(_) => failed += chunk.len(),
            }
        }
        Ok((added, failed))
    }

    pub async fn add_torrent_bytes(
        &self,
        torrent_bytes: &[u8],
        filename: &str,
        save_path: Option<&str>,
        rename: Option<&str>,
    ) -> Result<(), AppError> {
        self.ensure_login().await?;
        let _ = self.sync_trackers().await;
        if let Some((hash, _)) = crate::torrent::extract_torrent_info(torrent_bytes, filename)
            && self.find_torrent_by_hash_or_tag(Some(&hash), None).await.is_some()
        {
            return Err(AppError::BadRequest("该任务已存在于 qBittorrent 下载列表中".into()));
        }
        let clean_rename = rename.map(str::trim).filter(|s| !s.is_empty());
        let need_isolate = clean_rename.is_some();
        let tag = need_isolate.then(|| format!("korafs_iso_{}", uuid::Uuid::new_v4().simple()));
        let paused_flag = if need_isolate { "true" } else { "false" };
        let mut fields = vec![
            ("stopped", paused_flag.to_string()),
            ("paused", paused_flag.to_string()),
            ("useDownloadPath", "false".to_string()),
            ("contentLayout", "Original".to_string()),
        ];
        if let Some(ref t) = tag {
            fields.push(("tags", t.clone()));
        }
        let dir = crate::common::resolve_optional_dir(save_path, &self.cfg.save_path);
        let stage_dir = if need_isolate {
            dir.as_deref().and_then(|d| crate::hub::make_meta_stage_dir(d, "qb"))
        } else {
            None
        };
        if let Some(ref sd) = stage_dir {
            fields.push(("autoTMM", "false".to_string()));
            fields.push(("savepath", sd.to_string_lossy().into_owned()));
        } else if let Some(ref p) = dir {
            fields.push(("autoTMM", "false".to_string()));
            fields.push(("savepath", p.clone()));
        }
        let (ctype, body) = Self::build_multipart(Some((torrent_bytes, filename)), &fields);
        let resp = self.post_qb_multipart("/api/v2/torrents/add", ctype, body).await?;
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        if !status.is_success() || text.trim().eq_ignore_ascii_case("Fails.") {
            if let Some(ref sd) = stage_dir {
                crate::hub::cleanup_meta_stage_dir(sd);
            }
            return Err(AppError::BadRequest(format!(
                "qBittorrent 添加种子失败 (HTTP {}): {}",
                status.as_u16(),
                text.trim()
            )));
        }
        if let Some(t) = tag {
            let t_enc = crate::common::url_encode_component(&t);
            let mut matched = false;
            for _ in 0..40 {
                if let Ok(r) = self.get_qb(&format!("/api/v2/torrents/info?tag={t_enc}")).await
                    && let Ok(list) = r.json::<Vec<serde_json::Value>>().await
                    && let Some(info) = list.first()
                    && let Some(hash) = info["hash"].as_str()
                    && !hash.is_empty()
                {
                    matched = true;
                    let orig_title = info["name"].as_str().unwrap_or("");
                    let current_paths = self.fetch_torrent_files_map(hash).await;
                    if let Ok(Some((exp, is_single))) = self
                        .rename_root_in_place(hash, orig_title, &current_paths, clean_rename, true)
                        .await
                    {
                        self.wait_root_renamed(hash, &exp, is_single).await;
                    }
                    if let Some(sd) = stage_dir.clone()
                        && let Some(ref target_dir) = dir
                    {
                        let _ = self
                            .relocate_from_stage_and_cleanup(hash, sd, target_dir, true)
                            .await;
                    } else if let Some(ref target_dir) = dir {
                        let _ = self
                            .post_qb_form("/api/v2/torrents/setLocation", &[("hashes", hash), ("location", target_dir)])
                            .await;
                    }
                    let _ = self.action(hash, "resume").await;
                    self.remove_temp_tag(hash, &t).await;
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(150)).await;
            }
            if !matched {
                let _ = self
                    .post_qb_form("/api/v2/torrents/deleteTags", &[("tags", t.as_str())])
                    .await;
                if let Some(ref sd) = stage_dir {
                    crate::hub::cleanup_meta_stage_dir(sd);
                }
                return Err(AppError::BadRequest("qBittorrent 接收种子后等待索引超时，请刷新列表确认".into()));
            }
        }
        Ok(())
    }

    /// 上传种子文件并暂停加载，毫秒级取回种子内全部文件列表供前端选片改名
    pub async fn inspect_torrent_bytes(
        &self,
        torrent_bytes: &[u8],
        filename: &str,
        save_path: Option<&str>,
    ) -> Result<(String, String, Vec<crate::model::InspectFile>), AppError> {
        self.ensure_login().await?;
        if let Some((hash, _)) = crate::torrent::extract_torrent_info(torrent_bytes, filename)
            && self.find_torrent_by_hash_or_tag(Some(&hash), None).await.is_some()
        {
            return Err(AppError::BadRequest("该任务已存在于 qBittorrent 下载列表中".into()));
        }
        let trackers = self.sync_trackers().await;
        let tag = format!("korafs_inspect_{}", uuid::Uuid::new_v4().simple());
        let mut fields = vec![
            ("stopped", "true".to_string()),
            ("paused", "true".to_string()),
            ("useDownloadPath", "false".to_string()),
            ("contentLayout", "Original".to_string()),
            ("tags", tag.clone()),
        ];
        let dir = crate::common::resolve_optional_dir(save_path, &self.cfg.save_path);
        let stage_dir = dir.as_deref().and_then(|d| crate::hub::make_meta_stage_dir(d, "qb"));
        let mut guard = QbInspectGuard {
            engine: self.clone(),
            hash: None,
            tag: tag.clone(),
            added_torrent: true,
            stage_dir: stage_dir.clone(),
            armed: true,
        };
        if let Some(ref sd) = stage_dir {
            fields.push(("autoTMM", "false".to_string()));
            fields.push(("savepath", sd.to_string_lossy().into_owned()));
        } else if let Some(ref d) = dir {
            fields.push(("autoTMM", "false".to_string()));
            fields.push(("savepath", d.clone()));
        }
        let (ctype, body) = Self::build_multipart(Some((torrent_bytes, filename)), &fields);
        let resp = self.post_qb_multipart("/api/v2/torrents/add", ctype, body).await?;
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        if !status.is_success() || text.trim().eq_ignore_ascii_case("Fails.") {
            return Err(AppError::BadRequest(format!(
                "种子文件无法被 qBittorrent 解析 (HTTP {}): {}",
                status.as_u16(),
                text.trim()
            )));
        }

        let mut hash = String::new();
        let mut title = filename.trim_end_matches(".torrent").to_string();
        let tag_enc = crate::common::url_encode_component(&tag);
        for _ in 0..24 {
            if let Ok(r) = self.get_qb(&format!("/api/v2/torrents/info?tag={tag_enc}")).await
                && let Ok(list) = r.json::<Vec<serde_json::Value>>().await
                && let Some(first) = list.first()
                && let Some(h) = first["hash"].as_str()
                && !h.is_empty()
            {
                hash = h.to_string();
                if let Some(n) = first["name"].as_str()
                    && !n.is_empty()
                {
                    title = n.to_string();
                }
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(150)).await;
        }
        if hash.is_empty() {
            return Err(AppError::BadRequest("未能读取种子任务信息（可能该种子已在下载列表中）".into()));
        }
        guard.hash = Some(hash.clone());
        if let Some(ref sd) = stage_dir
            && let Ok(mut map) = self.inspected_stage_dirs.lock()
        {
            if map.len() > 512 {
                let keys: Vec<String> = map.keys().take(map.len() / 2).cloned().collect();
                for k in keys {
                    map.remove(&k);
                }
            }
            map.insert(hash.clone(), sd.clone());
        }
        self.add_trackers_to_torrent(&hash, &trackers).await;
        let _ = self.action(&hash, "pause").await;
        self.remove_temp_tag(&hash, &tag).await;

        let h_enc = crate::common::url_encode_component(&hash);
        for _ in 0..20 {
            if let Ok(r) = self.get_qb(&format!("/api/v2/torrents/files?hash={h_enc}")).await
                && let Ok(items) = r.json::<Vec<serde_json::Value>>().await
                && !items.is_empty()
            {
                let files = items
                    .into_iter()
                    .enumerate()
                    .map(|(i, v)| {
                        crate::model::InspectFile::new(
                            v["index"].as_u64().map(|n| n as usize).unwrap_or(i),
                            v["name"].as_str().unwrap_or("file").into(),
                            v["size"].as_u64().unwrap_or(0),
                        )
                    })
                    .collect();
                guard.armed = false;
                return Ok((hash, title, files));
            }
            tokio::time::sleep(std::time::Duration::from_millis(150)).await;
        }
        Err(AppError::BadRequest("未能解析种子内文件列表".into()))
    }

    pub(crate) async fn action(&self, id: &str, act: &str) -> Result<(), AppError> {
        self.action_with_opts(id, act, false).await
    }

    pub async fn action_with_opts(&self, id: &str, act: &str, delete_files: bool) -> Result<(), AppError> {
        self.ensure_login().await?;
        let mut cleanup_targets: Vec<std::path::PathBuf> = Vec::new();
        let mut cleanup_roots: Vec<std::path::PathBuf> = Vec::new();
        if act == "delete" {
            if !self.cfg.save_path.trim().is_empty() {
                cleanup_roots.push(std::path::PathBuf::from(self.cfg.save_path.trim()));
            }
            if let Ok(mut map) = self.inspected_stage_dirs.lock() {
                for h in id.split('|') {
                    if let Some(sd) = map.remove(h) {
                        if let Some(meta_p) = sd.parent()
                            && let Some(base_p) = meta_p.parent()
                        {
                            cleanup_roots.push(base_p.to_path_buf());
                        }
                        cleanup_targets.push(sd);
                    }
                }
            }
            if delete_files
                && let Ok(resp) = self.get_qb(&format!("/api/v2/torrents/info?hashes={}", crate::common::url_encode_component(id))).await
                && let Ok(list) = resp.json::<Vec<serde_json::Value>>().await
            {
                for item in list {
                    let sp = item["save_path"].as_str().map(str::trim).filter(|s| !s.is_empty());
                    if let Some(s) = sp {
                        let sp_path = std::path::PathBuf::from(s);
                        if let Some(parent) = sp_path.parent()
                            && parent.file_name().and_then(|n| n.to_str()) == Some(".korafs-meta")
                        {
                            if let Some(base_p) = parent.parent() {
                                cleanup_roots.push(base_p.to_path_buf());
                            }
                            cleanup_targets.push(sp_path.clone());
                        } else {
                            cleanup_roots.push(sp_path.clone());
                        }
                    }
                    // 仅收集单文件路径，禁止把可能被多个任务共享的 root_path / content_path 目录送入 remove_dir_all
                    let mut collected_files = false;
                    if let Some(sp_str) = sp
                        && let Some(item_hash) = item["hash"].as_str().map(str::trim).filter(|s| !s.is_empty())
                        && let Ok(fresp) = self.get_qb(&format!("/api/v2/torrents/files?hash={}", crate::common::url_encode_component(item_hash))).await
                        && fresp.status().is_success()
                        && let Ok(files) = fresp.json::<Vec<serde_json::Value>>().await
                    {
                        let sp_base = std::path::PathBuf::from(sp_str);
                        for f in files {
                            if let Some(fname) = f["name"].as_str().map(str::trim).filter(|s| !s.is_empty()) {
                                let rel = fname.trim_start_matches('/');
                                cleanup_targets.push(sp_base.join(rel));
                                collected_files = true;
                            }
                        }
                    }
                    if !collected_files
                        && let Some(cp) = item["content_path"].as_str().map(str::trim).filter(|s| !s.is_empty())
                    {
                        let cp_path = std::path::PathBuf::from(cp);
                        if cp_path.is_file() {
                            cleanup_targets.push(cp_path);
                        }
                    }
                }
            }
        }
        let del_flag = if delete_files { "true" } else { "false" };
        let resp = match act {
            "pause" => {
                self.post_qb_with_fallback("/api/v2/torrents/stop", "/api/v2/torrents/pause", &[("hashes", id)]).await?
            }
            "resume" => {
                self.post_qb_with_fallback("/api/v2/torrents/start", "/api/v2/torrents/resume", &[("hashes", id)]).await?
            }
            "retry" => {
                let rc = self.post_qb_form("/api/v2/torrents/recheck", &[("hashes", id)]).await?;
                if !rc.status().is_success()
                    && rc.status() != reqwest::StatusCode::NOT_FOUND
                    && rc.status() != reqwest::StatusCode::CONFLICT
                {
                    return Err(AppError::BadRequest(format!("qBittorrent 校验任务失败 ({})", rc.status())));
                }
                self.post_qb_with_fallback("/api/v2/torrents/start", "/api/v2/torrents/resume", &[("hashes", id)]).await?
            }
            "delete" => {
                self.post_qb_form("/api/v2/torrents/delete", &[("hashes", id), ("deleteFiles", del_flag)]).await?
            }
            _ => return Err(AppError::BadRequest("未知操作".into())),
        };
        // 删除操作保持幂等：若异常任务或已消失任务返回 404/409 则视为删除成功
        if act == "delete" && (resp.status() == reqwest::StatusCode::NOT_FOUND || resp.status() == reqwest::StatusCode::CONFLICT) {
            if let Ok(mut fm) = self.file_seen_complete_map.lock() {
                fm.retain(|k, _| !id.split('|').any(|h| k.starts_with(h) && k.as_bytes().get(h.len()) == Some(&b':')));
            }
            if !cleanup_targets.is_empty() {
                crate::hub::spawn_zero_residue_cleanup(cleanup_targets, cleanup_roots);
            }
            return Ok(());
        }
        if !resp.status().is_success() {
            return Err(AppError::BadRequest(format!("qBittorrent 操作失败 ({})", resp.status())));
        }
        if act == "delete" {
            if let Ok(mut m) = self.video_cache.lock() {
                for h in id.split('|') {
                    m.remove(h);
                }
            }
            if let Ok(mut fm) = self.file_seen_complete_map.lock() {
                fm.retain(|k, _| !id.split('|').any(|h| k.starts_with(h) && k.as_bytes().get(h.len()) == Some(&b':')));
            }
            if !cleanup_targets.is_empty() {
                crate::hub::spawn_zero_residue_cleanup(cleanup_targets, cleanup_roots);
            }
        }
        Ok(())
    }

    /// 活跃态添加磁力并轮询等待 DHT 元数据，取回全部文件列表后立即暂停供前端勾选及改名
    pub async fn inspect_magnet(&self, magnet: &str, save_path: Option<&str>) -> Result<(String, String, Vec<crate::model::InspectFile>), AppError> {
        self.ensure_login().await?;
        let trackers = self.sync_trackers().await;
        let hash = crate::hub::extract_infohash(magnet)
            .ok_or_else(|| AppError::BadRequest("无效的磁力链接哈希".into()))?;
        if self.find_torrent_by_hash_or_tag(Some(&hash), None).await.is_some() {
            return Err(AppError::BadRequest("该任务已存在于 qBittorrent 下载列表中".into()));
        }
        let tag = format!("korafs_inspect_{}", uuid::Uuid::new_v4().simple());
        let mut guard = QbInspectGuard {
            engine: self.clone(),
            hash: Some(hash.clone()),
            tag: tag.clone(),
            added_torrent: false,
            stage_dir: None,
            armed: true,
        };
        {
            let mut form = vec![
                ("urls", magnet.to_string()),
                ("stopped", "false".to_string()),
                ("paused", "false".to_string()),
                ("useDownloadPath", "false".to_string()),
                ("contentLayout", "Original".to_string()),
                ("tags", tag.clone()),
            ];
            let dir = crate::common::resolve_optional_dir(save_path, &self.cfg.save_path);
            let stage_dir = dir.as_deref().and_then(|d| crate::hub::make_meta_stage_dir(d, "qb"));
            if let Some(ref sd) = stage_dir {
                form.push(("autoTMM", "false".to_string()));
                form.push(("savepath", sd.to_string_lossy().into_owned()));
                guard.stage_dir = Some(sd.clone());
                if let Ok(mut map) = self.inspected_stage_dirs.lock() {
                    if map.len() > 512 {
                        let keys: Vec<String> = map.keys().take(map.len() / 2).cloned().collect();
                        for k in keys {
                            map.remove(&k);
                        }
                    }
                    map.insert(hash.clone(), sd.clone());
                }
            } else if let Some(ref d) = dir {
                form.push(("autoTMM", "false".to_string()));
                form.push(("savepath", d.clone()));
            }
            let (ctype, body) = Self::build_multipart(None, &form);
            let resp = self.post_qb_multipart("/api/v2/torrents/add", ctype, body).await?;
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            if !status.is_success() || text.trim().eq_ignore_ascii_case("Fails.") {
                return Err(AppError::Internal(format!(
                    "qBittorrent 添加磁力失败 (HTTP {}): {}",
                    status.as_u16(),
                    text.trim()
                )));
            }
            guard.added_torrent = true;
            self.add_trackers_to_torrent(&hash, &trackers).await;
            let _ = self.action(&hash, "resume").await;
        }

        for _ in 0..60 {
            let info_opt = self.find_torrent_by_hash_or_tag(Some(&hash), Some(&tag)).await;
            let active_hash = info_opt
                .as_ref()
                .and_then(|v| v["hash"].as_str())
                .filter(|s| !s.is_empty())
                .unwrap_or(&hash)
                .to_string();
            if Some(&active_hash) != guard.hash.as_ref() {
                let prev = guard.hash.replace(active_hash.clone());
                if let Some(prev_h) = prev
                    && let Ok(mut map) = self.inspected_stage_dirs.lock()
                    && let Some(sd) = map.remove(&prev_h)
                {
                    map.insert(active_hash.clone(), sd);
                }
            }
            let resp = self.get_qb(&format!("/api/v2/torrents/files?hash={}", crate::common::url_encode_component(&active_hash))).await?;
            if let Ok(items) = resp.json::<Vec<serde_json::Value>>().await
                && !items.is_empty()
            {
                let _ = self.action(&active_hash, "pause").await;
                self.remove_temp_tag(&active_hash, &tag).await;
                let title = info_opt
                    .as_ref()
                    .and_then(|v| v["name"].as_str())
                    .filter(|s| !s.is_empty())
                    .unwrap_or(&active_hash)
                    .to_string();
                let files = items
                    .into_iter()
                    .enumerate()
                    .map(|(i, v)| {
                        crate::model::InspectFile::new(
                            v["index"].as_u64().map(|n| n as usize).unwrap_or(i),
                            v["name"].as_str().unwrap_or("file").into(),
                            v["size"].as_u64().unwrap_or(0),
                        )
                    })
                    .collect();
                guard.armed = false;
                return Ok((active_hash, title, files));
            }
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        }
        Err(AppError::BadRequest("解析元数据超时".into()))
    }

    /// 获取合集种子内的全部文件列表（含单文件进度与下载速度）
    pub async fn list_files(&self, hash: &str) -> Result<Vec<crate::model::TaskFileEntry>, AppError> {
        self.ensure_login().await?;
        let h_enc = crate::common::url_encode_component(hash);
        let (save_dir, task_speed, task_seen_complete) = if let Ok(ir) = self
            .get_qb(&format!("/api/v2/torrents/info?hashes={h_enc}"))
            .await
            && ir.status().is_success()
            && let Ok(infos) = ir.json::<Vec<serde_json::Value>>().await
            && let Some(first) = infos.first()
        {
            let sc = first["seen_complete"]
                .as_i64()
                .filter(|&t| t > 0)
                .or_else(|| first["completion_on"].as_i64().filter(|&t| t > 0))
                .map(|t| t.saturating_mul(1000));
            (
                first["save_path"].as_str().unwrap_or(&self.cfg.save_path).to_string(),
                first["dlspeed"].as_u64().unwrap_or(0),
                sc,
            )
        } else {
            (self.cfg.save_path.clone(), 0, None)
        };
        let resp = self
            .get_qb(&format!("/api/v2/torrents/files?hash={h_enc}"))
            .await?;
        if resp.status() == reqwest::StatusCode::NOT_FOUND {
            return Err(AppError::NotFound("未找到种子任务".into()));
        }
        if !resp.status().is_success() {
            return Err(AppError::BadRequest(format!("qBittorrent 获取文件列表失败 (HTTP {})", resp.status().as_u16())));
        }
        let items: Vec<serde_json::Value> = resp.json().await.map_err(|e| AppError::BadRequest(format!("qBittorrent 连接失败: {e}")))?;
        let raw: Vec<crate::model::InspectFile> = items
            .iter()
            .enumerate()
            .map(|(i, v)| {
                crate::model::InspectFile::new(
                    v["index"].as_u64().map(|n| n as usize).unwrap_or(i),
                    v["name"].as_str().unwrap_or("file").into(),
                    v["size"].as_u64().unwrap_or(0),
                )
            })
            .collect();
        let classified = crate::filter::classify_and_filter(raw);
        let mut rem_weights: Vec<u64> = Vec::with_capacity(classified.len());
        let mut total_rem: u128 = 0;
        for (i, f) in classified.iter().enumerate() {
            let prio = items.get(i).and_then(|v| v["priority"].as_u64()).unwrap_or(1);
            let frac = items.get(i).and_then(|v| v["progress"].as_f64()).unwrap_or(0.0).clamp(0.0, 1.0);
            let rem = if prio > 0 && frac < 0.9999 {
                ((f.size as f64) * (1.0 - frac)).round() as u64
            } else {
                0
            };
            rem_weights.push(rem);
            total_rem += rem as u128;
        }
        let now_ms = chrono::Utc::now().timestamp_millis();
        Ok(classified
            .into_iter()
            .enumerate()
            .map(|(i, f)| {
                let prog = items.get(i).and_then(|v| v["progress"].as_f64()).unwrap_or(0.0) * 100.0;
                let avail = items.get(i).and_then(|v| v["availability"].as_f64()).unwrap_or(-1.0);
                let key = format!("{}:{}", hash, f.index);
                let seen_complete = if avail >= 0.999 || prog >= 99.9 {
                    let ts = if prog >= 99.9 {
                        task_seen_complete.unwrap_or(now_ms)
                    } else {
                        now_ms
                    };
                    if let Ok(mut m) = self.file_seen_complete_map.lock() {
                        if m.len() >= 4096 && !m.contains_key(&key) {
                            let excess = m.len() / 2;
                            let mut keys: Vec<(String, i64)> = m.iter().map(|(k, &v)| (k.clone(), v)).collect();
                            keys.sort_by_key(|(_, v)| *v);
                            for (k, _) in keys.into_iter().take(excess) {
                                m.remove(&k);
                            }
                        }
                        m.insert(key, ts);
                    }
                    Some(ts)
                } else {
                    self.file_seen_complete_map
                        .lock()
                        .ok()
                        .and_then(|m| m.get(&key).copied())
                };
                let dl_speed = crate::common::allocate_file_dl_speed(task_speed, total_rem, rem_weights[i] as u128);
                let disk_path = if !save_dir.is_empty() {
                    Some(std::path::Path::new(&save_dir).join(&f.name))
                } else {
                    None
                };
                crate::model::TaskFileEntry {
                    index: f.index,
                    name: f.name,
                    size: f.size,
                    progress: prog,
                    dl_speed,
                    category: f.category,
                    is_ad: f.is_ad,
                    seen_complete,
                    local_mount: None,
                    local_path: None,
                    disk_path,
                }
            })
            .collect())
    }

    #[expect(clippy::too_many_arguments)]
    pub async fn commit_selected(
        &self,
        hash: &str,
        selected: &[usize],
        all_indices: &[usize],
        save_path: Option<&str>,
        title: Option<&str>,
        conflict_isolate: bool,
        renames: &[crate::hub::FileRenameItem],
    ) -> Result<(), AppError> {
        self.ensure_login().await?;
        let _ = self.action(hash, "pause").await;
        let mut orig_title = String::new();
        let mut current_save_path = String::new();
        let h_enc = crate::common::url_encode_component(hash);
        if let Ok(r) = self.get_qb(&format!("/api/v2/torrents/info?hashes={h_enc}")).await
            && let Ok(list) = r.json::<Vec<serde_json::Value>>().await
            && let Some(info) = list.first()
        {
            orig_title = info["name"].as_str().unwrap_or("").to_string();
            current_save_path = info["save_path"].as_str().unwrap_or("").trim_end_matches('/').to_string();
        }

        let mut current_paths = self.fetch_torrent_files_map(hash).await;

        for r in renames {
            let Some(new_rel) = crate::hub::sanitize_rel_path(&r.new_path) else {
                continue;
            };
            let old_rel = current_paths
                .get(&r.index)
                .cloned()
                .unwrap_or_else(|| r.old_path.clone());
            if old_rel.is_empty() || old_rel == new_rel {
                continue;
            }
            let resp = self.post_qb_form(
                "/api/v2/torrents/renameFile",
                &[("hash", hash), ("oldPath", old_rel.as_str()), ("newPath", new_rel.as_str())],
            ).await?;
            if !resp.status().is_success() {
                let body = resp.text().await.unwrap_or_default();
                return Err(AppError::BadRequest(format!("重命名文件失败: {}", body.trim())));
            }
            current_paths.insert(r.index, new_rel);
        }

        // 先在暂存目录内完成根目录/单文件改名并设置文件优先级，再 setLocation 移入目标目录，彻底避免碰触其他引擎的同名目录
        if let Some((exp, is_single)) = self
            .rename_root_in_place(hash, &orig_title, &current_paths, title, conflict_isolate)
            .await?
        {
            self.wait_root_renamed(hash, &exp, is_single).await;
        }

        let sel_set: std::collections::HashSet<usize> = selected.iter().copied().collect();
        let engine_all_indices: Vec<usize> = if !current_paths.is_empty() {
            current_paths.keys().copied().collect()
        } else {
            all_indices.to_vec()
        };
        let skip_ids: Vec<String> = engine_all_indices.iter().filter(|i| !sel_set.contains(i)).map(|i| i.to_string()).collect();
        let keep_ids: Vec<String> = selected.iter().map(|i| i.to_string()).collect();

        if !skip_ids.is_empty() {
            let skip_joined = skip_ids.join("|");
            let _ = self.post_qb_form(
                "/api/v2/torrents/filePrio",
                &[("hash", hash), ("id", &skip_joined), ("priority", "0")],
            ).await;
        }
        if !keep_ids.is_empty() {
            let keep_joined = keep_ids.join("|");
            let _ = self.post_qb_form(
                "/api/v2/torrents/filePrio",
                &[("hash", hash), ("id", &keep_joined), ("priority", "1")],
            ).await;
        }

        let dir = save_path
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                let def = self.cfg.save_path.trim();
                if def.is_empty() { None } else { Some(def) }
            });
        let staged = self.inspected_stage_dirs.lock().ok().and_then(|mut m| m.remove(hash));
        if let Some(sd) = staged
            && let Some(loc) = dir
        {
            self.relocate_from_stage_and_cleanup(hash, sd, loc, true).await?;
        } else if let Some(loc) = dir
            && loc.trim_end_matches('/') != current_save_path
        {
            let loc_resp = self
                .post_qb_form("/api/v2/torrents/setLocation", &[("hashes", hash), ("location", loc)])
                .await?;
            if !loc_resp.status().is_success() {
                return Err(AppError::BadRequest(format!(
                    "qBittorrent 切换保存目录失败 (HTTP {})",
                    loc_resp.status().as_u16()
                )));
            }
        }
        self.action(hash, "resume").await?;
        Ok(())
    }
}

fn qb_item_matches_hash(v: &serde_json::Value, hash: &str) -> bool {
    let target = hash.trim().to_ascii_lowercase();
    if target.is_empty() {
        return false;
    }
    for key in ["hash", "infohash_v1", "infohash_v2"] {
        if let Some(val) = v[key].as_str().map(|s| s.trim().to_ascii_lowercase())
            && !val.is_empty()
            && (val == target || (key == "infohash_v2" && target.len() == 40 && val.starts_with(&target)))
        {
            return true;
        }
    }
    false
}

pub(crate) fn map_qb_state(
    st: &str,
    prog_val: f64,
    size_val: u64,
    amount_left: u64,
) -> (&'static str, Option<String>) {
    let st_low = st.to_ascii_lowercase();
    let is_complete_bytes = prog_val >= 0.9999 || (size_val > 0 && amount_left == 0);
    match st_low.as_str() {
        "metadl" | "forcedmetadl" => ("metadata", None),
        "missingfiles" => ("error", Some("文件丢失，可点击重试重新校验".into())),
        "error" => ("error", Some("磁盘写入或任务状态异常，请检查目录权限与磁盘空间".into())),
        "unknown" => ("error", Some(format!("状态异常: {st}"))),
        "checkingdl" | "checkingup" | "checkingresumedata" | "allocating" | "moving" => ("checking", None),
        "queueddl" => ("queued", None),
        "queuedup" => if is_complete_bytes { ("completed", None) } else { ("queued", None) },
        "stoppedup" | "pausedup" => ("completed", None),
        "stoppeddl" | "pauseddl" => ("paused", None),
        "uploading" | "stalledup" | "forcedup" => ("seeding", None),
        "downloading" | "stalleddl" | "forceddl" => ("downloading", None),
        _ if st_low.contains("error") => ("error", Some(format!("状态异常: {st}"))),
        _ if st_low.contains("stopped") || st_low.contains("paused") => ("paused", None),
        _ if st.contains("UP") => ("seeding", None),
        _ if is_complete_bytes => ("completed", None),
        _ => ("downloading", None),
    }
}

#[cfg(test)]
mod tests {
    use super::{map_qb_state, qb_item_matches_hash};

    #[test]
    fn qb_item_matches_hybrid_v1_and_v2_hashes() {
        let item = serde_json::json!({
            "hash": "cb9d60b65fd050e37e165f18636b15d233573ab4",
            "infohash_v1": "47675d66186d505c9b4683d59462dcf1a8a53ff8",
            "infohash_v2": "cb9d60b65fd050e37e165f18636b15d233573ab424c215d22baf3dcc5bc83c0f"
        });
        assert!(qb_item_matches_hash(&item, "47675D66186D505C9B4683D59462DCF1A8A53FF8"));
        assert!(qb_item_matches_hash(&item, "cb9d60b65fd050e37e165f18636b15d233573ab4"));
        assert!(qb_item_matches_hash(&item, "cb9d60b65fd050e37e165f18636b15d233573ab424c215d22baf3dcc5bc83c0f"));
        assert!(!qb_item_matches_hash(&item, "0000000000000000000000000000000000000000"));
    }

    #[test]
    fn maps_qb_states_accurately() {
        assert_eq!(map_qb_state("checkingDL", 0.4, 1000, 600).0, "checking");
        assert_eq!(map_qb_state("checkingUP", 0.9, 1000, 0).0, "checking");
        assert_eq!(map_qb_state("checkingResumeData", 0.1, 1000, 900).0, "checking");
        assert_eq!(map_qb_state("allocating", 0.0, 1000, 1000).0, "checking");
        assert_eq!(map_qb_state("moving", 1.0, 1000, 0).0, "checking");
        assert_eq!(map_qb_state("queuedDL", 0.0, 1000, 1000).0, "queued");
        assert_eq!(map_qb_state("queuedUP", 1.0, 1000, 0).0, "completed");
        assert_eq!(map_qb_state("stoppedUP", 1.0, 1000, 0).0, "completed");
        assert_eq!(map_qb_state("pausedUP", 1.0, 1000, 0).0, "completed");
        assert_eq!(map_qb_state("stoppedDL", 0.5, 1000, 500).0, "paused");
        assert_eq!(map_qb_state("pausedDL", 0.5, 1000, 500).0, "paused");
        assert_eq!(map_qb_state("missingFiles", 0.5, 1000, 500).0, "error");
        assert_eq!(map_qb_state("error", 0.5, 1000, 500).0, "error");
        assert!(map_qb_state("error", 0.5, 1000, 500).1.unwrap().contains("权限"));
        assert_eq!(map_qb_state("downloading", 1.0, 1000, 0).0, "downloading");
        assert_eq!(map_qb_state("stalledDL", 1.0, 1000, 0).0, "downloading");
        assert_eq!(map_qb_state("metaDL", 0.0, 0, 0).0, "metadata");
    }
}
