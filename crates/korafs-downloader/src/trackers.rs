use std::collections::HashSet;
use std::sync::{OnceLock, RwLock};

const DEFAULT_TRACKERS_URL: &str = "https://cf.trackerslist.com/all.txt";

fn fallback_cache() -> &'static RwLock<Vec<String>> {
    static CACHE: OnceLock<RwLock<Vec<String>>> = OnceLock::new();
    CACHE.get_or_init(|| RwLock::new(Vec::new()))
}

fn trackers_url() -> String {
    std::env::var("KORAFS_TRACKERS_URL")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_TRACKERS_URL.to_string())
}

/// 解析原始 trackers 文本（支持空行、注释行与去重，保留原始顺序）
fn parse_trackers_text(raw: &str) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let lower = trimmed.to_ascii_lowercase();
        let valid_scheme = lower.starts_with("udp://")
            || lower.starts_with("http://")
            || lower.starts_with("https://")
            || lower.starts_with("ws://")
            || lower.starts_with("wss://");
        if valid_scheme && seen.insert(trimmed.to_string()) {
            out.push(trimmed.to_string());
        }
    }
    out
}

fn tracker_http_client() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(5))
            .user_agent("KoraFS-Downloader/1.0")
            .build()
            .unwrap_or_default()
    })
}

/// 每次添加新任务前实时拉取最新 trackers（超时 5 秒，失败时回退最近一次成功缓存，绝不阻塞添加任务）
pub async fn fetch_latest_trackers() -> Vec<String> {
    let url = trackers_url();
    let client = tracker_http_client();

    match client.get(&url).send().await {
        Ok(resp) if resp.status().is_success() => {
            if let Ok(text) = resp.text().await {
                let list = parse_trackers_text(&text);
                if !list.is_empty() {
                    if let Ok(mut guard) = fallback_cache().write() {
                        *guard = list.clone();
                    }
                    return list;
                }
            }
        }
        Ok(resp) => {
            eprintln!(
                "[korafs-downloader] 拉取 trackers 列表失败 (HTTP {}): {}",
                resp.status().as_u16(),
                url
            );
        }
        Err(err) => {
            eprintln!("[korafs-downloader] 拉取 trackers 列表超时或失败 ({}): {}", url, err);
        }
    }

    fallback_cache().read().map(|g| g.clone()).unwrap_or_default()
}

/// 格式化为 aria2 `bt-tracker` 所需的逗号分隔字符串
pub fn join_for_aria2(trackers: &[String]) -> String {
    trackers.join(",")
}

/// 格式化为 qBittorrent `add_trackers` / `torrents/addTrackers` 所需的换行分隔字符串
pub fn join_for_qb(trackers: &[String]) -> String {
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
            "udp://tracker.opentrackr.org:1337/announce,http://bt1.archive.org:6969/announce,wss://tracker.openwebtorrent.com"
        );
        assert_eq!(
            join_for_qb(&list),
            "udp://tracker.opentrackr.org:1337/announce\nhttp://bt1.archive.org:6969/announce\nwss://tracker.openwebtorrent.com"
        );
    }
}
