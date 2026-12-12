use crate::model::DownloadTask;
use korafs_core::config::Aria2Config;
use korafs_core::error::AppError;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{
    atomic::{AtomicI64, Ordering},
    Arc, Mutex,
};

#[derive(Clone)]
pub struct Aria2Engine {
    cfg: Aria2Config,
    client: reqwest::Client,
    created_at_map: Arc<Mutex<HashMap<String, i64>>>,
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
            last_ts: Arc::new(AtomicI64::new(0)),
        }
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
            .map_err(|e| AppError::Internal(e.to_string()))?
            .json().await.map_err(|e| AppError::Internal(e.to_string()))?;
        if let Some(err) = resp.get("error") {
            let msg = err["message"].as_str().unwrap_or("aria2 RPC 请求失败");
            return Err(AppError::Internal(format!("aria2 错误: {}", msg)));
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
        let name = v["bittorrent"]["info"]["name"].as_str()
            .or_else(|| v["files"][0]["path"].as_str().and_then(|p| p.rsplit('/').next()).filter(|s| !s.is_empty()))
            .or_else(|| v["files"][0]["uris"][0]["uri"].as_str().and_then(|u| u.rsplit('/').next()).filter(|s| !s.is_empty()))
            .unwrap_or("aria2-task").to_string();
        let status = match v["status"].as_str().unwrap_or("") {
            "active" if is_meta => "metadata",
            "waiting" if is_meta => "metadata",
            "active" => "downloading",
            "paused" | "waiting" => "paused",
            "complete" => "completed",
            _ => "error",
        };
        let has_video = v["files"]
            .as_array()
            .map(|arr| {
                arr.iter()
                    .any(|f| f["path"].as_str().map(crate::model::is_video_filename).unwrap_or(false))
            })
            .unwrap_or(false)
            || crate::model::is_video_filename(&name);
        let gid = v["gid"].as_str().unwrap_or("");
        let created_at = self.resolve_created_at(v, gid, fallback_order);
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
            error_message,
        }
    }

    pub async fn list(&self) -> Result<Vec<DownloadTask>, AppError> {
        let mut all = Vec::new();
        let mut seen = std::collections::HashSet::new();
        let mut fallback_seq: i64 = 1;
        let mut push_unique = |arr: &[Value]| {
            for v in arr {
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

    pub async fn test_connection(&self) -> Result<String, String> {
        let res = self.rpc("aria2.getVersion", vec![]).await.map_err(|e| e.to_string())?;
        let ver = res["version"].as_str().unwrap_or("unknown");
        Ok(format!("aria2 v{}", ver))
    }

    /// 每次添加新任务前实时拉取最新 trackers 并同步到 aria2 全局 bt-tracker，同时返回逗号分隔串供单任务直传
    async fn sync_trackers(&self) -> Option<String> {
        let trackers = if self.cfg.auto_trackers { crate::trackers::fetch_latest_trackers().await } else { Vec::new() };
        if trackers.is_empty() {
            return None;
        }
        let joined = crate::trackers::join_for_aria2(&trackers);
        let _ = self
            .rpc("aria2.changeGlobalOption", vec![json!({ "bt-tracker": joined })])
            .await;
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
        if let Some(d) = dir { opts.insert("dir".into(), json!(d)); }
        if is_bt {
            if let Some(ref tr) = tracker_str {
                opts.insert("bt-tracker".into(), json!(tr));
            }
        } else {
            Self::apply_http_safe_opts(&mut opts);
        }
        if let Some(name) = out.map(str::trim).filter(|s| !s.is_empty()) {
            opts.insert("out".into(), json!(name));
        }
        let res = self.rpc("aria2.addUri", vec![json!([uri]), Value::Object(opts)]).await?;
        if let Some(gid) = res.as_str() {
            self.record_created(gid);
        }
        Ok(())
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

    pub async fn add_torrent_base64(&self, torrent_b64: &str, save_path: Option<&str>) -> Result<(), AppError> {
        let tracker_str = self.sync_trackers().await;
        let mut opts = serde_json::Map::new();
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
        if let Some(ref tr) = tracker_str {
            opts.insert("bt-tracker".into(), json!(tr));
        }
        let res = self.rpc("aria2.addTorrent", vec![json!(torrent_b64), json!([]), Value::Object(opts)])
            .await?;
        if let Some(gid) = res.as_str() {
            self.record_created(gid);
        }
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
        if let Some(d) = dir {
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
        self.record_created(&gid);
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
            return Ok((gid, title, files));
        }
        let _ = self.rpc("aria2.forceRemove", vec![json!(&gid)]).await;
        let _ = self.rpc("aria2.removeDownloadResult", vec![json!(&gid)]).await;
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
                let mut paths_to_del = Vec::new();
                if delete_files
                    && let Ok(Value::Array(arr)) = self.rpc("aria2.getFiles", vec![json!(gid)]).await
                {
                    for f in arr {
                        if let Some(p) = f["path"].as_str()
                            && !p.is_empty()
                            && !p.starts_with('[')
                        {
                            paths_to_del.push(std::path::PathBuf::from(p));
                        }
                    }
                }
                // 依次尝试暂停、强制移除、普通移除、清除已停止/异常任务结果，确保异常状态任务可彻底删除
                let _ = self.rpc("aria2.forcePause", vec![json!(gid)]).await;
                let _ = self.rpc("aria2.forceRemove", vec![json!(gid)]).await;
                let _ = self.rpc("aria2.remove", vec![json!(gid)]).await;
                let _ = self.rpc("aria2.removeDownloadResult", vec![json!(gid)]).await;
                for p in paths_to_del {
                    let _ = tokio::fs::remove_file(&p).await;
                    let aria_ctrl = std::path::PathBuf::from(format!("{}.aria2", p.display()));
                    let _ = tokio::fs::remove_file(&aria_ctrl).await;
                }
            }
            _ => return Err(AppError::BadRequest("未知操作".into())),
        }
        Ok(())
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
            uris.push(format!("magnet:?xt=urn:btih:{}", ih));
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
                    let rm_calls: Vec<Value> = specs
                        .iter()
                        .map(|(g, _, _)| self.make_call("aria2.removeDownloadResult", g))
                        .collect();
                    let _ = self.multicall(rm_calls).await;
                    let add_calls: Vec<Value> = specs
                        .iter()
                        .map(|(_, uris, dir)| {
                            let is_bt = uris.iter().any(|u| Self::is_bt_uri(u));
                            let mut opts = serde_json::Map::new();
                            if let Some(d) = dir {
                                opts.insert("dir".into(), json!(d));
                            }
                            if is_bt {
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
                        for item in add_res {
                            if let Some(arr) = item.as_array() {
                                if let Some(new_gid) = arr.first().and_then(|v| v.as_str()) {
                                    self.record_created(new_gid);
                                }
                                succeeded += 1;
                            } else {
                                failed += 1;
                            }
                        }
                    } else {
                        failed += specs.len();
                    }
                }
                "delete" => {
                    let mut paths_to_del = Vec::new();
                    if delete_files {
                        let calls = chunk.iter().map(|g| self.make_call("aria2.getFiles", g)).collect();
                        if let Some(results) = self.multicall(calls).await {
                            for res in results {
                                if let Some(arr) = res.as_array().and_then(|a| a.first()).and_then(|v| v.as_array()) {
                                    for f in arr {
                                        if let Some(p) = f["path"].as_str()
                                            && !p.is_empty()
                                            && !p.starts_with('[')
                                        {
                                            paths_to_del.push(std::path::PathBuf::from(p));
                                        }
                                    }
                                }
                            }
                        }
                    }
                    // 批量 forceRemove（处理 active/waiting）再批量 removeDownloadResult（处理 stopped/error/complete）
                    let rm_calls = chunk.iter().map(|g| self.make_call("aria2.forceRemove", g)).collect();
                    let _ = self.multicall(rm_calls).await;
                    let clr_calls = chunk.iter().map(|g| self.make_call("aria2.removeDownloadResult", g)).collect();
                    if self.multicall(clr_calls).await.is_some() {
                        succeeded += chunk.len();
                    } else {
                        failed += chunk.len();
                    }
                    for p in paths_to_del {
                        let _ = tokio::fs::remove_file(&p).await;
                        let aria_ctrl = std::path::PathBuf::from(format!("{}.aria2", p.display()));
                        let _ = tokio::fs::remove_file(&aria_ctrl).await;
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
        if let Some(d) = dir {
            init_opts.insert("dir".into(), json!(d));
        }
        let meta_gid = self.rpc("aria2.addUri", vec![json!([magnet]), Value::Object(init_opts)]).await?
            .as_str().unwrap_or("").to_string();
        self.record_created(&meta_gid);
        for _ in 0..80 {
            if let Ok(st) = self.rpc("aria2.tellStatus", vec![json!(&meta_gid)]).await {
                if let Some(torrent_gid) = st["followedBy"].as_array().and_then(|a| a.first()).and_then(|v| v.as_str()) {
                    let gid2 = torrent_gid.to_string();
                    self.record_created(&gid2);
                    let _ = self.rpc("aria2.removeDownloadResult", vec![json!(&meta_gid)]).await;
                    let st2 = self.rpc("aria2.tellStatus", vec![json!(&gid2)]).await.unwrap_or(Value::Null);
                    let dir_prefix = st2["dir"].as_str().unwrap_or("").trim_end_matches('/');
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
                        return Ok((gid2, title, files));
                    }
                }
                if st["status"].as_str() == Some("error") {
                    let _ = self.rpc("aria2.removeDownloadResult", vec![json!(&meta_gid)]).await;
                    return Err(AppError::BadRequest("磁力元数据解析失败".into()));
                }
            }
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        }
        let _ = self.rpc("aria2.forceRemove", vec![json!(&meta_gid)]).await;
        let _ = self.rpc("aria2.removeDownloadResult", vec![json!(&meta_gid)]).await;
        Err(AppError::BadRequest("解析元数据超时".into()))
    }

    pub async fn list_files(&self, gid: &str) -> Result<Vec<crate::model::TaskFileEntry>, AppError> {
        let st = self
            .rpc(
                "aria2.tellStatus",
                vec![json!(gid), json!(["downloadSpeed", "files"])],
            )
            .await?;
        let task_speed = st["downloadSpeed"]
            .as_str()
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(0);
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
                crate::model::TaskFileEntry {
                    index: f.index,
                    name: display_name,
                    size: f.size,
                    progress: prog,
                    dl_speed,
                    category: f.category,
                    is_ad: f.is_ad,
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
        renames: &[crate::hub::FileRenameItem],
    ) -> Result<(), AppError> {
        let sel = selected.iter().map(|i| i.to_string()).collect::<Vec<_>>().join(",");
        let mut opts = serde_json::Map::new();
        opts.insert("select-file".into(), json!(sel));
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
        let index_outs: Vec<String> = renames.iter()
            .filter_map(|r| {
                let clean = crate::hub::sanitize_rel_path(&r.new_path)?;
                if clean == r.old_path {
                    return None;
                }
                Some(format!("{}={}", r.index, clean))
            })
            .collect();
        if !index_outs.is_empty() {
            opts.insert("index-out".into(), json!(index_outs));
        }
        self.rpc("aria2.changeOption", vec![json!(gid), Value::Object(opts)]).await?;
        self.action(gid, "resume").await
    }
}

