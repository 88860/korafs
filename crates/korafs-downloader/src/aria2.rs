use crate::model::DownloadTask;
use korafs_core::config::Aria2Config;
use korafs_core::error::AppError;
use base64::Engine as _;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{
    atomic::{AtomicI64, Ordering},
    Arc, Mutex,
};

type InspectedTorrentCache = Arc<Mutex<HashMap<String, (String, Option<PathBuf>)>>>;

#[derive(Clone)]
pub struct Aria2Engine {
    cfg: Aria2Config,
    client: reqwest::Client,
    created_at_map: Arc<Mutex<HashMap<String, i64>>>,
    seen_complete_map: Arc<Mutex<HashMap<String, i64>>>,
    file_seen_complete_map: Arc<Mutex<HashMap<(String, usize), i64>>>,
    inspected_torrents: InspectedTorrentCache,
    last_ts: Arc<AtomicI64>,
}

impl Aria2Engine {
    pub fn new(cfg: Aria2Config) -> Self {
        let client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(30))
            .build()
            .unwrap_or_default();
        Self {
            cfg,
            client,
            created_at_map: Arc::new(Mutex::new(HashMap::new())),
            seen_complete_map: Arc::new(Mutex::new(HashMap::new())),
            file_seen_complete_map: Arc::new(Mutex::new(HashMap::new())),
            inspected_torrents: Arc::new(Mutex::new(HashMap::new())),
            last_ts: Arc::new(AtomicI64::new(0)),
        }
    }

    fn read_saved_torrent_b64(stage_dir: &std::path::Path, info_hash: Option<&str>) -> Option<String> {
        if let Some(h) = info_hash.filter(|s| !s.is_empty()) {
            for candidate in [format!("{}.torrent", h.to_ascii_lowercase()), format!("{}.torrent", h.to_ascii_uppercase())] {
                let p = stage_dir.join(candidate);
                if let Ok(bytes) = std::fs::read(&p)
                    && !bytes.is_empty()
                {
                    return Some(base64::engine::general_purpose::STANDARD.encode(bytes));
                }
            }
        }
        if let Ok(rd) = std::fs::read_dir(stage_dir) {
            for entry in rd.flatten() {
                let path = entry.path();
                if path.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("torrent"))
                    && let Ok(bytes) = std::fs::read(&path)
                    && !bytes.is_empty()
                {
                    return Some(base64::engine::general_purpose::STANDARD.encode(bytes));
                }
            }
        }
        None
    }

    pub(crate) fn build_index_outs(
        files: &[(usize, String)],
        target_title: Option<&str>,
        conflict_isolate: bool,
        renames: &[crate::hub::FileRenameItem],
    ) -> Vec<String> {
        if files.is_empty() {
            return Vec::new();
        }
        let rename_map: HashMap<usize, String> = renames
            .iter()
            .filter_map(|r| {
                let clean = crate::hub::sanitize_rel_path(&r.new_path)?;
                if clean == r.old_path {
                    return None;
                }
                Some((r.index, clean))
            })
            .collect();

        let is_single_file = files.len() == 1 && !files[0].1.contains('/');
        let common_root: Option<String> = if is_single_file {
            None
        } else {
            let first_seg = files[0].1.split('/').next().unwrap_or("").to_string();
            if !first_seg.is_empty()
                && files
                    .iter()
                    .all(|(_, p)| p.starts_with(&format!("{first_seg}/")))
            {
                Some(first_seg)
            } else {
                None
            }
        };

        let clean_title = target_title.and_then(crate::hub::sanitize_single_segment);
        let desired_root: Option<String> = if is_single_file {
            let orig_file = &files[0].1;
            let base = clean_title.clone().unwrap_or_else(|| orig_file.clone());
            let final_name = if conflict_isolate {
                crate::hub::append_engine_suffix_for_file(&base, "aria2")
            } else {
                base
            };
            if final_name != *orig_file {
                Some(final_name)
            } else {
                None
            }
        } else {
            let orig_dir = common_root.as_deref().unwrap_or("");
            let base = clean_title
                .clone()
                .filter(|s| !s.is_empty())
                .or_else(|| if !orig_dir.is_empty() { Some(orig_dir.to_string()) } else { None });
            let final_dir = match (base, conflict_isolate) {
                (Some(b), true) => Some(crate::hub::append_engine_suffix_for_dir(&b, "aria2")),
                (Some(b), false) => Some(b),
                (None, true) => Some("download-aria2".to_string()),
                (None, false) => None,
            };
            match final_dir {
                Some(fd) if fd != orig_dir => Some(fd),
                _ => None,
            }
        };

        let mut outs = Vec::new();
        for (idx, orig_rel) in files {
            let mut cur = rename_map.get(idx).cloned().unwrap_or_else(|| orig_rel.clone());
            if let Some(ref dr) = desired_root {
                if is_single_file {
                    if !rename_map.contains_key(idx) {
                        cur = dr.clone();
                    } else if conflict_isolate {
                        cur = crate::hub::append_engine_suffix_for_file(&cur, "aria2");
                    }
                } else if let Some(ref cr) = common_root {
                    let prefix = format!("{cr}/");
                    if let Some(rest) = cur.strip_prefix(&prefix) {
                        cur = format!("{dr}/{rest}");
                    } else if !cur.starts_with(&format!("{dr}/")) {
                        cur = format!("{dr}/{cur}");
                    }
                } else if !cur.starts_with(&format!("{dr}/")) {
                    cur = format!("{dr}/{cur}");
                }
            }
            if cur != *orig_rel || desired_root.is_some() {
                outs.push(format!("{idx}={cur}"));
            }
        }
        outs
    }

    fn resolve_seen_complete(&self, gid: &str, v: &Value, is_seeder: bool, status: &str) -> Option<i64> {
        let num_seeders = v["numSeeders"].as_str().and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
        let now_ms = chrono::Utc::now().timestamp_millis();
        if num_seeders > 0 || is_seeder {
            if let Ok(mut map) = self.seen_complete_map.lock() {
                if map.len() > 4096 {
                    map.clear();
                }
                map.insert(gid.to_string(), now_ms);
            }
            return Some(now_ms);
        }
        if let Ok(map) = self.seen_complete_map.lock()
            && let Some(&ts) = map.get(gid)
        {
            return Some(ts);
        }
        if status == "completed" {
            let file_mtime = v["files"][0]["path"]
                .as_str()
                .filter(|p| !p.is_empty() && !p.starts_with("[METADATA]"))
                .and_then(|p| std::fs::metadata(p).ok())
                .and_then(|m| m.modified().ok())
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_millis() as i64);
            let ts = file_mtime.unwrap_or(now_ms);
            if let Ok(mut map) = self.seen_complete_map.lock() {
                if map.len() > 4096 {
                    map.clear();
                }
                map.insert(gid.to_string(), ts);
            }
            return Some(ts);
        }
        None
    }

    fn next_created_ts(&self) -> i64 {
        let now = chrono::Utc::now().timestamp_millis();
        loop {
            let prev = self.last_ts.load(Ordering::SeqCst);
            let next = now.max(prev + 1);
            if self.last_ts.compare_exchange(prev, next, Ordering::SeqCst, Ordering::SeqCst).is_ok() {
                return next;
            }
        }
    }

    fn record_created(&self, gid: &str) -> i64 {
        let ts = self.next_created_ts();
        if !gid.is_empty()
            && let Ok(mut map) = self.created_at_map.lock()
        {
            if map.len() > 4096 {
                map.clear();
            }
            map.insert(gid.to_string(), ts);
        }
        ts
    }

    fn resolve_created_at(&self, v: &Value, gid: &str, fallback_order: i64) -> i64 {
        if let Ok(map) = self.created_at_map.lock() {
            if let Some(&ts) = map.get(gid) {
                return ts;
            }
            if let Some(parent_gid) = v["following"].as_str()
                && let Some(&pts) = map.get(parent_gid)
            {
                drop(map);
                let ts = pts + 1;
                if let Ok(mut m) = self.created_at_map.lock() {
                    m.insert(gid.to_string(), ts);
                }
                return ts;
            }
        }
        // 对于服务启动前已存在的任务，优先读取磁盘文件修改时间，否则按队列顺序赋予稳定基准时间戳
        let disk_ts = v["files"][0]["path"]
            .as_str()
            .filter(|s| !s.is_empty())
            .and_then(|p| std::fs::metadata(p).ok())
            .and_then(|m| m.modified().ok().or_else(|| m.created().ok()))
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_millis() as i64)
            .unwrap_or(fallback_order);
        if !gid.is_empty()
            && let Ok(mut map) = self.created_at_map.lock()
        {
            map.insert(gid.to_string(), disk_ts);
        }
        disk_ts
    }

    async fn rpc(&self, method: &str, mut params: Vec<Value>) -> Result<Value, AppError> {
        if !self.cfg.secret.is_empty() {
            params.insert(0, json!(format!("token:{}", self.cfg.secret)));
        }
        let body = json!({ "jsonrpc": "2.0", "id": "korafs", "method": method, "params": params });
        let resp: Value = self.client.post(&self.cfg.rpc_url).json(&body).send().await
            .map_err(|e| AppError::BadRequest(format!("aria2 服务未连接或超时: {e}")))?
            .json().await.map_err(|e| AppError::BadRequest(format!("aria2 响应解析失败: {e}")))?;
        if let Some(err) = resp.get("error") {
            let msg = err["message"].as_str().unwrap_or("aria2 RPC 请求失败");
            return Err(AppError::BadRequest(format!("aria2 错误: {msg}")));
        }
        Ok(resp["result"].clone())
    }

    fn map_item(&self, v: &Value, fallback_order: i64) -> DownloadTask {
        let total = v["totalLength"].as_str().and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
        let completed = v["completedLength"].as_str().and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
        let progress = if total > 0 { (completed as f64 / total as f64) * 100.0 } else { 0.0 };
        let raw_path = v["files"][0]["path"].as_str().unwrap_or("");
        let has_bt_info = v["bittorrent"]["info"].is_object();
        let has_info_hash = v["infoHash"].as_str().is_some_and(|h| !h.is_empty());
        let is_meta = raw_path.starts_with("[METADATA]") || (has_info_hash && !has_bt_info);
        let dir_str = v["dir"].as_str().unwrap_or("").trim_end_matches('/');
        let disk_top = if !is_meta && !raw_path.is_empty() && !dir_str.is_empty() {
            raw_path
                .strip_prefix(dir_str)
                .map(|s| s.trim_start_matches('/'))
                .and_then(|rel| rel.split('/').next())
                .filter(|s| !s.is_empty())
        } else {
            None
        };
        let bt_info_name = v["bittorrent"]["info"]["name"].as_str().filter(|s| !s.is_empty());
        let name = match (disk_top, bt_info_name) {
            (Some(dt), Some(bn)) if dt != bn => dt,
            (_, Some(bn)) => bn,
            (Some(dt), None) => dt,
            _ => v["files"][0]["path"]
                .as_str()
                .and_then(|p| p.rsplit('/').next())
                .filter(|s| !s.is_empty())
                .or_else(|| v["files"][0]["uris"][0]["uri"].as_str().and_then(|u| u.rsplit('/').next()).filter(|s| !s.is_empty()))
                .unwrap_or("aria2-task"),
        }.to_string();
        let is_seeder = v["seeder"].as_str().is_some_and(|s| s.eq_ignore_ascii_case("true"))
            || v["seeder"].as_bool().unwrap_or(false);
        let is_done_bytes = total > 0 && completed >= total && !is_meta;
        let status = match v["status"].as_str().unwrap_or("") {
            "active" if is_meta => "metadata",
            "waiting" if is_meta => "metadata",
            "active" if is_seeder => "seeding",
            "active" if is_done_bytes => "completed",
            "active" => "downloading",
            "paused" | "waiting" if is_done_bytes => "completed",
            "paused" | "waiting" => "paused",
            "complete" => "completed",
            _ => "error",
        };
        let has_video = v["files"]
            .as_array()
            .map(|arr| {
                arr.iter()
                    .any(|f| f["path"].as_str().is_some_and(crate::model::is_video_filename))
            })
            .unwrap_or(false)
            || crate::model::is_video_filename(&name);
        let gid = v["gid"].as_str().unwrap_or("");
        let created_at = self.resolve_created_at(v, gid, fallback_order);
        let seen_complete = self.resolve_seen_complete(gid, v, is_seeder, status);
        let error_message = if status == "error" {
            v["errorMessage"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from)
        } else {
            None
        };
        DownloadTask {
            id: gid.into(),
            engine: "aria2".into(),
            name,
            status: status.into(),
            progress,
            total_size: total,
            completed_size: completed,
            dl_speed: v["downloadSpeed"].as_str().and_then(|s| s.parse().ok()).unwrap_or(0),
            ul_speed: v["uploadSpeed"].as_str().and_then(|s| s.parse().ok()).unwrap_or(0),
            save_path: v["dir"].as_str().unwrap_or("").into(),
            has_video,
            created_at,
            seen_complete,
            error_message,
            info_hash: v["infoHash"].as_str().filter(|s| !s.is_empty()).map(|s| s.to_ascii_lowercase()),
        }
    }

    pub async fn list(&self) -> Result<Vec<DownloadTask>, AppError> {
        let mut all = Vec::new();
        let mut seen = std::collections::HashSet::new();
        let mut fallback_seq: i64 = 1;
        let mut push_unique = |arr: &[Value]| {
            for v in arr {
                if v["status"].as_str() == Some("removed") {
                    continue;
                }
                // 元数据任务已完成并自动生成正式磁力任务（followedBy 非空）时，隐藏旧的 [METADATA] 占位项
                let is_followed_meta = v["followedBy"].as_array().is_some_and(|a| !a.is_empty())
                    && (v["files"][0]["path"].as_str().unwrap_or("").starts_with("[METADATA]")
                        || (v["infoHash"].as_str().is_some_and(|h| !h.is_empty()) && !v["bittorrent"]["info"].is_object()));
                if is_followed_meta {
                    continue;
                }
                let item = self.map_item(v, fallback_seq);
                fallback_seq += 1;
                if !item.id.is_empty() && seen.insert(item.id.clone()) {
                    all.push(item);
                }
            }
        };
        if let Ok(Value::Array(arr)) = self.rpc("aria2.tellActive", vec![]).await {
            push_unique(&arr);
        }
        for method in ["aria2.tellWaiting", "aria2.tellStopped"] {
            let mut offset = 0usize;
            const PAGE: usize = 1000;
            const MAX_ITEMS: usize = 5000;
            while offset < MAX_ITEMS {
                match self.rpc(method, vec![json!(offset), json!(PAGE)]).await {
                    Ok(Value::Array(arr)) if !arr.is_empty() => {
                        let got = arr.len();
                        push_unique(&arr);
                        if got < PAGE {
                            break;
                        }
                        offset += got;
                    }
                    _ => break,
                }
            }
        }
        Ok(all)
    }

    /// 立即通过 JSON-RPC 同步默认保存目录与元数据策略（无需重启 aria2）
    pub async fn sync_save_path(&self) {
        let save_dir = self.cfg.save_path.trim();
        if save_dir.is_empty() {
            return;
        }
        let _ = self
            .rpc(
                "aria2.changeGlobalOption",
                vec![json!({
                    "dir": save_dir,
                    "bt-save-metadata": "true",
                    "rpc-save-upload-metadata": "true",
                    "bt-remove-unselected-file": "true",
                    "seed-time": "0",
                })],
            )
            .await;
    }

    pub async fn test_connection(&self) -> Result<String, String> {
        let res = self.rpc("aria2.getVersion", vec![]).await.map_err(|e| e.to_string())?;
        let ver = res["version"].as_str().unwrap_or("unknown");
        Ok(format!("aria2 v{ver}"))
    }

    /// 主动将当前任务列表刷写到 aria2.session，防止断电或进程异常退出丢失任务
    pub async fn save_session(&self) {
        let _ = self.rpc("aria2.saveSession", vec![]).await;
    }

    /// 每次添加新任务前实时拉取最新 trackers 并同步到 aria2 全局 bt-tracker，同时返回逗号分隔串供单任务直传
    pub async fn sync_trackers(&self) -> Option<String> {
        let trackers = if self.cfg.auto_trackers { crate::trackers::fetch_latest_trackers_fast().await } else { Vec::new() };
        if trackers.is_empty() {
            return None;
        }
        let joined = crate::trackers::join_for_aria2(&trackers);
        let me = self.clone();
        let bg = joined.clone();
        tokio::spawn(async move {
            let _ = me
                .rpc("aria2.changeGlobalOption", vec![json!({ "bt-tracker": bg })])
                .await;
        });
        Some(joined)
    }

    fn apply_http_safe_opts(opts: &mut serde_json::Map<String, Value>) {
        // 使用通用浏览器 User-Agent 与合理重试/连接策略，大幅减少批量 HTTP 下载遭遇源站 403/429/瞬断报错
        opts.insert(
            "user-agent".into(),
            json!("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36"),
        );
        opts.insert("max-tries".into(), json!("5"));
        opts.insert("retry-wait".into(), json!("3"));
        opts.insert("connect-timeout".into(), json!("20"));
        opts.insert("timeout".into(), json!("30"));
        opts.insert("max-connection-per-server".into(), json!("4"));
        opts.insert("split".into(), json!("4"));
        opts.insert("auto-file-renaming".into(), json!("true"));
        opts.insert("allow-overwrite".into(), json!("false"));
    }

    fn is_bt_uri(uri: &str) -> bool {
        let low = uri.trim().to_ascii_lowercase();
        low.starts_with("magnet:") || low.ends_with(".torrent")
    }

    pub async fn add(&self, uri: &str, save_path: Option<&str>, out: Option<&str>) -> Result<(), AppError> {
        let is_bt = Self::is_bt_uri(uri);
        let tracker_str = if is_bt { self.sync_trackers().await } else { None };
        let mut opts = serde_json::Map::new();
        let dir = save_path
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                let def = self.cfg.save_path.trim();
                if def.is_empty() { None } else { Some(def) }
            });
        let clean_out = out.map(str::trim).filter(|s| !s.is_empty());
        if is_bt {
            if let (Some(base_dir), Some(_)) = (dir, clean_out) {
                // 跨引擎冲突：先在隐藏暂存目录拉取磁力元数据并保存 .torrent，拿到真实文件列表后立即用 index-out 改名落盘到 base_dir
                let stage_dir = crate::hub::make_meta_stage_dir(base_dir, "a2");
                if let Some(ref sd) = stage_dir {
                    opts.insert("dir".into(), json!(sd.to_string_lossy()));
                } else {
                    opts.insert("dir".into(), json!(base_dir));
                }
                opts.insert("pause-metadata".into(), json!("true"));
                opts.insert("bt-save-metadata".into(), json!("true"));
                opts.insert("rpc-save-upload-metadata".into(), json!("true"));
                opts.insert("seed-time".into(), json!("0"));
                if let Some(ref tr) = tracker_str {
                    opts.insert("bt-tracker".into(), json!(tr));
                }
                let res = self.rpc("aria2.addUri", vec![json!([uri]), Value::Object(opts)]).await?;
                if let Some(meta_gid) = res.as_str() {
                    self.record_created(meta_gid);
                    if let Some(sd) = stage_dir {
                        let eng = self.clone();
                        let meta_gid_s = meta_gid.to_string();
                        let target_dir = base_dir.to_string();
                        let tr_clone = tracker_str.clone();
                        tokio::spawn(async move {
                            eng.finalize_isolated_magnet(&meta_gid_s, &sd, &target_dir, tr_clone.as_deref()).await;
                        });
                    }
                }
                return Ok(());
            }
            if let Some(d) = dir {
                opts.insert("dir".into(), json!(d));
            }
            opts.insert("bt-save-metadata".into(), json!("true"));
            opts.insert("rpc-save-upload-metadata".into(), json!("true"));
            opts.insert("seed-time".into(), json!("0"));
            if let Some(ref tr) = tracker_str {
                opts.insert("bt-tracker".into(), json!(tr));
            }
        } else {
            if let Some(d) = dir { opts.insert("dir".into(), json!(d)); }
            Self::apply_http_safe_opts(&mut opts);
            if let Some(name) = clean_out {
                opts.insert("out".into(), json!(name));
            }
        }
        let res = self.rpc("aria2.addUri", vec![json!([uri]), Value::Object(opts)]).await?;
        if let Some(gid) = res.as_str() {
            self.record_created(gid);
        }
        self.save_session().await;
        Ok(())
    }

    async fn finalize_isolated_magnet(
        &self,
        meta_gid: &str,
        stage_dir: &std::path::Path,
        target_dir: &str,
        tracker_str: Option<&str>,
    ) {
        for _ in 0..180 {
            if let Ok(st) = self.rpc("aria2.tellStatus", vec![json!(meta_gid)]).await {
                if let Some(gid2) = st["followedBy"].as_array().and_then(|a| a.first()).and_then(|v| v.as_str()) {
                    let _ = self.rpc("aria2.removeDownloadResult", vec![json!(meta_gid)]).await;
                    let st2 = self.rpc("aria2.tellStatus", vec![json!(gid2)]).await.unwrap_or(Value::Null);
                    let info_hash = st2["infoHash"].as_str();
                    let dir_prefix = st2["dir"].as_str().unwrap_or("").trim_end_matches('/');
                    let mut rel_files: Vec<(usize, String)> = Vec::new();
                    if let Ok(Value::Array(arr)) = self.rpc("aria2.getFiles", vec![json!(gid2)]).await {
                        for v in arr {
                            let idx = v["index"].as_str().and_then(|s| s.parse().ok()).unwrap_or(1);
                            let raw_path = v["path"].as_str().unwrap_or("");
                            let rel = if !dir_prefix.is_empty() {
                                raw_path.strip_prefix(dir_prefix).map(|s| s.trim_start_matches('/')).unwrap_or(raw_path)
                            } else {
                                raw_path
                            };
                            if !rel.is_empty() {
                                rel_files.push((idx, rel.to_string()));
                            }
                        }
                    }
                    if let Some(tb64) = Self::read_saved_torrent_b64(stage_dir, info_hash) {
                        let _ = self.rpc("aria2.forceRemove", vec![json!(gid2)]).await;
                        let _ = self.rpc("aria2.removeDownloadResult", vec![json!(gid2)]).await;
                        crate::hub::cleanup_meta_stage_dir(stage_dir);
                        let index_outs = Self::build_index_outs(&rel_files, None, true, &[]);
                        let mut opts = serde_json::Map::new();
                        opts.insert("dir".into(), json!(target_dir));
                        opts.insert("bt-save-metadata".into(), json!("true"));
                        opts.insert("rpc-save-upload-metadata".into(), json!("true"));
                        opts.insert("seed-time".into(), json!("0"));
                        if !index_outs.is_empty() {
                            opts.insert("index-out".into(), json!(index_outs));
                        }
                        if let Some(tr) = tracker_str {
                            opts.insert("bt-tracker".into(), json!(tr));
                        }
                        if let Ok(res) = self.rpc("aria2.addTorrent", vec![json!(tb64), json!([]), Value::Object(opts)]).await
                            && let Some(new_gid) = res.as_str()
                        {
                            self.record_created(new_gid);
                            self.save_session().await;
                        }
                        return;
                    }
                    // 兜底：若未能读到 .torrent，直接恢复
                    let _ = self.action(gid2, "resume").await;
                    return;
                }
                if matches!(st["status"].as_str(), Some("error") | Some("removed")) {
                    crate::hub::cleanup_meta_stage_dir(stage_dir);
                    return;
                }
            }
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        }
    }

    /// 通过 system.multicall 分批提交数百/数千条下载链接，大幅降低网络往返延迟
    pub async fn add_batch(&self, urls: &[String], save_path: Option<&str>) -> Result<(usize, usize), AppError> {
        let has_bt = urls.iter().any(|u| Self::is_bt_uri(u));
        let tracker_str = if has_bt { self.sync_trackers().await } else { None };
        let dir = save_path
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                let def = self.cfg.save_path.trim();
                if def.is_empty() { None } else { Some(def) }
            });
        let mut http_opts = serde_json::Map::new();
        if let Some(d) = dir {
            http_opts.insert("dir".into(), json!(d));
        }
        Self::apply_http_safe_opts(&mut http_opts);
        let http_opts_val = Value::Object(http_opts);

        let mut bt_opts = serde_json::Map::new();
        bt_opts.insert("bt-save-metadata".into(), json!("true"));
        bt_opts.insert("rpc-save-upload-metadata".into(), json!("true"));
        bt_opts.insert("seed-time".into(), json!("0"));
        if let Some(d) = dir {
            bt_opts.insert("dir".into(), json!(d));
        }
        if let Some(ref tr) = tracker_str {
            bt_opts.insert("bt-tracker".into(), json!(tr));
        }
        let bt_opts_val = Value::Object(bt_opts);

        let mut added = 0usize;
        let mut failed = 0usize;

        for chunk in urls.chunks(100) {
            let calls: Vec<Value> = chunk
                .iter()
                .map(|u| {
                    let chosen_opts = if Self::is_bt_uri(u) { bt_opts_val.clone() } else { http_opts_val.clone() };
                    let mut params = vec![json!([u]), chosen_opts];
                    if !self.cfg.secret.is_empty() {
                        params.insert(0, json!(format!("token:{}", self.cfg.secret)));
                    }
                    json!({ "methodName": "aria2.addUri", "params": params })
                })
                .collect();
            let body = json!({
                "jsonrpc": "2.0",
                "id": "korafs-batch",
                "method": "system.multicall",
                "params": [calls],
            });
            match self.client.post(&self.cfg.rpc_url).json(&body).send().await {
                Ok(resp) => match resp.json::<Value>().await {
                    Ok(val) => {
                        if let Some(results) = val["result"].as_array() {
                            for item in results {
                                if let Some(arr) = item.as_array() {
                                    if let Some(gid) = arr.first().and_then(|v| v.as_str()) {
                                        self.record_created(gid);
                                    }
                                    added += 1;
                                } else {
                                    failed += 1;
                                }
                            }
                        } else {
                            failed += chunk.len();
                        }
                    }
                    Err(_) => failed += chunk.len(),
                },
                Err(_) => failed += chunk.len(),
            }
        }
        Ok((added, failed))
    }

    pub async fn add_torrent_base64(&self, torrent_b64: &str, save_path: Option<&str>, conflict_subdir: Option<&str>) -> Result<(), AppError> {
        let tracker_str = self.sync_trackers().await;
        let mut opts = serde_json::Map::new();
        opts.insert("bt-save-metadata".into(), json!("true"));
        opts.insert("rpc-save-upload-metadata".into(), json!("true"));
        opts.insert("seed-time".into(), json!("0"));
        let dir = save_path
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                let def = self.cfg.save_path.trim();
                if def.is_empty() { None } else { Some(def) }
            });
        if let Some(d) = dir {
            opts.insert("dir".into(), json!(d));
        }
        if conflict_subdir.map(str::trim).is_some_and(|s| !s.is_empty())
            && let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(torrent_b64.trim())
            && let Ok(parsed) = crate::xunlei::parse_torrent_metadata(&bytes, "upload.torrent")
        {
            let rel_files: Vec<(usize, String)> = parsed
                .files
                .iter()
                .enumerate()
                .map(|(i, f)| (i + 1, f.name.clone()))
                .collect();
            let index_outs = Self::build_index_outs(&rel_files, None, true, &[]);
            if !index_outs.is_empty() {
                opts.insert("index-out".into(), json!(index_outs));
            }
        }
        if let Some(ref tr) = tracker_str {
            opts.insert("bt-tracker".into(), json!(tr));
        }
        let res = self.rpc("aria2.addTorrent", vec![json!(torrent_b64), json!([]), Value::Object(opts)])
            .await?;
        if let Some(gid) = res.as_str() {
            self.record_created(gid);
        }
        self.save_session().await;
        Ok(())
    }

    pub async fn inspect_torrent_base64(
        &self,
        torrent_b64: &str,
        filename: &str,
        save_path: Option<&str>,
    ) -> Result<(String, String, Vec<crate::model::InspectFile>), AppError> {
        let tracker_str = self.sync_trackers().await;
        let mut opts = serde_json::Map::new();
        opts.insert("pause".into(), json!("true"));
        opts.insert("bt-save-metadata".into(), json!("false"));
        opts.insert("rpc-save-upload-metadata".into(), json!("false"));
        if let Some(ref tr) = tracker_str {
            opts.insert("bt-tracker".into(), json!(tr));
        }
        let dir = save_path
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                let d = self.cfg.save_path.trim();
                if d.is_empty() { None } else { Some(d) }
            });
        let stage_dir = dir.and_then(|d| crate::hub::make_meta_stage_dir(d, "a2"));
        struct Aria2TorrentGuard {
            engine: Aria2Engine,
            gid: Option<String>,
            dir: Option<std::path::PathBuf>,
            armed: bool,
        }
        impl Drop for Aria2TorrentGuard {
            fn drop(&mut self) {
                if !self.armed {
                    return;
                }
                let engine = self.engine.clone();
                let gid = self.gid.clone();
                let dir = self.dir.clone();
                tokio::spawn(async move {
                    if let Some(ref g) = gid {
                        let _ = engine.rpc("aria2.forceRemove", vec![json!(g)]).await;
                        let _ = engine.rpc("aria2.removeDownloadResult", vec![json!(g)]).await;
                        if let Ok(mut map) = engine.inspected_torrents.lock() {
                            map.remove(g);
                        }
                    }
                    if let Some(ref sd) = dir {
                        crate::hub::cleanup_meta_stage_dir(sd);
                    }
                });
            }
        }
        let mut guard = Aria2TorrentGuard {
            engine: self.clone(),
            gid: None,
            dir: stage_dir.clone(),
            armed: true,
        };
        if let Some(ref sd) = stage_dir {
            opts.insert("dir".into(), json!(sd.to_string_lossy()));
        } else if let Some(d) = dir {
            opts.insert("dir".into(), json!(d));
        }
        let gid = self
            .rpc("aria2.addTorrent", vec![json!(torrent_b64), json!([]), Value::Object(opts)])
            .await?
            .as_str()
            .unwrap_or("")
            .to_string();
        if gid.is_empty() {
            return Err(AppError::BadRequest("aria2 无法解析该种子文件".into()));
        }
        guard.gid = Some(gid.clone());
        self.record_created(&gid);
        if let Ok(mut map) = self.inspected_torrents.lock() {
            if map.len() > 512 {
                map.clear();
            }
            map.insert(gid.clone(), (torrent_b64.to_string(), stage_dir.clone()));
        }
        let st = self.rpc("aria2.tellStatus", vec![json!(&gid)]).await.unwrap_or(Value::Null);
        let dir_prefix = st["dir"].as_str().unwrap_or("").trim_end_matches('/');
        let fallback_title = filename.trim_end_matches(".torrent");
        let title = st["bittorrent"]["info"]["name"]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or(if fallback_title.is_empty() { &gid } else { fallback_title })
            .to_string();
        if let Ok(Value::Array(arr)) = self.rpc("aria2.getFiles", vec![json!(&gid)]).await {
            let files = arr
                .iter()
                .map(|v| {
                    let raw_path = v["path"].as_str().unwrap_or("file");
                    let rel_name = if !dir_prefix.is_empty() {
                        raw_path.strip_prefix(dir_prefix).map(|s| s.trim_start_matches('/')).unwrap_or(raw_path)
                    } else {
                        raw_path
                    };
                    crate::model::InspectFile {
                        index: v["index"].as_str().and_then(|s| s.parse().ok()).unwrap_or(1),
                        name: rel_name.into(),
                        size: v["length"].as_str().and_then(|s| s.parse().ok()).unwrap_or(0),
                        category: "other".into(),
                        is_ad: false,
                        recommended: true,
                    }
                })
                .collect();
            guard.armed = false;
            return Ok((gid, title, files));
        }
        Err(AppError::BadRequest("未能读取 aria2 种子文件列表".into()))
    }

    pub async fn action(&self, gid: &str, act: &str) -> Result<(), AppError> {
        self.action_with_opts(gid, act, false).await
    }

    pub async fn action_with_opts(&self, gid: &str, act: &str, delete_files: bool) -> Result<(), AppError> {
        match act {
            "pause" => { if self.rpc("aria2.forcePause", vec![json!(gid)]).await.is_err() { let _ = self.rpc("aria2.pause", vec![json!(gid)]).await; } }
            "resume" => { self.rpc("aria2.unpause", vec![json!(gid)]).await?; }
            "retry" => {
                let st = self.rpc("aria2.tellStatus", vec![json!(gid)]).await?;
                let (uris, dir) = Self::extract_retry_spec(&st)
                    .ok_or_else(|| AppError::BadRequest("该任务缺少可重试的原始下载链接".into()))?;
                let is_bt = uris.iter().any(|u| Self::is_bt_uri(u));
                let tracker_str = if is_bt { self.sync_trackers().await } else { None };
                let mut opts = serde_json::Map::new();
                if let Some(d) = dir {
                    opts.insert("dir".into(), json!(d));
                }
                if is_bt {
                    opts.insert("bt-save-metadata".into(), json!("true"));
                    opts.insert("rpc-save-upload-metadata".into(), json!("true"));
                    opts.insert("seed-time".into(), json!("0"));
                    if let Some(ref tr) = tracker_str {
                        opts.insert("bt-tracker".into(), json!(tr));
                    }
                } else {
                    Self::apply_http_safe_opts(&mut opts);
                }
                let _ = self.rpc("aria2.forceRemove", vec![json!(gid)]).await;
                let _ = self.rpc("aria2.removeDownloadResult", vec![json!(gid)]).await;
                let res = self.rpc("aria2.addUri", vec![json!(uris), Value::Object(opts)]).await?;
                if let Some(new_gid) = res.as_str() {
                    self.record_created(new_gid);
                }
            }
            "delete" => {
                let mut targets: Vec<std::path::PathBuf> = Vec::new();
                let mut roots: Vec<std::path::PathBuf> = Vec::new();
                let mut all_gids: Vec<String> = vec![gid.to_string()];
                if !self.cfg.save_path.trim().is_empty() {
                    roots.push(std::path::PathBuf::from(self.cfg.save_path.trim()));
                }
                if let Some((_, Some(sd))) = self.inspected_torrents.lock().ok().and_then(|mut m| m.remove(gid)) {
                    if let Some(meta_p) = sd.parent()
                        && let Some(base_p) = meta_p.parent()
                    {
                        roots.push(base_p.to_path_buf());
                    }
                    targets.push(sd);
                }
                if delete_files
                    && let Ok(st) = self.rpc("aria2.tellStatus", vec![json!(gid)]).await
                {
                    Self::collect_delete_targets(&st, &mut targets, &mut roots, &mut all_gids);
                }
                // 使用单次 system.multicall 同时执行 forceRemove + removeDownloadResult（含 followedBy 子任务），既极速又防残留
                let mut calls = Vec::with_capacity(all_gids.len() * 2);
                for g in &all_gids {
                    calls.push(self.make_call("aria2.forceRemove", g));
                }
                for g in &all_gids {
                    calls.push(self.make_call("aria2.removeDownloadResult", g));
                }
                if self.multicall(calls).await.is_none() {
                    let _ = self.rpc("aria2.forceRemove", vec![json!(gid)]).await;
                    let _ = self.rpc("aria2.removeDownloadResult", vec![json!(gid)]).await;
                }
                if !targets.is_empty() {
                    crate::hub::spawn_zero_residue_cleanup(targets, roots);
                }
            }
            _ => return Err(AppError::BadRequest("未知操作".into())),
        }
        Ok(())
    }

    fn collect_delete_targets(
        st: &Value,
        targets: &mut Vec<std::path::PathBuf>,
        roots: &mut Vec<std::path::PathBuf>,
        extra_gids: &mut Vec<String>,
    ) {
        if let Some(arr) = st["followedBy"].as_array() {
            for v in arr {
                if let Some(fg) = v.as_str().map(str::trim).filter(|s| !s.is_empty())
                    && !extra_gids.iter().any(|x| x == fg)
                {
                    extra_gids.push(fg.to_string());
                }
            }
        }
        let dir_str = st["dir"].as_str().map(str::trim).filter(|s| !s.is_empty());
        let dir_path = dir_str.map(std::path::PathBuf::from);
        if let Some(ref dp) = dir_path {
            if let Some(parent) = dp.parent()
                && parent.file_name().and_then(|n| n.to_str()) == Some(".korafs-meta")
            {
                if let Some(base) = parent.parent() {
                    roots.push(base.to_path_buf());
                }
                targets.push(dp.clone());
            } else {
                roots.push(dp.clone());
            }
        }
        if let Some(files) = st["files"].as_array() {
            for f in files {
                if let Some(p_str) = f["path"].as_str().map(str::trim)
                    && !p_str.is_empty()
                    && !p_str.starts_with('[')
                {
                    let fp = std::path::PathBuf::from(p_str);
                    if let Some(ref dp) = dir_path
                        && let Ok(rel) = fp.strip_prefix(dp)
                    {
                        let mut comps = rel.components();
                        if let (Some(first), Some(_second)) = (comps.next(), comps.next()) {
                            targets.push(dp.join(first.as_os_str()));
                        }
                    }
                    targets.push(fp);
                }
            }
        }
        // 仅清理真实 files[*].path 与 infoHash 元数据控制文件，禁止按原始未改名 bittorrent.info.name 拼路径误删其他任务
        if let Some(ref dp) = dir_path
            && let Some(ih) = st["infoHash"].as_str().map(str::trim).filter(|s| !s.is_empty())
        {
            targets.push(dp.join(format!("{ih}.torrent")));
            targets.push(dp.join(format!("{ih}.aria2")));
        }
    }

    fn extract_retry_spec(st: &Value) -> Option<(Vec<String>, Option<String>)> {
        let dir = st["dir"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from);
        let mut uris = Vec::new();
        if let Some(files) = st["files"].as_array() {
            for f in files {
                if let Some(arr) = f["uris"].as_array() {
                    for u in arr {
                        if let Some(uri) = u["uri"].as_str().map(str::trim).filter(|s| !s.is_empty())
                            && !uris.iter().any(|x| x == uri)
                        {
                            uris.push(uri.to_string());
                        }
                    }
                }
            }
        }
        if uris.is_empty()
            && let Some(ih) = st["infoHash"].as_str().map(str::trim).filter(|s| !s.is_empty())
        {
            uris.push(format!("magnet:?xt=urn:btih:{ih}"));
        }
        if uris.is_empty() {
            None
        } else {
            Some((uris, dir))
        }
    }

    async fn multicall(&self, calls: Vec<Value>) -> Option<Vec<Value>> {
        if calls.is_empty() {
            return Some(Vec::new());
        }
        let body = json!({
            "jsonrpc": "2.0",
            "id": "korafs-batch-ctrl",
            "method": "system.multicall",
            "params": [calls],
        });
        let resp = self.client.post(&self.cfg.rpc_url).json(&body).send().await.ok()?;
        let val = resp.json::<Value>().await.ok()?;
        val["result"].as_array().cloned()
    }

    fn make_call(&self, method: &str, gid: &str) -> Value {
        let mut params = vec![json!(gid)];
        if !self.cfg.secret.is_empty() {
            params.insert(0, json!(format!("token:{}", self.cfg.secret)));
        }
        json!({ "methodName": method, "params": params })
    }

    /// 批量控制/删除数千条 aria2 任务（使用 system.multicall，毫秒级完成）
    pub async fn batch_action(&self, gids: &[String], act: &str, delete_files: bool) -> (usize, usize) {
        let mut succeeded = 0usize;
        let mut failed = 0usize;
        for chunk in gids.chunks(100) {
            match act {
                "pause" => {
                    let calls = chunk.iter().map(|g| self.make_call("aria2.forcePause", g)).collect();
                    if self.multicall(calls).await.is_some() {
                        succeeded += chunk.len();
                    } else {
                        failed += chunk.len();
                    }
                }
                "resume" => {
                    let calls = chunk.iter().map(|g| self.make_call("aria2.unpause", g)).collect();
                    if let Some(res) = self.multicall(calls).await {
                        for item in res {
                            if item.is_array() { succeeded += 1; } else { failed += 1; }
                        }
                    } else {
                        failed += chunk.len();
                    }
                }
                "retry" => {
                    let status_calls = chunk.iter().map(|g| self.make_call("aria2.tellStatus", g)).collect();
                    let Some(status_results) = self.multicall(status_calls).await else {
                        failed += chunk.len();
                        continue;
                    };
                    let mut specs: Vec<(String, Vec<String>, Option<String>)> = Vec::new();
                    for (gid, res) in chunk.iter().zip(status_results) {
                        if let Some(st) = res.as_array().and_then(|a| a.first())
                            && let Some((uris, dir)) = Self::extract_retry_spec(st)
                        {
                            specs.push((gid.clone(), uris, dir));
                        } else {
                            failed += 1;
                        }
                    }
                    if specs.is_empty() {
                        continue;
                    }
                    let has_bt = specs.iter().any(|(_, uris, _)| uris.iter().any(|u| Self::is_bt_uri(u)));
                    let tracker_str = if has_bt { self.sync_trackers().await } else { None };
                    let add_calls: Vec<Value> = specs
                        .iter()
                        .map(|(_, uris, dir)| {
                            let is_bt = uris.iter().any(|u| Self::is_bt_uri(u));
                            let mut opts = serde_json::Map::new();
                            if let Some(d) = dir {
                                opts.insert("dir".into(), json!(d));
                            }
                            if is_bt {
                                opts.insert("bt-save-metadata".into(), json!("true"));
                                opts.insert("rpc-save-upload-metadata".into(), json!("true"));
                                opts.insert("seed-time".into(), json!("0"));
                                if let Some(ref tr) = tracker_str {
                                    opts.insert("bt-tracker".into(), json!(tr));
                                }
                            } else {
                                Self::apply_http_safe_opts(&mut opts);
                            }
                            let mut params = vec![json!(uris), Value::Object(opts)];
                            if !self.cfg.secret.is_empty() {
                                params.insert(0, json!(format!("token:{}", self.cfg.secret)));
                            }
                            json!({ "methodName": "aria2.addUri", "params": params })
                        })
                        .collect();
                    if let Some(add_res) = self.multicall(add_calls).await {
                        let mut rm_calls: Vec<Value> = Vec::new();
                        for ((old_gid, _, _), item) in specs.iter().zip(add_res) {
                            if let Some(arr) = item.as_array() {
                                if let Some(new_gid) = arr.first().and_then(|v| v.as_str()) {
                                    self.record_created(new_gid);
                                }
                                rm_calls.push(self.make_call("aria2.removeDownloadResult", old_gid));
                                succeeded += 1;
                            } else {
                                failed += 1;
                            }
                        }
                        if !rm_calls.is_empty() {
                            let _ = self.multicall(rm_calls).await;
                        }
                    } else {
                        failed += specs.len();
                    }
                }
                "delete" => {
                    let mut targets: Vec<std::path::PathBuf> = Vec::new();
                    let mut roots: Vec<std::path::PathBuf> = Vec::new();
                    let mut all_gids: Vec<String> = chunk.to_vec();
                    if !self.cfg.save_path.trim().is_empty() {
                        roots.push(std::path::PathBuf::from(self.cfg.save_path.trim()));
                    }
                    if let Ok(mut map) = self.inspected_torrents.lock() {
                        for g in chunk {
                            if let Some((_, Some(sd))) = map.remove(g) {
                                if let Some(meta_p) = sd.parent()
                                    && let Some(base_p) = meta_p.parent()
                                {
                                    roots.push(base_p.to_path_buf());
                                }
                                targets.push(sd);
                            }
                        }
                    }
                    if delete_files {
                        let calls = chunk.iter().map(|g| self.make_call("aria2.tellStatus", g)).collect();
                        if let Some(results) = self.multicall(calls).await {
                            for res in results {
                                if let Some(st) = res.as_array().and_then(|a| a.first()) {
                                    Self::collect_delete_targets(st, &mut targets, &mut roots, &mut all_gids);
                                }
                            }
                        }
                    }
                    // 单次 multicall 批量 forceRemove + removeDownloadResult
                    let mut calls = Vec::with_capacity(all_gids.len() * 2);
                    for g in &all_gids {
                        calls.push(self.make_call("aria2.forceRemove", g));
                    }
                    for g in &all_gids {
                        calls.push(self.make_call("aria2.removeDownloadResult", g));
                    }
                    if self.multicall(calls).await.is_some() {
                        succeeded += chunk.len();
                    } else {
                        failed += chunk.len();
                    }
                    if !targets.is_empty() {
                        crate::hub::spawn_zero_residue_cleanup(targets, roots);
                    }
                }
                _ => {
                    failed += chunk.len();
                }
            }
        }
        (succeeded, failed)
    }

    pub async fn inspect_magnet(&self, magnet: &str, save_path: Option<&str>) -> Result<(String, String, Vec<crate::model::InspectFile>), AppError> {
        let tracker_str = self.sync_trackers().await;
        let mut init_opts = serde_json::Map::new();
        init_opts.insert("pause-metadata".into(), json!("true"));
        init_opts.insert("bt-save-metadata".into(), json!("true"));
        init_opts.insert("rpc-save-upload-metadata".into(), json!("false"));
        if let Some(ref tr) = tracker_str {
            init_opts.insert("bt-tracker".into(), json!(tr));
        }
        let dir = save_path
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                let d = self.cfg.save_path.trim();
                if d.is_empty() { None } else { Some(d) }
            });
        let stage_dir = dir.and_then(|d| crate::hub::make_meta_stage_dir(d, "a2"));
        if let Some(ref sd) = stage_dir {
            init_opts.insert("dir".into(), json!(sd.to_string_lossy()));
        } else if let Some(d) = dir {
            init_opts.insert("dir".into(), json!(d));
        }
        struct Aria2InspectGuard {
            engine: Aria2Engine,
            meta_gid: Option<String>,
            torrent_gid: Option<String>,
            stage_dir: Option<PathBuf>,
            armed: bool,
        }
        impl Drop for Aria2InspectGuard {
            fn drop(&mut self) {
                if !self.armed {
                    return;
                }
                let engine = self.engine.clone();
                let meta_gid = self.meta_gid.clone();
                let torrent_gid = self.torrent_gid.clone();
                let stage_dir = self.stage_dir.clone();
                tokio::spawn(async move {
                    if let Some(ref tg) = torrent_gid {
                        let _ = engine.rpc("aria2.forceRemove", vec![json!(tg)]).await;
                        let _ = engine.rpc("aria2.removeDownloadResult", vec![json!(tg)]).await;
                        if let Ok(mut map) = engine.inspected_torrents.lock() {
                            map.remove(tg);
                        }
                    }
                    if let Some(ref mg) = meta_gid {
                        let _ = engine.rpc("aria2.forceRemove", vec![json!(mg)]).await;
                        let _ = engine.rpc("aria2.removeDownloadResult", vec![json!(mg)]).await;
                    }
                    if let Some(sd) = stage_dir {
                        crate::hub::cleanup_meta_stage_dir(&sd);
                    }
                });
            }
        }

        let mut guard = Aria2InspectGuard {
            engine: self.clone(),
            meta_gid: None,
            torrent_gid: None,
            stage_dir: stage_dir.clone(),
            armed: true,
        };
        let meta_gid = self.rpc("aria2.addUri", vec![json!([magnet]), Value::Object(init_opts)]).await?
            .as_str().unwrap_or("").to_string();
        if meta_gid.is_empty() {
            return Err(AppError::BadRequest("aria2 添加磁力失败".into()));
        }
        guard.meta_gid = Some(meta_gid.clone());
        self.record_created(&meta_gid);
        for _ in 0..60 {
            if let Ok(st) = self.rpc("aria2.tellStatus", vec![json!(&meta_gid)]).await {
                if let Some(torrent_gid) = st["followedBy"].as_array().and_then(|a| a.first()).and_then(|v| v.as_str()) {
                    let gid2 = torrent_gid.to_string();
                    guard.torrent_gid = Some(gid2.clone());
                    self.record_created(&gid2);
                    let _ = self.rpc("aria2.removeDownloadResult", vec![json!(&meta_gid)]).await;
                    let st2 = self.rpc("aria2.tellStatus", vec![json!(&gid2)]).await.unwrap_or(Value::Null);
                    let dir_prefix = st2["dir"].as_str().unwrap_or("").trim_end_matches('/');
                    let info_hash = st2["infoHash"].as_str();
                    if let Some(ref sd) = stage_dir
                        && let Some(tb64) = Self::read_saved_torrent_b64(sd, info_hash)
                        && let Ok(mut map) = self.inspected_torrents.lock()
                    {
                        if map.len() > 512 {
                            map.clear();
                        }
                        map.insert(gid2.clone(), (tb64, Some(sd.clone())));
                    }
                    let title = st2["bittorrent"]["info"]["name"].as_str().unwrap_or(&gid2).to_string();
                    if let Ok(Value::Array(arr)) = self.rpc("aria2.getFiles", vec![json!(&gid2)]).await {
                        let files = arr.iter().map(|v| {
                            let raw_path = v["path"].as_str().unwrap_or("file");
                            let rel_name = if !dir_prefix.is_empty() {
                                raw_path.strip_prefix(dir_prefix).map(|s| s.trim_start_matches('/')).unwrap_or(raw_path)
                            } else {
                                raw_path
                            };
                            crate::model::InspectFile {
                                index: v["index"].as_str().and_then(|s| s.parse().ok()).unwrap_or(1),
                                name: rel_name.into(),
                                size: v["length"].as_str().and_then(|s| s.parse().ok()).unwrap_or(0),
                                category: "other".into(),
                                is_ad: false,
                                recommended: true,
                            }
                        }).collect();
                        guard.armed = false;
                        return Ok((gid2, title, files));
                    }
                }
                if st["status"].as_str() == Some("error") {
                    return Err(AppError::BadRequest("磁力元数据解析失败".into()));
                }
            }
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        }
        Err(AppError::BadRequest("解析元数据超时".into()))
    }

    pub async fn list_files(&self, gid: &str) -> Result<Vec<crate::model::TaskFileEntry>, AppError> {
        let st = self
            .rpc(
                "aria2.tellStatus",
                vec![json!(gid), json!(["downloadSpeed", "files", "numSeeders", "seeder", "status"])],
            )
            .await?;
        let task_speed = st["downloadSpeed"]
            .as_str()
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(0);
        let num_seeders = st["numSeeders"].as_str().and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
        let is_seeder = st["seeder"].as_str().is_some_and(|v| v.eq_ignore_ascii_case("true"))
            || st["seeder"].as_bool().unwrap_or(false);
        let now_ms = chrono::Utc::now().timestamp_millis();
        let task_seen = self.seen_complete_map.lock().ok().and_then(|m| m.get(gid).copied());
        let items = st["files"].as_array().cloned().unwrap_or_default();
        let raw: Vec<crate::model::InspectFile> = items
            .iter()
            .map(|v| crate::model::InspectFile {
                index: v["index"].as_str().and_then(|s| s.parse().ok()).unwrap_or(1),
                name: v["path"].as_str().unwrap_or("file").into(),
                size: v["length"].as_str().and_then(|s| s.parse().ok()).unwrap_or(0),
                category: "other".into(),
                is_ad: false,
                recommended: true,
            })
            .collect();
        let classified = crate::filter::classify_and_filter(raw);
        let mut rem_weights: Vec<u64> = Vec::with_capacity(classified.len());
        let mut total_rem: u128 = 0;
        for (i, f) in classified.iter().enumerate() {
            let selected = items
                .get(i)
                .and_then(|v| v["selected"].as_str())
                .map(|s| s != "false")
                .unwrap_or(true);
            let comp = items
                .get(i)
                .and_then(|v| v["completedLength"].as_str())
                .and_then(|s| s.parse::<u64>().ok())
                .unwrap_or(0);
            let rem = if selected && f.size > comp {
                f.size - comp
            } else {
                0
            };
            rem_weights.push(rem);
            total_rem += rem as u128;
        }
        Ok(classified
            .into_iter()
            .enumerate()
            .map(|(i, f)| {
                let comp = items
                    .get(i)
                    .and_then(|v| v["completedLength"].as_str())
                    .and_then(|s| s.parse::<u64>().ok())
                    .unwrap_or(0);
                let prog = if f.size > 0 {
                    (comp as f64 / f.size as f64) * 100.0
                } else {
                    0.0
                };
                let dl_speed = if task_speed > 0 && total_rem > 0 && rem_weights[i] > 0 {
                    ((task_speed as u128 * rem_weights[i] as u128) / total_rem) as u64
                } else {
                    0
                };
                let disk_path = if !f.name.is_empty() {
                    Some(std::path::PathBuf::from(&f.name))
                } else {
                    None
                };
                let display_name = std::path::Path::new(&f.name)
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or(&f.name)
                    .to_string();
                let file_done = f.size > 0 && comp >= f.size;
                let seen_complete = if num_seeders > 0 || is_seeder {
                    if let Ok(mut fm) = self.file_seen_complete_map.lock() {
                        fm.insert((gid.to_string(), f.index), now_ms);
                    }
                    Some(now_ms)
                } else if file_done {
                    let cached = self.file_seen_complete_map.lock().ok().and_then(|fm| fm.get(&(gid.to_string(), f.index)).copied());
                    if cached.is_some() {
                        cached
                    } else {
                        let mtime = disk_path
                            .as_deref()
                            .and_then(|dp| std::fs::metadata(dp).ok())
                            .and_then(|md| md.modified().ok())
                            .and_then(|mt| mt.duration_since(std::time::UNIX_EPOCH).ok())
                            .map(|d| d.as_millis() as i64)
                            .or(task_seen)
                            .unwrap_or(now_ms);
                        if let Ok(mut fm) = self.file_seen_complete_map.lock() {
                            fm.insert((gid.to_string(), f.index), mtime);
                        }
                        Some(mtime)
                    }
                } else {
                    self.file_seen_complete_map
                        .lock()
                        .ok()
                        .and_then(|fm| fm.get(&(gid.to_string(), f.index)).copied())
                        .or(task_seen)
                };
                crate::model::TaskFileEntry {
                    index: f.index,
                    name: display_name,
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

    pub async fn commit_selected(
        &self,
        gid: &str,
        selected: &[usize],
        save_path: Option<&str>,
        target_title: Option<&str>,
        conflict_isolate: bool,
        renames: &[crate::hub::FileRenameItem],
    ) -> Result<(), AppError> {
        let sel = selected.iter().map(|i| i.to_string()).collect::<Vec<_>>().join(",");
        let dir = save_path
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                let def = self.cfg.save_path.trim();
                if def.is_empty() { None } else { Some(def) }
            });

        let st = self.rpc("aria2.tellStatus", vec![json!(gid)]).await.unwrap_or(Value::Null);
        let dir_prefix = st["dir"].as_str().unwrap_or("").trim_end_matches('/');
        let mut rel_files: Vec<(usize, String)> = Vec::new();
        if let Ok(Value::Array(arr)) = self.rpc("aria2.getFiles", vec![json!(gid)]).await {
            for v in arr {
                let idx = v["index"].as_str().and_then(|s| s.parse().ok()).unwrap_or(1);
                let raw_path = v["path"].as_str().unwrap_or("");
                let rel = if !dir_prefix.is_empty() {
                    raw_path.strip_prefix(dir_prefix).map(|s| s.trim_start_matches('/')).unwrap_or(raw_path)
                } else {
                    raw_path
                };
                if !rel.is_empty() {
                    rel_files.push((idx, rel.to_string()));
                }
            }
        }
        let index_outs = Self::build_index_outs(&rel_files, target_title, conflict_isolate, renames);

        let cached = self.inspected_torrents.lock().ok().and_then(|mut m| m.remove(gid));
        if let Some((torrent_b64, stage_dir)) = cached {
            let _ = self.rpc("aria2.forceRemove", vec![json!(gid)]).await;
            let _ = self.rpc("aria2.removeDownloadResult", vec![json!(gid)]).await;
            if let Some(ref sd) = stage_dir {
                crate::hub::cleanup_meta_stage_dir(sd);
            }
            let tracker_str = self.sync_trackers().await;
            let mut opts = serde_json::Map::new();
            if let Some(d) = dir {
                opts.insert("dir".into(), json!(d));
            }
            if !sel.is_empty() {
                opts.insert("select-file".into(), json!(sel));
            }
            if !index_outs.is_empty() {
                opts.insert("index-out".into(), json!(index_outs));
            }
            opts.insert("bt-save-metadata".into(), json!("true"));
            opts.insert("rpc-save-upload-metadata".into(), json!("true"));
            opts.insert("seed-time".into(), json!("0"));
            if let Some(ref tr) = tracker_str {
                opts.insert("bt-tracker".into(), json!(tr));
            }
            let res = self
                .rpc("aria2.addTorrent", vec![json!(torrent_b64), json!([]), Value::Object(opts)])
                .await?;
            if let Some(new_gid) = res.as_str() {
                self.record_created(new_gid);
            }
            self.save_session().await;
            return Ok(());
        }

        // 兜底：若服务重启丢失内存缓存，尝试 changeOption + resume
        let mut opts = serde_json::Map::new();
        if !sel.is_empty() {
            opts.insert("select-file".into(), json!(sel));
        }
        if let Some(d) = dir {
            opts.insert("dir".into(), json!(d));
        }
        if !index_outs.is_empty() {
            opts.insert("index-out".into(), json!(index_outs));
        }
        self.rpc("aria2.changeOption", vec![json!(gid), Value::Object(opts)]).await?;
        self.action(gid, "resume").await
    }
}

#[cfg(test)]
mod tests {
    use super::Aria2Engine;

    #[test]
    fn build_index_outs_isolates_multifile_folder_and_single_file() {
        let multi = vec![
            (1, "wjz.电影港 www.dygang.me/wjz.1080p.mp4".to_string()),
            (2, "wjz.电影港 www.dygang.me/sub/chs.srt".to_string()),
        ];
        let outs = Aria2Engine::build_index_outs(&multi, None, true, &[]);
        assert_eq!(
            outs,
            vec![
                "1=wjz.电影港 www.dygang.me-aria2/wjz.1080p.mp4",
                "2=wjz.电影港 www.dygang.me-aria2/sub/chs.srt",
            ]
        );

        let single = vec![(1, "1.mp3".to_string())];
        let outs_single = Aria2Engine::build_index_outs(&single, None, true, &[]);
        assert_eq!(outs_single, vec!["1=1-aria2.mp3"]);
    }
}
