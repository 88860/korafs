use base64::Engine as _;
use korafs_core::{config::TransmissionConfig, error::AppError};
use reqwest::Client;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use tokio::sync::RwLock;

use crate::model::{is_video_filename, DownloadTask, InspectFile, TaskFileEntry};

/// Transmission 4.x+ JSON-RPC 客户端（支持自动 409 Session-Id 握手、自动拉取 Trackers、单文件速率与重试）
type EndgameStallEntry = (u64, std::time::Instant, Option<std::time::Instant>);

#[derive(Clone)]
pub struct TransmissionClient {
    cfg: TransmissionConfig,
    client: Client,
    session_id: Arc<RwLock<String>>,
    seen_complete_map: Arc<Mutex<HashMap<String, i64>>>,
    file_seen_complete_map: Arc<Mutex<HashMap<String, i64>>>,
    inspected_stage_dirs: Arc<Mutex<HashMap<String, std::path::PathBuf>>>,
    video_cache: Arc<Mutex<HashMap<String, bool>>>,
    in_flight_video_probes: Arc<Mutex<HashSet<String>>>,
    endgame_stalls: Arc<Mutex<HashMap<String, EndgameStallEntry>>>,
}

impl TransmissionClient {
    pub fn new(cfg: TransmissionConfig) -> Self {
        let client = crate::common::shared_stateless_client(&cfg.rpc_url);
        Self {
            cfg,
            client,
            session_id: Arc::new(RwLock::new(String::new())),
            seen_complete_map: Arc::new(Mutex::new(HashMap::new())),
            file_seen_complete_map: Arc::new(Mutex::new(HashMap::new())),
            inspected_stage_dirs: Arc::new(Mutex::new(HashMap::new())),
            video_cache: Arc::new(Mutex::new(HashMap::new())),
            in_flight_video_probes: Arc::new(Mutex::new(HashSet::new())),
            endgame_stalls: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    #[expect(clippy::too_many_arguments)]
    fn evaluate_endgame_stall(
        &self,
        hash: &str,
        raw_status: i64,
        pct_done: f64,
        left: u64,
        dl_speed: u64,
        desired_available: u64,
        peers_connected: u64,
    ) -> bool {
        let stalled_candidate = raw_status == 4
            && pct_done >= 0.99
            && left > 0
            && dl_speed == 0
            && desired_available >= left
            && peers_connected > 0;
        let Ok(mut map) = self.endgame_stalls.lock() else {
            return false;
        };
        if !stalled_candidate {
            // 保留刚触发的 stop/start 冷却窗口（10s 内），避免自愈重启瞬间清空 180s 冷却记录
            let keep_cooldown = map
                .get(hash)
                .and_then(|(_, _, lk)| *lk)
                .is_some_and(|k| k.elapsed() < std::time::Duration::from_secs(10));
            if !keep_cooldown {
                map.remove(hash);
            }
            return false;
        }
        let now = std::time::Instant::now();
        match map.get_mut(hash) {
            Some((prev_left, stalled_since, last_kick)) => {
                if *prev_left != left {
                    *prev_left = left;
                    *stalled_since = now;
                    false
                } else if stalled_since.elapsed() >= std::time::Duration::from_secs(45)
                    && last_kick.is_none_or(|k| k.elapsed() >= std::time::Duration::from_secs(180))
                {
                    *last_kick = Some(now);
                    true
                } else {
                    false
                }
            }
            None => {
                map.insert(hash.to_string(), (left, now, None));
                false
            }
        }
    }

    async fn rename_root_if_needed(
        &self,
        hash: &str,
        target_title: Option<&str>,
        conflict_isolate: bool,
        renames: &[crate::hub::FileRenameItem],
    ) -> Option<String> {
        let Ok(info) = self
            .rpc(
                "torrent-get",
                json!({ "ids": [hash], "fields": ["name", "files"] }),
            )
            .await
        else {
            return None;
        };
        let t = info["torrents"].as_array().and_then(|a| a.first())?;
        let mut files: Vec<String> = t["files"]
            .as_array()
            .map(|arr| {
                arr.iter()
                    .filter_map(|f| f["name"].as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default();
        if files.is_empty() {
            return None;
        }
        // 先应用单文件显式改名（Transmission torrent-rename-path 仅接受目标 basename）
        for r in renames {
            let Some(new_rel) = crate::hub::sanitize_rel_path(&r.new_path) else {
                continue;
            };
            let old_rel = files.get(r.index).cloned().unwrap_or_else(|| r.old_path.clone());
            if old_rel.is_empty() || old_rel == new_rel {
                continue;
            }
            if let Some(new_base) = new_rel.rsplit('/').next().filter(|s| !s.is_empty()) {
                let res = self
                    .rpc(
                        "torrent-rename-path",
                        json!({ "ids": [hash], "path": old_rel, "name": new_base }),
                    )
                    .await;
                if res.is_ok()
                    && let Some(slot) = files.get_mut(r.index)
                {
                    *slot = if let Some((parent, _)) = old_rel.rsplit_once('/') {
                        format!("{parent}/{new_base}")
                    } else {
                        new_base.to_string()
                    };
                }
            }
        }

        let is_single = files.len() == 1 && !files[0].contains('/');
        let first_seg = files[0].split('/').next().unwrap_or("").to_string();
        let all_prefixed = !is_single
            && !first_seg.is_empty()
            && files.iter().all(|f| f.starts_with(&format!("{first_seg}/")));
        let orig_root = if is_single {
            files[0].clone()
        } else if all_prefixed {
            first_seg
        } else {
            t["name"].as_str().unwrap_or("").to_string()
        };
        if orig_root.is_empty() {
            return None;
        }

        let clean_title = target_title.and_then(crate::hub::sanitize_single_segment);
        let desired_root = if is_single {
            let base = clean_title.clone().unwrap_or_else(|| orig_root.clone());
            if conflict_isolate {
                crate::hub::append_engine_suffix_for_file(&base, "transmission")
            } else {
                base
            }
        } else {
            let base = clean_title.clone().unwrap_or_else(|| orig_root.clone());
            if conflict_isolate {
                crate::hub::append_engine_suffix_for_dir(&base, "transmission")
            } else {
                base
            }
        };

        if !is_single && !all_prefixed && (conflict_isolate || clean_title.is_some()) {
            // 平铺多文件种子无公共根目录：返回隔离目录名，由调用方将 downloadDir 指向 target_dir/<desired_root>
            if !desired_root.is_empty() {
                return Some(desired_root);
            }
            return None;
        }

        if !desired_root.is_empty() && desired_root != orig_root {
            let _ = self
                .rpc(
                    "torrent-rename-path",
                    json!({ "ids": [hash], "path": orig_root, "name": desired_root }),
                )
                .await;
        }
        None
    }

    async fn start_torrent_now(&self, ids: Value) -> Result<(), AppError> {
        if self.rpc("torrent-start-now", json!({ "ids": ids.clone() })).await.is_ok() {
            return Ok(());
        }
        self.rpc("torrent-start", json!({ "ids": ids })).await?;
        Ok(())
    }

    async fn relocate_from_stage_and_start(
        &self,
        hash: &str,
        stage_dir: Option<&std::path::Path>,
        dest_dir: &str,
    ) -> Result<(), AppError> {
        let (downloaded, have_valid, have_unchecked) = if let Ok(latest) = self
            .rpc(
                "torrent-get",
                json!({ "ids": [hash], "fields": ["downloadedEver", "haveValid", "haveUnchecked"] }),
            )
            .await
            && let Some(lt) = latest["torrents"].as_array().and_then(|a| a.first())
        {
            (
                lt["downloadedEver"].as_u64().unwrap_or(0),
                lt["haveValid"].as_u64().unwrap_or(0),
                lt["haveUnchecked"].as_u64().unwrap_or(0),
            )
        } else {
            (0, 0, 0)
        };
        let has_disk_entries = stage_dir
            .and_then(|sd| std::fs::read_dir(sd).ok())
            .and_then(|mut rd| rd.next())
            .is_some();
        let has_data = has_disk_entries || downloaded > 0 || have_valid > 0 || have_unchecked > 0;
        self.rpc(
            "torrent-set-location",
            json!({ "ids": [hash], "location": dest_dir, "move": has_data }),
        )
        .await?;
        let dest_trim = dest_dir.trim_end_matches('/');
        let mut relocated = false;
        for i in 0..15 {
            if let Ok(cur) = self
                .rpc("torrent-get", json!({ "ids": [hash], "fields": ["downloadDir"] }))
                .await
                && let Some(dd) = cur["torrents"]
                    .as_array()
                    .and_then(|a| a.first())
                    .and_then(|x| x["downloadDir"].as_str())
                && dd.trim_end_matches('/') == dest_trim
            {
                relocated = true;
                break;
            }
            if i == 4 {
                let _ = self
                    .rpc(
                        "torrent-set-location",
                        json!({ "ids": [hash], "location": dest_dir, "move": has_data }),
                    )
                    .await;
            }
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        }
        self.start_torrent_now(json!([hash])).await?;
        for _ in 0..6 {
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
            if let Ok(st_info) = self
                .rpc("torrent-get", json!({ "ids": [hash], "fields": ["status", "isFinished", "leftUntilDone"] }))
                .await
                && let Some(st) = st_info["torrents"].as_array().and_then(|a| a.first())
            {
                let raw_st = st["status"].as_i64().unwrap_or(0);
                let finished = st["isFinished"].as_bool().unwrap_or(false)
                    || st["leftUntilDone"].as_u64() == Some(0);
                if raw_st != 0 || finished {
                    break;
                }
                let _ = self.start_torrent_now(json!([hash])).await;
            }
        }
        if let Some(sd) = stage_dir {
            if relocated {
                crate::hub::cleanup_meta_stage_dir(sd);
            } else {
                eprintln!(
                    "Transmission stage dir retained because relocation was not confirmed: hash={hash} stage={}",
                    sd.display()
                );
            }
        }
        Ok(())
    }

    async fn finalize_isolated_magnet(
        &self,
        hash: &str,
        stage_dir: &std::path::Path,
        target_dir: &str,
        target_title: Option<&str>,
    ) {
        for iter in 0..360 {
            if let Ok(info) = self
                .rpc(
                    "torrent-get",
                    json!({ "ids": [hash], "fields": ["files"] }),
                )
                .await
                && let Some(arr) = info["torrents"].as_array()
            {
                if arr.is_empty() {
                    if iter >= 10 {
                        crate::hub::cleanup_meta_stage_dir(stage_dir);
                        return;
                    }
                } else if let Some(t) = arr.first()
                    && t["files"].as_array().is_some_and(|f| !f.is_empty())
                {
                    let _ = self.rpc("torrent-stop", json!({ "ids": [hash] })).await;
                    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                    let iso_sub = self.rename_root_if_needed(hash, target_title, true, &[]).await;
                    let dest_dir = if let Some(ref sub) = iso_sub {
                        let p = std::path::Path::new(target_dir).join(sub);
                        let _ = std::fs::create_dir_all(&p);
                        p.to_string_lossy().into_owned()
                    } else {
                        target_dir.to_string()
                    };
                    let _ = self.relocate_from_stage_and_start(hash, Some(stage_dir), &dest_dir).await;
                    return;
                }
            }
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        }
    }

    fn rpc_url(&self) -> String {
        let u = self.cfg.rpc_url.trim().trim_end_matches('/');
        if u.ends_with("/transmission/rpc") {
            u.to_string()
        } else {
            format!("{u}/transmission/rpc")
        }
    }

    async fn rpc(&self, method: &str, arguments: Value) -> Result<Value, AppError> {
        let url = self.rpc_url();
        if url.is_empty() || url == "/transmission/rpc" {
            return Err(AppError::BadRequest("Transmission RPC 地址未配置".into()));
        }
        let body = json!({
            "method": method,
            "arguments": arguments,
        });

        for attempt in 0..2 {
            let sid = self.session_id.read().await.clone();
            let mut req = self.client.post(&url).json(&body);
            if !sid.is_empty() {
                req = req.header("X-Transmission-Session-Id", sid);
            }
            if !self.cfg.username.trim().is_empty() {
                req = req.basic_auth(self.cfg.username.trim(), Some(self.cfg.password.as_str()));
            }
            let resp = req
                .send()
                .await
                .map_err(|e| AppError::BadRequest(format!("Transmission 连接失败: {e}")))?;

            if resp.status().as_u16() == 409
                && attempt == 0
                && let Some(new_sid) = resp
                    .headers()
                    .get("X-Transmission-Session-Id")
                    .and_then(|v| v.to_str().ok())
            {
                *self.session_id.write().await = new_sid.to_string();
                continue;
            }
            if !resp.status().is_success() {
                return Err(AppError::BadRequest(format!(
                    "Transmission HTTP {}",
                    resp.status()
                )));
            }
            let val: Value = resp
                .json()
                .await
                .map_err(|e| AppError::BadRequest(format!("Transmission 响应解析失败: {e}")))?;
            let res_str = val["result"].as_str().unwrap_or("");
            if res_str != "success" {
                return Err(AppError::BadRequest(format!(
                    "Transmission RPC 错误: {res_str}"
                )));
            }
            return Ok(val["arguments"].clone());
        }

        Err(AppError::BadRequest(
            "Transmission Session 握手失败".into(),
        ))
    }

    /// 立即通过 RPC session-set 同步默认保存目录与种子清理策略（无需重启 Transmission）
    pub async fn sync_save_path(&self) {
        let save_dir = self.cfg.save_path.trim();
        if save_dir.is_empty() {
            return;
        }
        let _ = self
            .rpc(
                "session-set",
                json!({
                    "download-dir": save_dir,
                    "incomplete-dir-enabled": false,
                    "trash-original-torrent-files": true,
                    "seedRatioLimited": true,
                    "seedRatioLimit": 0,
                    "idle-seeding-limit-enabled": true,
                    "idle-seeding-limit": 0,
                    "peer-limit-global": 800,
                    "peer-limit-per-torrent": 200,
                    "cache-size-mb": 128,
                }),
            )
            .await;
    }

    pub async fn test_connection(&self) -> Result<String, String> {
        let args = self
            .rpc("session-get", json!({}))
            .await
            .map_err(|e| e.to_string())?;
        let ver = args["version"].as_str().unwrap_or("unknown");
        Ok(format!("Transmission {ver}"))
    }

    /// 同步公共 Trackers 到 Transmission 4.0+ 全局 default-trackers（自动附加到所有公开种子，绝不覆盖私有/原种子 Tracker）
    pub async fn sync_trackers(&self) -> Vec<String> {
        if !self.cfg.auto_trackers {
            return Vec::new();
        }
        let list = crate::trackers::fetch_latest_trackers_fast().await;
        if list.is_empty() {
            return list;
        }
        let joined = crate::trackers::join_for_transmission(&list);
        if joined.is_empty() {
            return list;
        }
        let this = self.clone();
        tokio::spawn(async move {
            let _ = this
                .rpc("session-set", json!({ "default-trackers": joined }))
                .await;
        });
        list
    }

    async fn attach_trackers_if_enabled(&self, id_or_hash: Value) {
        if !self.cfg.auto_trackers {
            return;
        }
        let list = self.sync_trackers().await;
        if list.is_empty() {
            return;
        }
        // Transmission 4.x 中 torrent-set.trackerList 为全量替换语义，必须先合并保留种子原有 trackers 避免丢失
        let mut merged_lines: Vec<String> = Vec::new();
        let mut seen = std::collections::HashSet::new();
        let Some(args) = self
            .rpc(
                "torrent-get",
                json!({
                    "ids": [id_or_hash.clone()],
                    "fields": ["isPrivate", "trackerList", "trackers"],
                }),
            )
            .await
            .ok()
        else {
            return;
        };
        let Some(t) = args["torrents"].as_array().and_then(|a| a.first()) else {
            return;
        };
        if t["isPrivate"].as_bool() == Some(true) {
            return;
        }
        if let Some(existing_str) = t["trackerList"].as_str() {
            for line in existing_str.lines() {
                let tr = line.trim();
                if crate::trackers::is_standard_bt_tracker(tr) && seen.insert(tr.to_string()) {
                    merged_lines.push(tr.to_string());
                }
            }
        } else if let Some(arr) = t["trackers"].as_array() {
            for tr_obj in arr {
                if let Some(ann) = tr_obj["announce"].as_str().map(str::trim)
                    && crate::trackers::is_standard_bt_tracker(ann)
                    && seen.insert(ann.to_string())
                {
                    merged_lines.push(ann.to_string());
                }
            }
        }
        for tr in &list {
            if crate::trackers::is_standard_bt_tracker(tr) && seen.insert(tr.clone()) {
                merged_lines.push(tr.clone());
            }
        }
        if merged_lines.is_empty() {
            return;
        }
        let tracker_list_str = merged_lines.join("\n\n");
        if self
            .rpc(
                "torrent-set",
                json!({
                    "ids": [id_or_hash.clone()],
                    "trackerList": tracker_list_str,
                }),
            )
            .await
            .is_ok()
        {
            let _ = self
                .rpc("torrent-reannounce", json!({ "ids": [id_or_hash] }))
                .await;
        }
    }

    pub async fn list(&self) -> Result<Vec<DownloadTask>, AppError> {
        let args = self
            .rpc(
                "torrent-get",
                json!({
                    "fields": [
                        "id", "hashString", "name", "status", "percentDone", "recheckProgress",
                        "metadataPercentComplete", "totalSize", "sizeWhenDone",
                        "leftUntilDone", "desiredAvailable", "isFinished", "peersConnected",
                        "doneDate", "activityDate", "rateDownload", "rateUpload",
                        "downloadDir", "addedDate", "error", "errorString"
                    ]
                }),
            )
            .await?;

        let arr = args["torrents"].as_array().cloned().unwrap_or_default();
        let mut out = Vec::with_capacity(arr.len());
        let mut live_hashes = std::collections::HashSet::with_capacity(arr.len());
        let mut probe_video_indices: Vec<(usize, String)> = Vec::new();
        for t in arr {
            let hash = t["hashString"]
                .as_str()
                .map(String::from)
                .unwrap_or_else(|| t["id"].as_i64().unwrap_or(0).to_string());
            live_hashes.insert(hash.clone());
            let name = t["name"].as_str().unwrap_or(&hash).to_string();
            let raw_status = t["status"].as_i64().unwrap_or(0);
            let err_code = t["error"].as_i64().unwrap_or(0);
            let err_str = t["errorString"].as_str().unwrap_or("").trim().to_string();
            let pct_done = t["percentDone"].as_f64().unwrap_or(0.0).clamp(0.0, 1.0);
            let recheck_prog = t["recheckProgress"].as_f64().unwrap_or(0.0).clamp(0.0, 1.0);
            let meta_pct = t["metadataPercentComplete"].as_f64().unwrap_or(1.0);
            let total = t["sizeWhenDone"]
                .as_u64()
                .or_else(|| t["totalSize"].as_u64())
                .unwrap_or(0);
            let left = t["leftUntilDone"].as_u64().unwrap_or(0);
            let desired_available = t["desiredAvailable"].as_u64().unwrap_or(0);
            let is_finished = t["isFinished"].as_bool().unwrap_or(false);
            let done_date = t["doneDate"].as_i64().unwrap_or(0);
            let activity_date = t["activityDate"].as_i64().unwrap_or(0);
            let completed = total.saturating_sub(left);
            let save_path = t["downloadDir"].as_str().unwrap_or("").to_string();
            let created_at = t["addedDate"].as_i64().unwrap_or(0) * 1000;

            let is_done_bytes = total > 0 && left == 0 && pct_done >= 0.9999 && meta_pct >= 1.0;
            let (status, progress) = map_tr_status(
                raw_status,
                err_code,
                meta_pct,
                pct_done,
                recheck_prog,
                total,
                left,
                is_finished,
            );
            let dl_speed = if status == "downloading" {
                t["rateDownload"].as_u64().unwrap_or(0)
            } else {
                0
            };
            let peers_connected = t["peersConnected"].as_u64().unwrap_or(0);
            if self.evaluate_endgame_stall(
                &hash,
                raw_status,
                pct_done,
                left,
                dl_speed,
                desired_available,
                peers_connected,
            ) {
                let me = self.clone();
                let h_owned = hash.clone();
                tokio::spawn(async move {
                    let _ = me.rpc("torrent-stop", json!({ "ids": [&h_owned] })).await;
                    tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
                    let _ = me.start_torrent_now(json!([&h_owned])).await;
                    let _ = me.rpc("torrent-reannounce", json!({ "ids": [&h_owned] })).await;
                });
            }
            let ul_speed = if status == "downloading" || status == "seeding" {
                t["rateUpload"].as_u64().unwrap_or(0)
            } else {
                0
            };

            let now_ms = chrono::Utc::now().timestamp_millis();
            let seen_complete = if done_date > 0 {
                let ts = done_date.saturating_mul(1000);
                if let Ok(mut map) = self.seen_complete_map.lock() {
                    if map.len() >= 4096 && !map.contains_key(&hash) {
                        let excess = map.len() / 2;
                        let mut keys: Vec<(String, i64)> = map.iter().map(|(k, &v)| (k.clone(), v)).collect();
                        keys.sort_by_key(|(_, v)| *v);
                        for (k, _) in keys.into_iter().take(excess) {
                            map.remove(&k);
                        }
                    }
                    map.insert(hash.clone(), ts);
                }
                Some(ts)
            } else if is_done_bytes || is_finished {
                let ts = if activity_date > 0 {
                    activity_date.saturating_mul(1000)
                } else if let Ok(map) = self.seen_complete_map.lock()
                    && let Some(&prev) = map.get(&hash)
                {
                    prev
                } else {
                    now_ms
                };
                if let Ok(mut map) = self.seen_complete_map.lock() {
                    map.entry(hash.clone()).or_insert(ts);
                }
                Some(ts)
            } else if left > 0 && desired_available >= left {
                if let Ok(mut map) = self.seen_complete_map.lock() {
                    map.insert(hash.clone(), now_ms);
                }
                Some(now_ms)
            } else {
                self.seen_complete_map.lock().ok().and_then(|m| m.get(&hash).copied())
            };

            let has_video = if is_video_filename(&name) {
                true
            } else if crate::model::has_known_non_video_ext(&name) {
                false
            } else if let Some(cached) = self.video_cache.lock().ok().and_then(|m| m.get(&hash).copied()) {
                cached
            } else {
                if !hash.is_empty() && meta_pct >= 1.0 && hash.len() >= 32 {
                    probe_video_indices.push((out.len(), hash.clone()));
                }
                false
            };

            let info_hash = if hash.len() >= 32 { Some(hash.to_ascii_lowercase()) } else { None };
            out.push(DownloadTask {
                id: hash,
                engine: "transmission".into(),
                name,
                status: status.into(),
                progress,
                total_size: total,
                completed_size: completed,
                dl_speed,
                ul_speed,
                save_path,
                has_video,
                created_at,
                seen_complete,
                error_message: if status == "error" && !err_str.is_empty() {
                    Some(err_str)
                } else {
                    None
                },
                info_hash,
            });
        }

        if let Ok(mut stalls) = self.endgame_stalls.lock() {
            stalls.retain(|k, _| live_hashes.contains(k));
        }

        if !probe_video_indices.is_empty() {
            let probe_ids: Vec<String> = {
                let mut infl = self.in_flight_video_probes.lock().unwrap_or_else(|e| e.into_inner());
                probe_video_indices
                    .into_iter()
                    .filter_map(|(_, h)| if infl.insert(h.clone()) { Some(h) } else { None })
                    .collect()
            };
            if !probe_ids.is_empty() {
                let eng = self.clone();
                tokio::spawn(async move {
                    if let Ok(Ok(files_res)) = tokio::time::timeout(
                        std::time::Duration::from_secs(4),
                        eng.rpc(
                            "torrent-get",
                            json!({ "ids": probe_ids, "fields": ["hashString", "files"] }),
                        ),
                    )
                    .await
                        && let Some(t_arr) = files_res["torrents"].as_array()
                        && let Ok(mut vc) = eng.video_cache.lock()
                    {
                        if vc.len() > 2048 {
                            let keys: Vec<String> = vc.keys().take(512).cloned().collect();
                            for k in keys {
                                vc.remove(&k);
                            }
                        }
                        for item in t_arr {
                            if let Some(hs) = item["hashString"].as_str()
                                && let Some(fs) = item["files"].as_array()
                                && !fs.is_empty()
                            {
                                let has_v = fs.iter().any(|f| f["name"].as_str().is_some_and(is_video_filename));
                                vc.insert(hs.to_string(), has_v);
                            }
                        }
                    }
                    if let Ok(mut infl) = eng.in_flight_video_probes.lock() {
                        for id in &probe_ids {
                            infl.remove(id);
                        }
                    }
                });
            }
        }
        Ok(out)
    }

    /// 单次批量拉取全部未完成 Transmission 任务的磁盘路径，消除 N 次串行 RPC。
    pub(crate) async fn list_incomplete_paths_batch(&self, ids: &[String]) -> HashMap<String, Vec<std::path::PathBuf>> {
        let mut out = HashMap::new();
        if ids.is_empty() {
            return out;
        }
        let Ok(Ok(res)) = tokio::time::timeout(
            std::time::Duration::from_secs(3),
            self.rpc(
                "torrent-get",
                json!({ "ids": ids, "fields": ["hashString", "downloadDir", "files", "fileStats"] }),
            ),
        )
        .await
        else {
            return out;
        };
        let Some(torrents) = res["torrents"].as_array() else {
            return out;
        };
        for t in torrents {
            let hash = t["hashString"].as_str().map(str::trim).unwrap_or("");
            let dir = t["downloadDir"].as_str().map(str::trim).unwrap_or("");
            if hash.is_empty() || dir.is_empty() {
                continue;
            }
            let base = std::path::PathBuf::from(dir);
            let Some(files) = t["files"].as_array() else { continue };
            let stats = t["fileStats"].as_array();
            let mut paths = Vec::new();
            for (idx, f) in files.iter().enumerate() {
                let wanted = stats
                    .and_then(|s| s.get(idx))
                    .and_then(|st| st["wanted"].as_bool())
                    .unwrap_or(true);
                if !wanted {
                    continue;
                }
                let len = f["length"].as_u64().unwrap_or(0);
                let done = f["bytesCompleted"].as_u64().unwrap_or(0);
                if len > 0 && done >= len {
                    continue;
                }
                if let Some(rel) = f["name"].as_str().map(|s| s.trim().trim_start_matches('/'))
                    && !rel.is_empty()
                {
                    paths.push(base.join(rel));
                }
            }
            if !paths.is_empty() {
                out.insert(hash.to_string(), paths);
            }
        }
        out
    }

    pub async fn add_with_name(&self, uri: &str, save_path: Option<&str>, custom_name: Option<&str>) -> Result<(), AppError> {
        let mut args = serde_json::Map::new();
        args.insert("filename".into(), json!(uri.trim()));
        args.insert("paused".into(), json!(false));
        let base_dir = save_path
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                let d = self.cfg.save_path.trim();
                if d.is_empty() { None } else { Some(d) }
            });
        let need_isolate = custom_name.map(str::trim).is_some_and(|s| !s.is_empty());
        let stage_dir = if need_isolate {
            base_dir.and_then(|d| crate::hub::make_meta_stage_dir(d, "tr"))
        } else {
            None
        };
        if let Some(ref sd) = stage_dir {
            args.insert("download-dir".into(), json!(sd.to_string_lossy()));
        } else if let Some(d) = base_dir {
            args.insert("download-dir".into(), json!(d));
        }
        let res = self.rpc("torrent-add", Value::Object(args)).await;
        let res = match res {
            Ok(v) => v,
            Err(e) => {
                if let Some(ref sd) = stage_dir {
                    crate::hub::cleanup_meta_stage_dir(sd);
                }
                return Err(e);
            }
        };
        if res["torrent-duplicate"]["hashString"].as_str().is_some() {
            if let Some(ref sd) = stage_dir {
                crate::hub::cleanup_meta_stage_dir(sd);
            }
            return Err(AppError::BadRequest("该任务已存在于 Transmission 下载列表中".into()));
        }
        if let Some(hash) = res["torrent-added"]["hashString"].as_str().map(String::from) {
            if crate::common::is_bt_uri(uri) {
                let client = self.clone();
                let h = hash.clone();
                tokio::spawn(async move {
                    client.attach_trackers_if_enabled(json!(h)).await;
                });
            }
            if let (Some(sd), Some(target_dir)) = (stage_dir, base_dir) {
                let client = self.clone();
                let td = target_dir.to_string();
                let title_owned = custom_name.map(str::trim).filter(|s| !s.is_empty()).map(String::from);
                tokio::spawn(async move {
                    client.finalize_isolated_magnet(&hash, &sd, &td, title_owned.as_deref()).await;
                });
            }
        } else if let Some(ref sd) = stage_dir {
            crate::hub::cleanup_meta_stage_dir(sd);
        }
        Ok(())
    }

    pub async fn add_batch(
        &self,
        urls: &[String],
        save_path: Option<&str>,
    ) -> Result<(usize, usize), AppError> {
        let mut ok = 0usize;
        let mut fail = 0usize;
        for u in urls {
            let trimmed = u.trim();
            if trimmed.is_empty() {
                continue;
            }
            if self.add_with_name(trimmed, save_path, None).await.is_ok() {
                ok += 1;
            } else {
                fail += 1;
            }
        }
        Ok((ok, fail))
    }

    pub async fn add_torrent_bytes(
        &self,
        bytes: &[u8],
        save_path: Option<&str>,
        custom_name: Option<&str>,
    ) -> Result<(), AppError> {
        let b64 = base64::engine::general_purpose::STANDARD.encode(bytes);
        let mut args = serde_json::Map::new();
        args.insert("metainfo".into(), json!(b64));
        let dir = save_path
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                let d = self.cfg.save_path.trim();
                if d.is_empty() { None } else { Some(d) }
            });
        let need_isolate = custom_name.map(str::trim).is_some_and(|s| !s.is_empty());
        let stage_dir = if need_isolate {
            dir.and_then(|d| crate::hub::make_meta_stage_dir(d, "tr"))
        } else {
            None
        };
        if need_isolate {
            args.insert("paused".into(), json!(true));
        }
        if let Some(ref sd) = stage_dir {
            args.insert("download-dir".into(), json!(sd.to_string_lossy()));
        } else if let Some(d) = dir {
            args.insert("download-dir".into(), json!(d));
        }
        let res = match self.rpc("torrent-add", Value::Object(args)).await {
            Ok(v) => v,
            Err(e) => {
                if let Some(ref sd) = stage_dir {
                    crate::hub::cleanup_meta_stage_dir(sd);
                }
                return Err(e);
            }
        };
        if res["torrent-duplicate"]["hashString"].as_str().is_some() {
            if let Some(ref sd) = stage_dir {
                crate::hub::cleanup_meta_stage_dir(sd);
            }
            return Err(AppError::BadRequest("该任务已存在于 Transmission 下载列表中".into()));
        }
        if let Some(hash) = res["torrent-added"]["hashString"].as_str() {
            if need_isolate {
                let iso_sub = self.rename_root_if_needed(hash, custom_name, true, &[]).await;
                if let Some(target_dir) = dir {
                    let dest_dir = if let Some(ref sub) = iso_sub {
                        let p = std::path::Path::new(target_dir).join(sub);
                        let _ = std::fs::create_dir_all(&p);
                        p.to_string_lossy().into_owned()
                    } else {
                        target_dir.to_string()
                    };
                    let _ = self
                        .relocate_from_stage_and_start(hash, stage_dir.as_deref(), &dest_dir)
                        .await;
                } else {
                    let _ = self.start_torrent_now(json!([hash])).await;
                    if let Some(ref sd) = stage_dir {
                        crate::hub::cleanup_meta_stage_dir(sd);
                    }
                }
            }
            self.attach_trackers_if_enabled(json!(hash)).await;
        } else if let Some(ref sd) = stage_dir {
            crate::hub::cleanup_meta_stage_dir(sd);
        }
        Ok(())
    }

    async fn inspect_torrent_or_magnet(
        &self,
        args_init: serde_json::Map<String, Value>,
        paused_after_add: bool,
        save_path: Option<&str>,
        missing_hash_err: &str,
    ) -> Result<(String, String, Vec<InspectFile>), AppError> {
        struct TrInspectGuard {
            engine: TransmissionClient,
            hash: Option<String>,
            stage_dir: Option<std::path::PathBuf>,
            armed: bool,
        }
        impl Drop for TrInspectGuard {
            fn drop(&mut self) {
                if !self.armed {
                    return;
                }
                let engine = self.engine.clone();
                let hash = self.hash.clone();
                let stage_dir = self.stage_dir.clone();
                tokio::spawn(async move {
                    if let Some(ref h) = hash {
                        let _ = engine
                            .rpc("torrent-remove", json!({ "ids": [h], "delete-local-data": true }))
                            .await;
                        if let Ok(mut map) = engine.inspected_stage_dirs.lock() {
                            map.remove(h);
                        }
                    }
                    if let Some(sd) = stage_dir {
                        crate::hub::cleanup_meta_stage_dir(&sd);
                    }
                });
            }
        }
        let mut args = args_init;
        let dir = crate::common::resolve_optional_dir(save_path, &self.cfg.save_path);
        let stage_dir = dir.as_deref().and_then(|d| crate::hub::make_meta_stage_dir(d, "tr"));
        if let Some(ref sd) = stage_dir {
            args.insert("download-dir".into(), json!(sd.to_string_lossy()));
        } else if let Some(ref d) = dir {
            args.insert("download-dir".into(), json!(d));
        }
        let mut guard = TrInspectGuard {
            engine: self.clone(),
            hash: None,
            stage_dir: stage_dir.clone(),
            armed: true,
        };
        let res = self.rpc("torrent-add", Value::Object(args)).await?;
        let is_duplicate = res["torrent-duplicate"]["hashString"].as_str().is_some();
        let hash = res["torrent-added"]["hashString"]
            .as_str()
            .or_else(|| res["torrent-duplicate"]["hashString"].as_str())
            .ok_or_else(|| AppError::Internal(missing_hash_err.into()))?
            .to_string();
        if is_duplicate {
            guard.armed = false;
            if let Some(ref sd) = stage_dir {
                crate::hub::cleanup_meta_stage_dir(sd);
            }
            return Err(AppError::BadRequest("该任务已存在于 Transmission 下载列表中".into()));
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
        self.attach_trackers_if_enabled(json!(&hash)).await;

        let map_files = |files: &[Value]| -> Vec<InspectFile> {
            files
                .iter()
                .enumerate()
                .map(|(i, f)| {
                    InspectFile::new(
                        i,
                        f["name"].as_str().unwrap_or("file").into(),
                        f["length"].as_u64().unwrap_or(0),
                    )
                })
                .collect()
        };

        if paused_after_add {
            let info = self
                .rpc("torrent-get", json!({ "ids": [&hash], "fields": ["name", "files"] }))
                .await?;
            let t = info["torrents"]
                .as_array()
                .and_then(|a| a.first())
                .ok_or_else(|| AppError::NotFound("未找到种子信息".into()))?;
            let title = t["name"].as_str().unwrap_or(&hash).to_string();
            let raw = map_files(t["files"].as_array().map(Vec::as_slice).unwrap_or(&[]));
            guard.armed = false;
            return Ok((hash, title, raw));
        }

        for _ in 0..60 {
            let info = self
                .rpc(
                    "torrent-get",
                    json!({
                        "ids": [&hash],
                        "fields": ["name", "files", "metadataPercentComplete"]
                    }),
                )
                .await?;
            if let Some(t) = info["torrents"].as_array().and_then(|a| a.first())
                && let Some(files) = t["files"].as_array()
                && !files.is_empty()
            {
                let _ = self.rpc("torrent-stop", json!({ "ids": [&hash] })).await;
                let title = t["name"].as_str().unwrap_or(&hash).to_string();
                let raw = map_files(files);
                guard.armed = false;
                return Ok((hash, title, raw));
            }
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        }
        Err(AppError::BadRequest("Transmission 解析磁力元数据超时".into()))
    }

    pub async fn inspect_magnet(
        &self,
        magnet: &str,
        save_path: Option<&str>,
    ) -> Result<(String, String, Vec<InspectFile>), AppError> {
        let mut args = serde_json::Map::new();
        args.insert("filename".into(), json!(magnet.trim()));
        args.insert("paused".into(), json!(false));
        self.inspect_torrent_or_magnet(args, false, save_path, "Transmission 未返回任务哈希")
            .await
    }

    pub async fn inspect_torrent_bytes(
        &self,
        bytes: &[u8],
        save_path: Option<&str>,
    ) -> Result<(String, String, Vec<InspectFile>), AppError> {
        let b64 = base64::engine::general_purpose::STANDARD.encode(bytes);
        let mut args = serde_json::Map::new();
        args.insert("metainfo".into(), json!(b64));
        args.insert("paused".into(), json!(true));
        self.inspect_torrent_or_magnet(args, true, save_path, "Transmission 未返回种子哈希")
            .await
    }

    #[expect(clippy::too_many_arguments)]
    pub async fn commit_selected(
        &self,
        hash: &str,
        selected: &[usize],
        all_indices: &[usize],
        save_path: Option<&str>,
        target_title: Option<&str>,
        conflict_isolate: bool,
        renames: &[crate::hub::FileRenameItem],
    ) -> Result<(), AppError> {
        let _ = self.rpc("torrent-stop", json!({ "ids": [hash] })).await;
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        let iso_sub = self
            .rename_root_if_needed(hash, target_title, conflict_isolate, renames)
            .await;

        let engine_all_indices: Vec<usize> = self
            .rpc("torrent-get", json!({ "ids": [hash], "fields": ["files"] }))
            .await
            .ok()
            .and_then(|info| {
                info["torrents"]
                    .as_array()
                    .and_then(|a| a.first())
                    .and_then(|t| t["files"].as_array())
                    .map(|arr| (0..arr.len()).collect())
            })
            .filter(|v: &Vec<usize>| !v.is_empty())
            .unwrap_or_else(|| all_indices.to_vec());
        let sel: std::collections::HashSet<usize> = selected.iter().copied().collect();
        let unwanted: Vec<usize> = engine_all_indices
            .iter()
            .copied()
            .filter(|i| !sel.contains(i))
            .collect();
        let mut set_args = serde_json::Map::new();
        set_args.insert("ids".into(), json!([hash]));
        if !selected.is_empty() {
            set_args.insert("files-wanted".into(), json!(selected));
        }
        if !unwanted.is_empty() {
            set_args.insert("files-unwanted".into(), json!(unwanted));
        }
        if !selected.is_empty() || !unwanted.is_empty() {
            self.rpc("torrent-set", Value::Object(set_args)).await?;
        }
        let final_dir = save_path
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                let d = self.cfg.save_path.trim();
                if d.is_empty() { None } else { Some(d) }
            });
        let stage_dir = self.inspected_stage_dirs.lock().ok().and_then(|mut m| m.remove(hash));
        if let Some(dir) = final_dir {
            let dest_dir = if let Some(ref sub) = iso_sub {
                let p = std::path::Path::new(dir).join(sub);
                let _ = tokio::fs::create_dir_all(&p).await;
                p.to_string_lossy().into_owned()
            } else {
                dir.to_string()
            };
            self.relocate_from_stage_and_start(hash, stage_dir.as_deref(), &dest_dir)
                .await?;
        } else {
            self.start_torrent_now(json!([hash])).await?;
            if let Some(ref sd) = stage_dir {
                crate::hub::cleanup_meta_stage_dir(sd);
            }
        }
        Ok(())
    }

    async fn snapshot_delete_targets(
        &self,
        ids: &[String],
        delete_files: bool,
    ) -> (Vec<std::path::PathBuf>, Vec<std::path::PathBuf>) {
        let mut targets: Vec<std::path::PathBuf> = Vec::new();
        let mut roots: Vec<std::path::PathBuf> = Vec::new();
        if !self.cfg.save_path.trim().is_empty() {
            roots.push(std::path::PathBuf::from(self.cfg.save_path.trim()));
        }
        if let Ok(mut map) = self.inspected_stage_dirs.lock() {
            for h in ids {
                if let Some(sd) = map.remove(h) {
                    if let Some(meta_p) = sd.parent()
                        && let Some(base_p) = meta_p.parent()
                    {
                        roots.push(base_p.to_path_buf());
                    }
                    targets.push(sd);
                }
            }
        }
        if delete_files
            && let Ok(info) = self
                .rpc(
                    "torrent-get",
                    json!({ "ids": ids, "fields": ["downloadDir", "name", "files"] }),
                )
                .await
            && let Some(torrents) = info["torrents"].as_array()
        {
            for t in torrents {
                let Some(dd) = t["downloadDir"].as_str().map(str::trim).filter(|s| !s.is_empty()) else {
                    continue;
                };
                let dd_path = std::path::PathBuf::from(dd);
                if let Some(parent) = dd_path.parent()
                    && parent.file_name().and_then(|n| n.to_str()) == Some(".korafs-meta")
                {
                    if let Some(base_p) = parent.parent() {
                        roots.push(base_p.to_path_buf());
                    }
                    targets.push(dd_path.clone());
                } else {
                    roots.push(dd_path.clone());
                }
                // 仅按实际落盘 files[*].name 的单个文件路径构建删除目标，避免误删共享顶层目录中的其他任务文件
                if let Some(files) = t["files"].as_array() {
                    for f in files {
                        if let Some(fname) = f["name"].as_str().map(str::trim).filter(|s| !s.is_empty()) {
                            let rel = fname.trim_start_matches('/');
                            targets.push(dd_path.join(rel));
                        }
                    }
                }
            }
        }
        (targets, roots)
    }

    async fn exec_action(&self, ids: Value, act: &str, delete_files: bool) -> Result<(), AppError> {
        match act {
            "pause" => {
                self.rpc("torrent-stop", json!({ "ids": ids })).await?;
            }
            "resume" => {
                self.start_torrent_now(ids).await?;
            }
            "retry" => {
                let _ = self.rpc("torrent-verify", json!({ "ids": ids.clone() })).await;
                self.start_torrent_now(ids).await?;
            }
            "delete" => {
                self.rpc(
                    "torrent-remove",
                    json!({ "ids": ids, "delete-local-data": delete_files }),
                )
                .await?;
            }
            _ => return Err(AppError::BadRequest("未知操作".into())),
        }
        Ok(())
    }

    pub async fn action_with_opts(
        &self,
        id: &str,
        act: &str,
        delete_files: bool,
    ) -> Result<(), AppError> {
        let (targets, roots) = if act == "delete" {
            self.snapshot_delete_targets(&[id.to_string()], delete_files).await
        } else {
            (Vec::new(), Vec::new())
        };
        self.exec_action(json!([id]), act, delete_files).await?;
        if act == "delete" {
            self.prune_seen_maps(&[id.to_string()]);
            if !targets.is_empty() {
                crate::hub::spawn_zero_residue_cleanup(targets, roots);
            }
        }
        Ok(())
    }

    fn prune_seen_maps(&self, ids: &[String]) {
        if let Ok(mut map) = self.seen_complete_map.lock() {
            for h in ids {
                map.remove(h);
            }
        }
        if let Ok(mut map) = self.file_seen_complete_map.lock() {
            map.retain(|k, _| !ids.iter().any(|h| k.starts_with(h) && k.as_bytes().get(h.len()) == Some(&b':')));
        }
    }

    pub async fn batch_action(
        &self,
        ids: &[String],
        act: &str,
        delete_files: bool,
    ) -> (usize, usize) {
        if ids.is_empty() {
            return (0, 0);
        }
        let (targets, roots) = if act == "delete" {
            self.snapshot_delete_targets(ids, delete_files).await
        } else {
            (Vec::new(), Vec::new())
        };
        if self.exec_action(json!(ids), act, delete_files).await.is_ok() {
            if act == "delete" {
                self.prune_seen_maps(ids);
                if !targets.is_empty() {
                    crate::hub::spawn_zero_residue_cleanup(targets, roots);
                }
            }
            (ids.len(), 0)
        } else {
            (0, ids.len())
        }
    }

    pub async fn list_files(&self, hash: &str) -> Result<Vec<TaskFileEntry>, AppError> {
        let info = self
            .rpc(
                "torrent-get",
                json!({
                    "ids": [hash],
                    "fields": ["downloadDir", "rateDownload", "files", "fileStats", "availability", "pieceSize", "doneDate"]
                }),
            )
            .await?;
        let t = info["torrents"]
            .as_array()
            .and_then(|a| a.first())
            .ok_or_else(|| AppError::NotFound("未找到 Transmission 任务".into()))?;
        let save_dir = t["downloadDir"].as_str().unwrap_or(&self.cfg.save_path);
        let task_speed = t["rateDownload"].as_u64().unwrap_or(0);
        let piece_size = t["pieceSize"].as_u64().unwrap_or(0);
        let done_date_ms = t["doneDate"].as_i64().filter(|&d| d > 0).map(|d| d.saturating_mul(1000));
        let avail_pieces: Vec<i64> = t["availability"]
            .as_array()
            .map(|a| a.iter().filter_map(|v| v.as_i64()).collect())
            .unwrap_or_default();
        let files = t["files"].as_array().cloned().unwrap_or_default();
        let stats = t["fileStats"].as_array().cloned().unwrap_or_default();

        let raw: Vec<InspectFile> = files
            .iter()
            .enumerate()
            .map(|(i, f)| {
                InspectFile::new(
                    i,
                    f["name"].as_str().unwrap_or("file").into(),
                    f["length"].as_u64().unwrap_or(0),
                )
            })
            .collect();
        let classified = crate::filter::classify_and_filter(raw);

        let mut rem_weights: Vec<u64> = Vec::with_capacity(classified.len());
        let mut total_rem: u128 = 0;
        for (i, f) in classified.iter().enumerate() {
            let wanted = stats
                .get(i)
                .and_then(|s| s["wanted"].as_bool())
                .unwrap_or(true);
            let done = files
                .get(i)
                .and_then(|v| v["bytesCompleted"].as_u64())
                .unwrap_or(0);
            let rem = if wanted && f.size > done {
                f.size - done
            } else {
                0
            };
            rem_weights.push(rem);
            total_rem += rem as u128;
        }

        let now_ms = chrono::Utc::now().timestamp_millis();
        let mut byte_offset: u64 = 0;
        let mut out = Vec::with_capacity(classified.len());
        for (i, f) in classified.into_iter().enumerate() {
            let done = files
                .get(i)
                .and_then(|v| v["bytesCompleted"].as_u64())
                .unwrap_or(0);
            let prog = if f.size > 0 {
                (done as f64 / f.size as f64) * 100.0
            } else {
                0.0
            };
            let file_avail_complete = if f.size > 0 && piece_size > 0 && !avail_pieces.is_empty() {
                let start_p = (byte_offset / piece_size) as usize;
                let end_p = (byte_offset.saturating_add(f.size.saturating_sub(1)) / piece_size) as usize;
                start_p <= end_p
                    && end_p < avail_pieces.len()
                    && avail_pieces[start_p..=end_p].iter().all(|&c| c != 0)
            } else {
                false
            };
            byte_offset = byte_offset.saturating_add(f.size);
            let key = format!("{}:{}", hash, f.index);
            let seen_complete = if prog >= 99.9 || file_avail_complete {
                let ts = if prog >= 99.9 {
                    done_date_ms.unwrap_or(now_ms)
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
                Some(std::path::Path::new(save_dir).join(&f.name))
            } else {
                None
            };
            out.push(TaskFileEntry {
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
            });
        }
        Ok(out)
    }
}

#[expect(clippy::too_many_arguments)]
pub(crate) fn map_tr_status(
    raw_status: i64,
    err_code: i64,
    meta_pct: f64,
    pct_done: f64,
    recheck_prog: f64,
    total: u64,
    left: u64,
    is_finished: bool,
) -> (&'static str, f64) {
    // Transmission: 1=tracker warning, 2=tracker error (non-fatal with DHT/PEX/WebSeed), 3=local fatal error
    let is_done_bytes = total > 0 && left == 0 && pct_done >= 0.9999 && meta_pct >= 1.0;
    if err_code >= 3 {
        ("error", (pct_done * 100.0).clamp(0.0, 99.9))
    } else if meta_pct < 1.0 && raw_status != 0 {
        ("metadata", (meta_pct * 100.0).clamp(0.0, 99.9))
    } else {
        match raw_status {
            0 => {
                if is_finished || is_done_bytes {
                    ("completed", 100.0)
                } else {
                    ("paused", (pct_done * 100.0).clamp(0.0, 99.9))
                }
            }
            1 => ("checking", (pct_done * 100.0).clamp(0.0, 99.9)),
            2 => ("checking", (recheck_prog * 100.0).clamp(0.0, 99.9)),
            3 => ("queued", (pct_done * 100.0).clamp(0.0, 99.9)),
            4 => {
                if is_done_bytes {
                    ("completed", 100.0)
                } else {
                    ("downloading", (pct_done * 100.0).clamp(0.0, 99.9))
                }
            }
            5 | 6 => ("seeding", 100.0),
            _ => ("paused", (pct_done * 100.0).clamp(0.0, 99.9)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::map_tr_status;

    #[test]
    fn maps_transmission_status_and_errors() {
        assert_eq!(map_tr_status(0, 0, 1.0, 1.0, 0.0, 100, 0, true), ("completed", 100.0));
        assert_eq!(map_tr_status(0, 0, 1.0, 0.4, 0.0, 100, 60, false), ("paused", 40.0));
        assert_eq!(map_tr_status(1, 0, 1.0, 0.3, 0.0, 100, 70, false), ("checking", 30.0));
        assert_eq!(map_tr_status(2, 0, 1.0, 0.1, 0.72, 100, 90, false), ("checking", 72.0));
        assert_eq!(map_tr_status(3, 0, 1.0, 0.0, 0.0, 100, 100, false), ("queued", 0.0));
        assert_eq!(map_tr_status(4, 2, 1.0, 0.5, 0.0, 100, 50, false), ("downloading", 50.0));
        assert_eq!(map_tr_status(4, 3, 1.0, 0.5, 0.0, 100, 50, false), ("error", 50.0));
        assert_eq!(map_tr_status(4, 0, 0.2, 0.0, 0.0, 0, 0, false), ("metadata", 20.0));
        assert_eq!(map_tr_status(4, 0, 1.0, 0.99987, 0.0, 1000, 10, false), ("downloading", 99.9));
        assert_eq!(map_tr_status(6, 0, 1.0, 1.0, 0.0, 100, 0, false), ("seeding", 100.0));
    }
}
