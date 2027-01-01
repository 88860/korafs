use std::collections::HashSet;
use std::sync::{OnceLock, RwLock};
use std::time::{Duration, Instant};

const DEFAULT_TRACKERS_URLS: &[&str] = &[
    "https://raw.githubusercontent.com/XIU2/TrackersListCollection/master/all.txt",
    "https://cf.trackerslist.com/all.txt",
];
const CACHE_FRESH_TTL: Duration = Duration::from_secs(120);

#[derive(Default)]
struct TrackerCache {
    list: Vec<String>,
    updated_at: Option<Instant>,
}

fn fallback_cache() -> &'static RwLock<TrackerCache> {
    static CACHE: OnceLock<RwLock<TrackerCache>> = OnceLock::new();
    CACHE.get_or_init(|| RwLock::new(TrackerCache::default()))
}

fn trackers_urls() -> Vec<String> {
    if let Ok(custom) = std::env::var("KORAFS_TRACKERS_URL") {
        let trimmed = custom.trim();
        if !trimmed.is_empty() {
            return vec![trimmed.to_string()];
        }
    }
    DEFAULT_TRACKERS_URLS.iter().map(|s| (*s).to_string()).collect()
}

/// 解析原始 trackers 文本（支持空行、注释行、公网 host 校验与逗号注入拦截，保留原始顺序）
fn parse_trackers_text(raw: &str) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.contains(',') {
            continue;
        }
        let Ok(parsed) = reqwest::Url::parse(trimmed) else {
            continue;
        };
        if !matches!(parsed.scheme(), "udp" | "http" | "https" | "ws" | "wss") {
            continue;
        }
        let Some(host) = parsed.host_str() else {
            continue;
        };
        let clean_host = host.trim_matches(|c| c == '[' || c == ']').to_ascii_lowercase();
        if korafs_core::net::is_forbidden_hostname(&clean_host) {
            continue;
        }
        if let Ok(ip) = clean_host.parse::<std::net::IpAddr>()
            && korafs_core::net::is_non_public_ip(ip)
        {
            continue;
        }
        if seen.insert(trimmed.to_string()) {
            out.push(trimmed.to_string());
        }
    }
    out
}

fn tracker_http_client() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .timeout(Duration::from_secs(5))
            .user_agent(korafs_core::build_info::USER_AGENT)
            .build()
            .unwrap_or_default()
    })
}

async fn fetch_single_url(url: &str, timeout: Duration) -> Option<Vec<String>> {
    let client = tracker_http_client();
    let resp = tokio::time::timeout(timeout, client.get(url).send())
        .await
        .ok()?
        .ok()?;
    if !resp.status().is_success() {
        eprintln!(
            "[korafs-downloader] 拉取 trackers 列表失败 (HTTP {}): {}",
            resp.status().as_u16(),
            url
        );
        return None;
    }
    const MAX_TRACKER_BYTES: usize = 2 * 1024 * 1024;
    if let Some(cl) = resp.content_length()
        && cl > MAX_TRACKER_BYTES as u64
    {
        return None;
    }
    let mut resp = resp;
    let mut buf = Vec::new();
    let read_ok = tokio::time::timeout(timeout, async {
        while let Some(chunk) = resp.chunk().await.ok()? {
            if buf.len().saturating_add(chunk.len()) > MAX_TRACKER_BYTES {
                return None;
            }
            buf.extend_from_slice(&chunk);
        }
        Some(())
    })
    .await
    .ok()
    .flatten();
    read_ok?;
    let text = String::from_utf8_lossy(&buf);
    let list = parse_trackers_text(&text);
    if list.is_empty() { None } else { Some(list) }
}

async fn fetch_and_store_trackers(timeout: Duration) -> Option<Vec<String>> {
    use std::sync::atomic::{AtomicBool, Ordering};
    static FETCH_IN_FLIGHT: AtomicBool = AtomicBool::new(false);
    if FETCH_IN_FLIGHT
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return None;
    }
    struct Guard;
    impl Drop for Guard {
        fn drop(&mut self) {
            FETCH_IN_FLIGHT.store(false, Ordering::Release);
        }
    }
    let _guard = Guard;
    let urls = trackers_urls();
    for url in &urls {
        if let Some(list) = fetch_single_url(url, timeout).await {
            let mut guard = fallback_cache().write().unwrap_or_else(|e| e.into_inner());
            guard.list = list.clone();
            guard.updated_at = Some(Instant::now());
            return Some(list);
        }
    }
    None
}

/// 拉取最新 trackers：120 秒内命中热缓存毫秒级返回；超期时快速尝试拉取，超时立即回退缓存并在后台补刷，绝不拖慢新建任务
pub async fn fetch_latest_trackers() -> Vec<String> {
    let cached = {
        let g = fallback_cache().read().unwrap_or_else(|e| e.into_inner());
        (g.list.clone(), g.updated_at)
    };
    if let (list, Some(ts)) = &cached
        && !list.is_empty()
        && ts.elapsed() < CACHE_FRESH_TTL
    {
        return list.clone();
    }

    let has_cache = !cached.0.is_empty();
    let fast_timeout = if has_cache {
        Duration::from_millis(1200)
    } else {
        Duration::from_millis(2500)
    };
    if let Some(fresh) = fetch_and_store_trackers(fast_timeout).await {
        return fresh;
    }

    tokio::spawn(async {
        let _ = fetch_and_store_trackers(Duration::from_secs(5)).await;
    });

    cached.0
}

/// 极速获取 trackers（用于直接提交下载）：始终 0ms 立即返回缓存，缓存为空或超期时后台异步刷新，绝不阻塞提交请求
pub async fn fetch_latest_trackers_fast() -> Vec<String> {
    let (list, ts_opt) = {
        let g = fallback_cache().read().unwrap_or_else(|e| e.into_inner());
        (g.list.clone(), g.updated_at)
    };
    if !list.is_empty() {
        let stale = ts_opt.is_none_or(|ts| ts.elapsed() >= CACHE_FRESH_TTL);
        if stale {
            tokio::spawn(async {
                let _ = fetch_and_store_trackers(Duration::from_secs(5)).await;
            });
        }
        return list;
    }
    tokio::spawn(async {
        let _ = fetch_and_store_trackers(Duration::from_secs(5)).await;
    });
    Vec::new()
}

/// 判断是否为标准 BT Tracker 协议（仅放行 http/https/udp；Transmission 与部分 aria2 版本不支持 ws/wss）
pub(crate) fn is_standard_bt_tracker(url: &str) -> bool {
    let lower = url.trim().to_ascii_lowercase();
    lower.starts_with("http://") || lower.starts_with("https://") || lower.starts_with("udp://")
}

/// 格式化为 aria2 `bt-tracker` 所需的逗号分隔字符串（严格遵守 DL-02 上限 80 条，避免超长 RPC）
pub(crate) fn join_for_aria2(trackers: &[String]) -> String {
    trackers
        .iter()
        .filter(|u| is_standard_bt_tracker(u))
        .take(80)
        .cloned()
        .collect::<Vec<_>>()
        .join(",")
}

/// 格式化为 Transmission 4.x `default-trackers` / `trackerList`（剔除不支持的 ws/wss，空行分隔独立 tier 并发 announce）
pub(crate) fn join_for_transmission(trackers: &[String]) -> String {
    trackers
        .iter()
        .filter(|u| is_standard_bt_tracker(u))
        .cloned()
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// 格式化为 qBittorrent `add_trackers` / `torrents/addTrackers` 所需的换行分隔字符串
pub(crate) fn join_for_qb(trackers: &[String]) -> String {
    trackers.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_trackers_filters_and_deduplicates() {
        let raw = "\n# comment\nudp://tracker.opentrackr.org:1337/announce\n\nhttp://bt1.archive.org:6969/announce\nudp://tracker.opentrackr.org:1337/announce\ninvalid-line\nwss://tracker.openwebtorrent.com\n";
        let list = parse_trackers_text(raw);
        assert_eq!(
            list,
            vec![
                "udp://tracker.opentrackr.org:1337/announce",
                "http://bt1.archive.org:6969/announce",
                "wss://tracker.openwebtorrent.com",
            ]
        );
        assert_eq!(
            join_for_aria2(&list),
            "udp://tracker.opentrackr.org:1337/announce,http://bt1.archive.org:6969/announce"
        );
        assert_eq!(
            join_for_transmission(&list),
            "udp://tracker.opentrackr.org:1337/announce\n\nhttp://bt1.archive.org:6969/announce"
        );
        assert_eq!(
            join_for_qb(&list),
            "udp://tracker.opentrackr.org:1337/announce\nhttp://bt1.archive.org:6969/announce\nwss://tracker.openwebtorrent.com"
        );
    }
}
