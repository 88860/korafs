pub mod provider;
pub mod query;
pub mod transform;

use axum::{body::Body, extract::{Query, State}, http::{header, StatusCode}, response::Response, Json};
use korafs_auth::jwt::AuthUser;
use korafs_core::config::{SubtitleProviderConfig, SubtitlesConfig};
use korafs_core::context::CoreState;
use korafs_core::error::AppError;
use korafs_core::net::is_non_public_ip;
use provider::{build_providers, SubtitleCandidate, SubtitleProvider};
use query::SubtitleQuery;
use serde::Deserialize;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::process::Command;

/// 绑定连接阶段的公网专用 DNS 解析器：根除 DNS Rebinding TOCTOU 与代理绕过
pub(crate) struct PublicOnlyDnsResolver;

impl reqwest::dns::Resolve for PublicOnlyDnsResolver {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let host = name.as_str().to_string();
        Box::pin(async move {
            if korafs_core::net::is_forbidden_hostname(&host) {
                return Err(Box::new(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "forbidden internal host",
                )) as Box<dyn std::error::Error + Send + Sync>);
            }
            let addrs: Vec<std::net::SocketAddr> = tokio::net::lookup_host((host.as_str(), 0))
                .await
                .map_err(|e| Box::new(e) as Box<dyn std::error::Error + Send + Sync>)?
                .collect();
            if addrs.is_empty() {
                return Err(Box::new(std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    "no dns records",
                )) as Box<dyn std::error::Error + Send + Sync>);
            }
            if addrs.iter().any(|a| korafs_core::net::is_non_public_ip(a.ip())) {
                return Err(Box::new(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "non-public ip blocked",
                )) as Box<dyn std::error::Error + Send + Sync>);
            }
            let iter: reqwest::dns::Addrs = Box::new(addrs.into_iter());
            Ok(iter)
        })
    }
}

pub(crate) async fn read_bytes_bounded(mut resp: reqwest::Response, max_bytes: usize) -> Result<Vec<u8>, String> {
    if let Some(cl) = resp.content_length()
        && cl > max_bytes as u64
    {
        return Err("upstream response too large".into());
    }
    let mut out = Vec::new();
    while let Some(chunk) = resp.chunk().await.map_err(|e| e.without_url().to_string())? {
        if out.len().saturating_add(chunk.len()) > max_bytes {
            return Err("upstream response too large".into());
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}

pub(crate) async fn read_json_bounded<T: serde::de::DeserializeOwned>(resp: reqwest::Response, max_bytes: usize) -> Result<T, String> {
    let bytes = read_bytes_bounded(resp, max_bytes).await?;
    serde_json::from_slice(&bytes).map_err(|e| e.to_string())
}

pub(crate) async fn read_text_bounded(resp: reqwest::Response, max_bytes: usize) -> Result<String, String> {
    let bytes = read_bytes_bounded(resp, max_bytes).await?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

const RETRIEVED_URL_TTL_SECS: u64 = 30 * 60;
const MAX_RETRIEVED_URLS: usize = 4096;

pub struct SubtitleManager {
    providers: Vec<Arc<dyn SubtitleProvider>>,
    local_roots: Vec<PathBuf>,
    client: reqwest::Client,
    retrieved_urls: dashmap::DashMap<String, std::time::Instant>,
    apply_sem: Arc<tokio::sync::Semaphore>,
}

impl SubtitleManager {
    pub fn new(cfg: &SubtitlesConfig) -> Self {
        let (providers, local_roots) = build_providers(&cfg.providers);
        let client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(15))
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .dns_resolver(Arc::new(PublicOnlyDnsResolver))
            .build()
            .expect("failed to build SSRF-safe subtitle HTTP client");
        Self {
            providers,
            local_roots,
            client,
            retrieved_urls: dashmap::DashMap::new(),
            apply_sem: Arc::new(tokio::sync::Semaphore::new(4)),
        }
    }

    pub(crate) fn is_retrieved_url_allowed(&self, url: &str) -> bool {
        let now = std::time::Instant::now();
        if let Some(entry) = self.retrieved_urls.get(url) {
            if now.duration_since(*entry.value()).as_secs() <= RETRIEVED_URL_TTL_SECS {
                return true;
            }
            drop(entry);
            self.retrieved_urls.remove(url);
        }
        false
    }

    pub async fn search_all(&self, q: &SubtitleQuery, prefetched_xunlei: Option<Vec<serde_json::Value>>) -> Vec<SubtitleCandidate> {
        let mut set = tokio::task::JoinSet::new();
        for p in &self.providers {
            let (p, q) = (p.clone(), q.clone());
            set.spawn(async move {
                tokio::time::timeout(std::time::Duration::from_secs(12), p.search(&q))
                    .await
                    .ok()
                    .and_then(Result::ok)
                    .unwrap_or_default()
            });
        }
        if let Some(raw_xl) = prefetched_xunlei {
            let xl_cands = provider::XunleiProvider::map_raw_items("xunlei", q, raw_xl);
            set.spawn(async move { xl_cands });
        } else {
            let xl = provider::XunleiProvider { name: "xunlei".into(), client: self.client.clone() };
            let q_c = q.clone();
            set.spawn(async move {
                tokio::time::timeout(std::time::Duration::from_secs(12), xl.search(&q_c))
                    .await
                    .ok()
                    .and_then(Result::ok)
                    .unwrap_or_default()
            });
        }
        let mut results = Vec::new();
        while let Some(joined) = set.join_next().await {
            if let Ok(mut list) = joined {
                results.append(&mut list);
            }
        }
        let target = q.languages.first().map(|s| s.to_lowercase()).unwrap_or_else(|| "zh-cn".into());
        for c in &mut results {
            let lang = c.lang.to_lowercase();
            let title = c.title.to_lowercase();
            let is_chs = lang == "zh-cn" || lang == "chs" || lang == "cn"
                || title.contains("简体") || title.contains("简中") || title.contains("chs") || title.contains("zh-cn") || title.contains("中英") || title.contains("双语");
            let is_cht = lang == "zh-tw" || lang == "cht" || lang == "zht"
                || title.contains("繁体") || title.contains("繁中") || title.contains("cht") || title.contains("zh-tw");
            let is_zh = is_chs || is_cht || lang.starts_with("zh") || title.contains("中文");
            let is_en = lang == "en" || lang == "eng";
            let is_ja = lang == "ja" || lang == "jpn";
            let is_ko = lang == "ko" || lang == "kor";

            match target.as_str() {
                "zh-tw" => {
                    if is_cht { c.score += 55; }
                    else if is_zh { c.score += 24; }
                }
                "en" => {
                    if is_en { c.score += 55; }
                }
                "ja" => {
                    if is_ja { c.score += 55; }
                }
                "ko" => {
                    if is_ko { c.score += 55; }
                }
                "all" => {
                    if is_chs { c.score += 35; }
                    else if is_zh { c.score += 18; }
                }
                "zh-cn" | "zh" | "chs" | "cn" => {
                    if is_chs { c.score += 45; }
                    else if is_zh { c.score += 22; }
                }
                other => {
                    if provider::normalize_lang_code(&lang) == other { c.score += 55; }
                }
            }
        }
        if !matches!(target.as_str(), "all") {
            let matched: Vec<SubtitleCandidate> = results
                .into_iter()
                .filter(|c| {
                    let l = c.lang.to_lowercase();
                    let t = c.title.to_lowercase();
                    match target.as_str() {
                        "en" => l == "en" || l == "eng",
                        "ja" => l == "ja" || l == "jpn",
                        "ko" => l == "ko" || l == "kor",
                        "zh-tw" => l.starts_with("zh") || l == "cht" || l == "zht" || t.contains("繁") || t.contains("中文"),
                        "zh-cn" | "zh" | "chs" | "cn" => l.starts_with("zh") || l == "chs" || l == "cn" || t.contains("中") || t.contains("简") || t.contains("双语"),
                        other => provider::normalize_lang_code(&l) == other,
                    }
                })
                .collect();
            results = matched;
        }
        let ranked = score_and_filter_candidates(q, results);
        let now = std::time::Instant::now();
        if self.retrieved_urls.len() >= MAX_RETRIEVED_URLS {
            crate::probe::trim_dashmap(&self.retrieved_urls, MAX_RETRIEVED_URLS / 4);
        }
        for c in &ranked {
            self.retrieved_urls.insert(c.download_url.clone(), now);
        }
        ranked
    }
}

fn is_extra_or_forced_title(lower: &str) -> bool {
    [
        "extras", "extra1", "extra2", "featurette", "behind the scenes", "making of",
        "deleted scene", "trailer", "teaser", "sample", ".forced", " forced", "[forced]",
        "花絮", "预告", "預告", "删减片段", "幕后",
    ]
    .iter()
    .any(|kw| lower.contains(kw))
}

fn extract_title_tokens(s: &str) -> (Vec<String>, Vec<char>) {
    let lower = s.to_lowercase();
    let ascii_words: Vec<String> = lower
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| {
            w.len() >= 2
                && !matches!(
                    *w,
                    "the" | "and" | "of" | "in" | "on" | "at" | "to" | "for" | "srt" | "ass" | "ssa" | "vtt"
                        | "chs" | "cht" | "eng" | "chi" | "zh" | "cn" | "en" | "1080p" | "720p" | "2160p"
                        | "bluray" | "web" | "dl" | "x264" | "x265" | "h264" | "h265" | "aac" | "dts" | "mkv" | "mp4"
                )
        })
        .map(String::from)
        .collect();
    let cjk_chars: Vec<char> = s
        .chars()
        .filter(|&c| ('\u{4E00}'..='\u{9FFF}').contains(&c) || ('\u{3400}'..='\u{4DBF}').contains(&c))
        .collect();
    (ascii_words, cjk_chars)
}

fn score_and_filter_candidates(q: &SubtitleQuery, mut results: Vec<SubtitleCandidate>) -> Vec<SubtitleCandidate> {
    let query_lower = format!("{} {}", q.filename, q.parsed_title).to_lowercase();
    let query_wants_extra = is_extra_or_forced_title(&query_lower);
    let q_sequel = query::extract_sequel_number(&q.parsed_title)
        .or_else(|| query::extract_sequel_number(&q.filename));
    let (q_ascii, q_cjk) = extract_title_tokens(&format!(
        "{} {}",
        q.parsed_title,
        q.english_title.as_deref().unwrap_or("")
    ));

    let mut has_non_wrong_episode = false;
    let mut wrong_episode_flags: Vec<bool> = Vec::with_capacity(results.len());
    let mut wrong_code_flags: Vec<bool> = Vec::with_capacity(results.len());

    for c in &mut results {
        let t_low = c.title.to_lowercase();
        let mut wrong_ep = false;
        let mut wrong_code = false;

        // 0. AV 番号严格核对（如搜索 FC2-PPV-4522222 时彻底剔除 FC2-PPV-623862 等错号）
        if let Some(q_code) = q.catalog_code.as_deref() {
            let q_flat = q_code.to_uppercase().replace(['-', '_', ' '], "");
            let t_flat = c.title.to_uppercase().replace(['-', '_', ' '], "");
            let exact_code = t_flat.contains(&q_flat)
                || q_flat
                    .strip_prefix("FC2PPV")
                    .is_some_and(|num| t_flat.contains("FC2") && t_flat.contains(num));
            if exact_code {
                c.score += 36;
            } else if let Some(c_code) = query::extract_catalog_code(&c.title)
                && !c_code.eq_ignore_ascii_case(q_code)
            {
                c.score -= 150;
                wrong_code = true;
            }
        }
        wrong_code_flags.push(wrong_code);

        // 1. 文件哈希 / 迅雷指纹命中最高加权
        if c.hash_matched {
            c.score += 45;
        }

        // 2. 剧集季/集精准核对（杜绝 S08E06 排在 S01E01 前面）
        if q.season.is_some() || q.episode.is_some() {
            let (cs, ce) = query::extract_season_episode(&c.title);
            match (q.season, q.episode, cs, ce) {
                (Some(qs), Some(qe), Some(s), Some(e)) => {
                    if s == qs && e == qe {
                        c.score += 36;
                    } else {
                        c.score -= 120;
                        wrong_ep = true;
                    }
                }
                (None, Some(qe), _, Some(e)) => {
                    if e == qe {
                        c.score += 24;
                    } else {
                        c.score -= 100;
                        wrong_ep = true;
                    }
                }
                (Some(qs), Some(qe), None, Some(e)) => {
                    if e == qe {
                        c.score += 12;
                    } else if qs == 1 {
                        c.score -= 80;
                        wrong_ep = true;
                    }
                }
                _ => {}
            }
        }
        if !wrong_ep {
            has_non_wrong_episode = true;
        }
        wrong_episode_flags.push(wrong_ep);

        // 3. 番剧/影视续集编号核对（如 鬼玩人6 vs 鬼玩人3）
        if let Some(qseq) = q_sequel
            && let Some(cseq) = query::extract_sequel_number(&c.title)
        {
            if cseq == qseq {
                c.score += 22;
            } else {
                c.score -= 55;
            }
        }

        // 4. 年份核对
        if let (Some(qy), Some(cy)) = (q.year, query::extract_year(&c.title)) {
            let diff = (qy - cy).abs();
            if diff == 0 {
                c.score += 14;
            } else if diff >= 2 {
                c.score -= 42;
            }
        }

        // 5. 时长贴合度（迅雷核心准确度指标：正片时长匹配加权，花絮/错版大幅降权）
        if let (Some(vdur), Some(sdur)) = (q.duration_ms, c.duration_ms)
            && vdur > 60_000
            && sdur > 0
        {
            let diff = (vdur - sdur).abs();
            let ratio = (sdur as f64) / (vdur as f64);
            if diff <= 15_000 {
                c.score += 32;
            } else if diff <= 60_000 {
                c.score += 18;
            } else if diff <= 180_000 {
                c.score += 6;
            } else if diff > 600_000 || !(0.45..=1.8).contains(&ratio) {
                c.score -= 55;
            }
        }

        // 6. 标题词元重叠度（提升精准片名命中，抑制无关杂项）
        if !c.hash_matched {
            let mut title_hits = 0usize;
            if !q_cjk.is_empty() {
                let cjk_hit = q_cjk.iter().filter(|&&ch| c.title.contains(ch)).count();
                if cjk_hit * 2 >= q_cjk.len() {
                    c.score += 16 + (cjk_hit.min(6) as i32) * 2;
                    title_hits += cjk_hit;
                } else if cjk_hit > 0 {
                    c.score += 4;
                    title_hits += cjk_hit;
                }
            }
            if !q_ascii.is_empty() {
                let ascii_hit = q_ascii.iter().filter(|w| t_low.contains(w.as_str())).count();
                if ascii_hit * 2 >= q_ascii.len() {
                    c.score += 14 + (ascii_hit.min(5) as i32) * 2;
                    title_hits += ascii_hit;
                } else if ascii_hit > 0 {
                    c.score += 4;
                    title_hits += ascii_hit;
                }
            }
            if title_hits == 0 && (!q_cjk.is_empty() || !q_ascii.is_empty()) {
                c.score -= 28;
            }
        }

        // 7. 版本 / 压制组 / 片源词元加权（BluRay / WEB-DL / SPARKS / CHD / CMCT 等）
        if !q.release_tokens.is_empty() {
            let mut rel_bonus = 0i32;
            for tok in &q.release_tokens {
                if t_low.contains(tok.as_str()) {
                    rel_bonus += 6;
                }
            }
            c.score += rel_bonus.min(18);
        }

        // 8. 惩罚花絮 / 预告 / 强制字幕（除非当前视频本身就是花絮/预告）
        if !query_wants_extra && is_extra_or_forced_title(&t_low) {
            c.score -= 48;
        }
    }

    // 彻底过滤明显属于其他番号的错误字幕，并在有正常季集候选时剔除其他季集字幕
    let mut filtered: Vec<SubtitleCandidate> = results
        .into_iter()
        .zip(wrong_episode_flags)
        .zip(wrong_code_flags)
        .filter_map(|((c, wrong_ep), wrong_code)| {
            if wrong_code || (has_non_wrong_episode && wrong_ep) {
                None
            } else {
                Some(c)
            }
        })
        .collect();

    filtered.sort_by_key(|a| std::cmp::Reverse(a.score));

    // 按下载链接去重（保留最高分条目）
    let mut seen_urls = std::collections::HashSet::new();
    filtered.retain(|c| seen_urls.insert(c.download_url.clone()));
    filtered
}

#[derive(Deserialize)]
pub struct SubtitleSearchQuery {
    pub filename: String,
    pub lang: Option<String>,
    pub q: Option<String>,
    pub mount: Option<String>,
    pub path: Option<String>,
    pub embedded_title: Option<String>,
}

pub async fn search_subtitles(
    user: AuthUser,
    State(core): State<CoreState>,
    State(subs): State<Arc<SubtitleManager>>,
    Query(q): Query<SubtitleSearchQuery>,
) -> Result<Json<serde_json::Value>, AppError> {
    let raw_lang = q.lang.as_deref().map(str::trim).unwrap_or("").to_ascii_lowercase();
    let langs = match raw_lang.as_str() {
        "" => vec!["zh-cn".into(), "zh".into(), "chs".into()],
        "zh-tw" | "cht" | "zht" => vec!["zh-tw".into(), "zh".into()],
        "zh-cn" | "zh" | "chs" | "cn" => vec!["zh-cn".into(), "zh".into(), "chs".into()],
        "all" => vec!["all".into(), "zh-cn".into(), "en".into(), "ja".into(), "ko".into()],
        other => {
            let norm = provider::normalize_lang_code(other);
            if norm.is_empty() {
                vec!["zh-cn".into(), "zh".into(), "chs".into()]
            } else {
                vec![norm]
            }
        }
    };
    let custom_q_opt = q.q.as_deref().map(str::trim).filter(|s| !s.is_empty());
    let (file_hash, os_moviehash, xunlei_cid, file_size, duration_ms) = if custom_q_opt.is_none()
        && let (Some(m), Some(p)) = (&q.mount, &q.path)
        && !m.is_empty()
        && !p.is_empty()
        && let Ok((_, full, _)) = core.mounts.resolve_for_user(m, p, &user.root_dir, user.readonly, user.can_access_hidden())
    {
        let (fp_fut, probe_fut) = (
            query::compute_file_fingerprints(&full),
            crate::probe::probe_file(&core.config.media.ffprobe_bin, &full, core.config.media.probe_workers),
        );
        let ((sh, os, xl, sz), probed) = tokio::join!(fp_fut, probe_fut);
        let dur = probed.ok().and_then(|info| {
            let secs = info.duration_sec;
            if secs.is_finite() && secs > 1.0 {
                Some((secs * 1000.0).round() as i64)
            } else {
                None
            }
        });
        (sh, os, xl, sz, dur)
    } else {
        (None, None, None, None, None)
    };
    let parent_name = if custom_q_opt.is_some() {
        None
    } else {
        q.path
            .as_deref()
            .and_then(|p| std::path::Path::new(p).parent())
            .and_then(|d| d.file_name())
            .and_then(|s| s.to_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
    };

    let mut parsed = query::parse_query(
        custom_q_opt.unwrap_or(&q.filename),
        parent_name,
        q.embedded_title.as_deref(),
        file_hash,
        os_moviehash,
        xunlei_cid,
        file_size,
        duration_ms,
        langs,
    );
    if let Some(custom_q) = custom_q_opt {
        parsed.filename = custom_q.to_string();
        parsed.parsed_title = custom_q.to_string();
        parsed.catalog_code = query::extract_catalog_code(custom_q);
        parsed.year = query::extract_year(custom_q);
        let (q_s, q_e) = query::extract_season_episode(custom_q);
        parsed.season = q_s;
        parsed.episode = q_e;
    }
    if let Some(code) = parsed.catalog_code.clone() {
        parsed.detected_title = Some(code);
    } else if let Some((imdb_id, resolved_title)) =
        query::resolve_imdb_meta_with_year(&subs.client, &parsed.parsed_title, parsed.year.map(|y| y as i64)).await
    {
        let is_bare_tt = resolved_title.eq_ignore_ascii_case(&imdb_id);
        let has_ascii_alpha = resolved_title.chars().any(|c| c.is_ascii_alphabetic());
        if !imdb_id.is_empty() {
            parsed.imdb_id = Some(imdb_id);
        }
        if !resolved_title.is_empty() && !is_bare_tt {
            parsed.detected_title = Some(resolved_title.clone());
            if has_ascii_alpha {
                parsed.english_title = Some(resolved_title);
            }
        }
    }
    // 中文/非英文片名未命中英文片名时，仅拉取一次迅雷结果同时用于标题反查与后续候选映射
    let mut prefetched_xunlei: Option<Vec<serde_json::Value>> = None;
    if parsed.english_title.is_none() && parsed.catalog_code.is_none() {
        let raw_xl = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            provider::XunleiProvider::fetch_raw_items(&subs.client, &parsed, 4, false),
        )
        .await
        .unwrap_or_default();
        let probed = provider::XunleiProvider::titles_from_raw(&raw_xl);
        prefetched_xunlei = Some(raw_xl);
        for cand_title in probed.into_iter().take(6) {
            if let Some((opt_tt, canonical_title)) =
                query::infer_authoritative_title(&subs.client, &cand_title).await
            {
                if let Some(tt) = opt_tt
                    && parsed.imdb_id.is_none()
                {
                    parsed.imdb_id = Some(tt);
                }
                if !canonical_title.is_empty() {
                    if parsed.detected_title.is_none() {
                        parsed.detected_title = Some(canonical_title.clone());
                    }
                    if canonical_title.chars().any(|c| c.is_ascii_alphabetic())
                        && parsed.english_title.is_none()
                    {
                        parsed.english_title = Some(canonical_title);
                    }
                }
                if parsed.imdb_id.is_some() || parsed.english_title.is_some() {
                    break;
                }
            }
        }
    }
    let items = subs.search_all(&parsed, prefetched_xunlei).await;
    if parsed.detected_title.is_none() {
        for cand in items.iter().filter(|c| c.hash_matched).take(4) {
            if let Some((opt_tt, canonical_title)) =
                query::infer_authoritative_title(&subs.client, &cand.title).await
            {
                parsed.detected_title = Some(canonical_title.clone());
                if let Some(tt) = opt_tt {
                    if parsed.imdb_id.is_none() {
                        parsed.imdb_id = Some(tt);
                    }
                    if parsed.english_title.is_none() {
                        parsed.english_title = Some(canonical_title);
                    }
                }
                break;
            }
        }
    }
    Ok(Json(serde_json::json!({ "query": parsed, "items": items })))
}

#[derive(Deserialize)]
pub struct ExtractSubQuery { pub mount: String, pub path: String, pub index: usize, #[serde(default)] pub shift: f64 }

/// 按需从 MKV/MP4 抽取内封字幕轨并支持实时时间轴偏移（供网页端与 DLNA 外挂投屏共用）
pub async fn extract_embedded_subtitle(
    user: AuthUser,
    State(core): State<CoreState>,
    Query(q): Query<ExtractSubQuery>,
) -> Result<Response, AppError> {
    fn extract_sem() -> &'static tokio::sync::Semaphore {
        static SEM: std::sync::OnceLock<tokio::sync::Semaphore> = std::sync::OnceLock::new();
        SEM.get_or_init(|| tokio::sync::Semaphore::new(3))
    }
    let (_, full, _) = core.mounts.resolve_for_user(&q.mount, &q.path, &user.root_dir, user.readonly, user.can_access_hidden())?;
    let _permit = extract_sem().acquire().await.map_err(|e| AppError::Internal(e.to_string()))?;
    let check_p = full.clone();
    if tokio::task::spawn_blocking(move || crate::probe::is_disallowed_media_playlist(&check_p))
        .await
        .unwrap_or(false)
    {
        return Err(AppError::Forbidden("不支持该媒体播放列表格式".into()));
    }
    let mut cmd = Command::new(&core.config.media.ffmpeg_bin);
    cmd.kill_on_drop(true)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .args(["-v", "error", "-protocol_whitelist", "file,pipe", "-i"])
        .arg(&full)
        .args(["-map", &format!("0:{}", q.index), "-f", "webvtt", "pipe:1"]);
    crate::apply_subprocess_priority(&mut cmd, crate::SubprocessPriority::ForegroundLow);
    let mut child = cmd.spawn().map_err(|e| AppError::Internal(e.to_string()))?;
    let stdout = child.stdout.take().ok_or_else(|| AppError::Internal("ffmpeg stdout unavailable".into()))?;
    let read_res = tokio::time::timeout(std::time::Duration::from_secs(20), async {
        use tokio::io::AsyncReadExt;
        let mut buf = Vec::new();
        let mut limited = stdout.take((MAX_SUBTITLE_DOWNLOAD_BYTES + 1) as u64);
        limited.read_to_end(&mut buf).await.map_err(|e| AppError::Internal(e.to_string()))?;
        let status = child.wait().await.map_err(|e| AppError::Internal(e.to_string()))?;
        Ok::<_, AppError>((status, buf))
    })
    .await
    .map_err(|_| AppError::BadRequest("抽取内封字幕超时".into()))??;
    let (status, buf) = read_res;
    if !status.success() { return Err(AppError::BadRequest("Failed to extract subtitle track".into())); }
    if buf.len() > MAX_SUBTITLE_DOWNLOAD_BYTES {
        return Err(AppError::BadRequest("内封字幕体积超出 15MB 上限".into()));
    }
    let text = transform::normalize_to_utf8(&buf);
    let shifted = if q.shift.abs() > 0.01 { transform::shift_vtt_or_srt(&text, q.shift) } else { text };
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/vtt; charset=utf-8")
        .body(Body::from(shifted))
        .map_err(|e| AppError::Internal(e.to_string()))
}

#[derive(Deserialize)]
pub struct ExternalSubQuery {
    pub mount: String,
    pub path: String,
    #[serde(default)]
    pub shift: f64,
    #[serde(default)]
    pub vtt: String,
}

/// 读取外挂字幕（自动转 UTF-8 + 实时时间轴偏移重写，可选直接输出 WebVTT）
pub async fn serve_external_subtitle(
    user: AuthUser,
    State(core): State<CoreState>,
    Query(q): Query<ExternalSubQuery>,
) -> Result<Response, AppError> {
    let (_, full, _) = core.mounts.resolve_for_user(&q.mount, &q.path, &user.root_dir, user.readonly, user.can_access_hidden())?;
    let ext = full.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    if !matches!(ext.as_str(), "srt" | "ass" | "ssa" | "vtt" | "sub") {
        return Err(AppError::BadRequest("不支持的字幕文件格式".into()));
    }
    let meta = tokio::fs::metadata(&full).await?;
    if meta.len() > MAX_SUBTITLE_DOWNLOAD_BYTES as u64 {
        return Err(AppError::BadRequest("字幕文件超过 15MB 限制".into()));
    }
    let raw = tokio::fs::read(&full).await?;
    if ext == "sub" && raw.iter().take(4096).any(|&b| b == 0) {
        return Err(AppError::BadRequest("不支持二进制 VobSub (.sub) 字幕".into()));
    }
    let text = transform::normalize_to_utf8(&raw);
    if q.vtt == "1" || q.vtt.eq_ignore_ascii_case("true") {
        let mut vtt_text = transform::to_webvtt(&core.config.media.ffmpeg_bin, &text, &ext).await?;
        if q.shift.abs() > 0.01 {
            vtt_text = transform::shift_vtt_or_srt(&vtt_text, q.shift);
        }
        return Ok(Response::builder().status(StatusCode::OK).header(header::CONTENT_TYPE, "text/vtt; charset=utf-8").body(Body::from(vtt_text)).unwrap());
    }
    let shifted = if q.shift.abs() > 0.01 { transform::shift_vtt_or_srt(&text, q.shift) } else { text };
    Ok(Response::builder().status(StatusCode::OK).header(header::CONTENT_TYPE, "text/plain; charset=utf-8").body(Body::from(shifted)).unwrap())
}

#[derive(Deserialize)]
pub struct ApplySubtitleReq {
    pub download_url: String,
    #[serde(default)]
    pub mount: String,
    #[serde(default)]
    pub video_path: String,
    #[serde(default)]
    pub lang: String,
    #[serde(default)]
    pub format: String,
    pub save_beside_video: Option<bool>,
    #[serde(default)]
    pub shift: f64,
}

/// 下载/加载在线或离线库字幕，统一转 UTF-8 并可选保存为视频同目录外挂字幕
pub async fn apply_subtitle(
    user: AuthUser,
    State(core): State<CoreState>,
    State(subs): State<Arc<SubtitleManager>>,
    Json(req): Json<ApplySubtitleReq>,
) -> Result<Json<serde_json::Value>, AppError> {
    if !subs.is_retrieved_url_allowed(&req.download_url) {
        return Err(AppError::Forbidden("仅允许加载本次检索返回的字幕地址，请重新搜索字幕".into()));
    }
    let _permit = subs.apply_sem.acquire().await.map_err(|e| AppError::Internal(e.to_string()))?;
    let raw_bytes = fetch_subtitle_bytes(&core, &subs, &req.download_url).await?;
    let gunzipped = maybe_gunzip(&req.download_url, raw_bytes).await;
    let (plain_bytes, extracted_ext) = maybe_extract_archive(&core.config.media.sevenzip_bin, gunzipped, &req.lang).await;
    if plain_bytes.is_empty() {
        return Err(AppError::BadRequest("字幕压缩包解析失败或不支持该加密格式，请选择其他候选字幕".into()));
    }
    let text = transform::normalize_to_utf8_for_lang(&plain_bytes, &req.lang);
    if !transform::verify_cue_language(&text, &req.lang) {
        return Err(AppError::BadRequest(
            "该字幕正文实际语种与所选目标语言不符，已自动拦截，请选择其他候选字幕".into(),
        ));
    }
    let req_ext = req.format.to_lowercase();
    let ext = match extracted_ext.as_deref().unwrap_or(req_ext.as_str()) {
        "ass" | "ssa" | "vtt" | "srt" => extracted_ext.unwrap_or(req_ext),
        _ => "srt".into(),
    };
    let mut vtt_content = transform::to_webvtt(&core.config.media.ffmpeg_bin, &text, &ext).await?;
    let has_shift = req.shift.abs() > 0.01;
    if has_shift {
        vtt_content = transform::shift_vtt_or_srt(&vtt_content, req.shift);
    }
    let (save_ext, save_body) = if has_shift && (ext == "ass" || ext == "ssa") {
        ("vtt".to_string(), vtt_content.clone())
    } else if has_shift {
        (ext.clone(), transform::shift_vtt_or_srt(&text, req.shift))
    } else {
        (ext.clone(), text)
    };

    let should_save = req.save_beside_video.unwrap_or(core.config.subtitles.auto_save_beside_video);
    let mut saved_path: Option<String> = None;

    if should_save
        && !req.mount.is_empty()
        && !req.video_path.is_empty()
        && let Ok((mount, _, video_full, clean_rel)) = core.mounts.resolve_logical_leaf_for_user(&req.mount, &req.video_path, &user.root_dir, user.readonly, user.can_access_hidden())
        && !mount.readonly
        && !clean_rel.is_empty()
        && tokio::fs::metadata(&video_full).await.is_ok_and(|m| m.is_file())
    {
        let stem = video_full.file_stem().and_then(|s| s.to_str()).unwrap_or("subtitle");
        let lang_tag = req.lang.chars().filter(|c| c.is_ascii_alphanumeric()).take(8).collect::<String>();
        let suffix = if lang_tag.is_empty() { "sub".to_string() } else { lang_tag };
        let sub_name = format!("{stem}.{suffix}.{save_ext}");
        let rel_dir = std::path::Path::new(&clean_rel)
            .parent()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default();
        let sub_rel = if rel_dir.is_empty() {
            sub_name.clone()
        } else {
            format!("{rel_dir}/{sub_name}")
        };
        if let Ok((_, _, target, _)) = core.mounts.resolve_logical_leaf_for_user(&req.mount, &sub_rel, &user.root_dir, user.readonly, user.can_access_hidden()) {
            let is_symlink_target = tokio::fs::symlink_metadata(&target)
                .await
                .is_ok_and(|m| m.file_type().is_symlink());
            if !is_symlink_target
                && let Some(parent) = target.parent()
            {
                let tmp = parent.join(format!(".korafs_sub_tmp_{}.{}", uuid::Uuid::new_v4().simple(), save_ext));
                if tokio::fs::write(&tmp, save_body.as_bytes()).await.is_ok() {
                    if tokio::fs::rename(&tmp, &target).await.is_ok() {
                        core.emit_fs_change(&target);
                        saved_path = Some(sub_rel);
                    } else {
                        let _ = tokio::fs::remove_file(&tmp).await;
                    }
                }
            }
        }
    }

    Ok(Json(serde_json::json!({
        "saved_path": saved_path,
        "format": save_ext,
        "vtt_content": vtt_content,
    })))
}


const MAX_SUBTITLE_DOWNLOAD_BYTES: usize = 15 * 1024 * 1024;

pub(crate) async fn validate_public_http_url(raw_url: &str) -> Result<(), AppError> {
    let parsed = reqwest::Url::parse(raw_url)
        .map_err(|_| AppError::Forbidden("非法外部字幕链接".into()))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(AppError::Forbidden("仅允许 http/https 外部字幕链接".into()));
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(AppError::Forbidden("禁止携带认证信息的外部字幕链接".into()));
    }
    let host = parsed
        .host_str()
        .ok_or_else(|| AppError::Forbidden("外部字幕链接缺少主机名".into()))?
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if korafs_core::net::is_forbidden_hostname(&host) {
        return Err(AppError::Forbidden("禁止访问内网或本地地址".into()));
    }
    let bare_host = host.strip_prefix('[').and_then(|s| s.strip_suffix(']')).unwrap_or(&host);
    if let Ok(ip) = bare_host.parse::<std::net::IpAddr>() {
        if is_non_public_ip(ip) {
            return Err(AppError::Forbidden("禁止访问内网或保留 IP 地址".into()));
        }
        return Ok(());
    }
    let port = parsed.port_or_known_default().unwrap_or(80);
    let addrs = tokio::net::lookup_host((bare_host, port))
        .await
        .map_err(|_| AppError::BadRequest("外部字幕域名解析失败".into()))?;
    let mut resolved_any = false;
    for addr in addrs {
        resolved_any = true;
        if is_non_public_ip(addr.ip()) {
            return Err(AppError::Forbidden("外部字幕域名解析到受限内网地址，已拦截".into()));
        }
    }
    if !resolved_any {
        return Err(AppError::BadRequest("外部字幕域名无有效解析记录".into()));
    }
    Ok(())
}

async fn fetch_public_bytes(
    client: &reqwest::Client,
    url: &str,
    ua: Option<&str>,
    referer: Option<&str>,
) -> Result<Vec<u8>, AppError> {
    let mut current_url = url.to_string();
    let mut current_referer = referer.map(|s| s.to_string());
    for _hop in 0..=5 {
        validate_public_http_url(&current_url).await?;
        let mut req = client.get(&current_url);
        if let Some(u) = ua {
            req = req.header("User-Agent", u);
        }
        if let Some(ref r) = current_referer {
            req = req.header("Referer", r);
        }
        let mut resp = req.send().await.map_err(|e| AppError::Internal(e.without_url().to_string()))?;
        if resp.status().is_redirection() {
            let Some(loc) = resp.headers().get(reqwest::header::LOCATION).and_then(|v| v.to_str().ok()) else {
                return Err(AppError::BadRequest("外部字幕重定向缺少目标地址".into()));
            };
            let base = reqwest::Url::parse(&current_url)
                .map_err(|_| AppError::Forbidden("非法外部字幕链接".into()))?;
            let next = base
                .join(loc.trim())
                .map_err(|_| AppError::Forbidden("非法外部字幕重定向地址".into()))?;
            let same_origin = base.scheme() == next.scheme()
                && base.host_str() == next.host_str()
                && base.port_or_known_default() == next.port_or_known_default();
            let downgraded = base.scheme() == "https" && next.scheme() == "http";
            if same_origin && !downgraded {
                current_referer = Some(current_url);
            } else {
                current_referer = None;
            }
            current_url = next.to_string();
            continue;
        }
        if !resp.status().is_success() {
            return Err(AppError::BadRequest(format!(
                "外部字幕下载失败 (HTTP {})",
                resp.status().as_u16()
            )));
        }
        if let Some(cl) = resp.content_length()
            && cl > MAX_SUBTITLE_DOWNLOAD_BYTES as u64
        {
            return Err(AppError::BadRequest("字幕文件体积超过 15MB 限制".into()));
        }
        // 流式分块读取并实时强制 15MB 上限，防止恶意 chunked 流打爆内存
        let mut out = Vec::new();
        while let Some(chunk) = resp.chunk().await.map_err(|e| AppError::Internal(e.without_url().to_string()))? {
            if out.len().saturating_add(chunk.len()) > MAX_SUBTITLE_DOWNLOAD_BYTES {
                return Err(AppError::BadRequest("字幕文件体积超过 15MB 限制".into()));
            }
            out.extend_from_slice(&chunk);
        }
        return Ok(out);
    }
    Err(AppError::BadRequest("外部字幕重定向次数过多".into()))
}

async fn fetch_subtitle_bytes(core: &CoreState, subs: &SubtitleManager, url: &str) -> Result<Vec<u8>, AppError> {
    if let Some(rel) = url.strip_prefix("local://") {
        let fname = std::path::Path::new(rel).file_name().ok_or_else(|| AppError::Forbidden("Invalid local subtitle name".into()))?;
        let fname_str = fname.to_string_lossy().to_ascii_lowercase();
        let valid_ext = fname_str.ends_with(".srt")
            || fname_str.ends_with(".vtt")
            || fname_str.ends_with(".ass")
            || fname_str.ends_with(".ssa")
            || fname_str.ends_with(".sub");
        if !valid_ext {
            return Err(AppError::Forbidden("仅允许加载标准字幕文件扩展名".into()));
        }
        for root in &subs.local_roots {
            let p = root.join(fname);
            let Ok(meta) = tokio::fs::symlink_metadata(&p).await else { continue };
            if meta.file_type().is_symlink() || !meta.is_file() {
                continue;
            }
            if meta.len() > MAX_SUBTITLE_DOWNLOAD_BYTES as u64 {
                return Err(AppError::BadRequest("本地字幕文件体积超过上限（15 MiB）".into()));
            }
            let Ok(canon_root) = tokio::fs::canonicalize(root).await else { continue };
            let Ok(canon_p) = tokio::fs::canonicalize(&p).await else { continue };
            if canon_p.starts_with(&canon_root) {
                return Ok(tokio::fs::read(&canon_p).await?);
            }
        }
        return Err(AppError::NotFound("Local subtitle not found".into()));
    }
    if let Some(file_id) = url.strip_prefix("opensubtitles://") {
        let api_key = core.config.subtitles.providers.iter().find_map(|p| match p {
            SubtitleProviderConfig::Opensubtitles { api_key, .. } if !api_key.is_empty() => Some(api_key.clone()),
            _ => None,
        }).ok_or_else(|| AppError::BadRequest("OpenSubtitles API key not configured".into()))?;
        let dl_resp = subs.client
            .post("https://api.opensubtitles.com/api/v1/download")
            .header("Api-Key", api_key)
            .header("User-Agent", korafs_core::build_info::USER_AGENT)
            .json(&serde_json::json!({ "file_id": file_id.parse::<i64>().unwrap_or(0) }))
            .send().await.map_err(|e| AppError::Internal(e.without_url().to_string()))?;
        let dl_meta: serde_json::Value = read_json_bounded(dl_resp, 2 * 1024 * 1024).await.map_err(AppError::Internal)?;
        let dl_link = dl_meta["link"].as_str().ok_or_else(|| AppError::BadRequest("No OpenSubtitles download link".into()))?;
        return fetch_public_bytes(&subs.client, dl_link, None, None).await;
    }
    if let Some(sub_id) = url.strip_prefix("assrt://") {
        let token = core
            .config
            .subtitles
            .providers
            .iter()
            .find_map(|p| match p {
                SubtitleProviderConfig::Assrt { token, .. } if !token.trim().is_empty() => {
                    Some(token.trim().to_string())
                }
                _ => None,
            })
            .ok_or_else(|| AppError::BadRequest("Assrt Token 未配置".into()))?;
        let detail_resp = subs
            .client
            .get("https://api.assrt.net/v1/sub/detail")
            .query(&[("token", token.as_str()), ("id", sub_id)])
            .send()
            .await
            .map_err(|e| AppError::Internal(e.without_url().to_string()))?;
        let detail: serde_json::Value = read_json_bounded(detail_resp, 2 * 1024 * 1024).await.map_err(AppError::Internal)?;
        let sub_obj = &detail["sub"]["subs"][0];
        let direct_url = sub_obj["filelist"]
            .as_array()
            .and_then(|arr| {
                arr.iter().find_map(|f| {
                    let fnm = f["f"].as_str().unwrap_or("").to_lowercase();
                    if fnm.ends_with(".srt") || fnm.ends_with(".ass") || fnm.ends_with(".vtt") {
                        f["url"].as_str()
                    } else {
                        None
                    }
                })
            })
            .or_else(|| {
                let u = sub_obj["url"].as_str().unwrap_or("");
                if u.contains(".srt") || u.contains(".ass") || u.contains(".vtt") {
                    Some(u)
                } else {
                    None
                }
            })
            .ok_or_else(|| AppError::BadRequest("仅支持直链字幕".into()))?;
        return fetch_public_bytes(&subs.client, direct_url, None, None).await;
    }
    let browser_ua = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 Chrome/124.0 Safari/537.36";
    if let Some(detail_url) = url.strip_prefix("subhd://") {
        let html_bytes = fetch_public_bytes(&subs.client, detail_url, Some(browser_ua), None).await?;
        let html = String::from_utf8_lossy(&html_bytes).into_owned();
        static DOWN_RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
        let down_re = DOWN_RE.get_or_init(|| {
            regex::Regex::new(r#"(?i)(?:href|data-url|url)\s*[:=]\s*["']((?:https?://[^"']+)?(?:/down/[^"']+|[^"']+\.(?:srt|ass|ssa|vtt|zip|rar|7z)))["']"#).unwrap()
        });
        let dl_raw = down_re.captures(&html).and_then(|c| c.get(1)).map(|m| m.as_str().to_string())
            .ok_or_else(|| AppError::BadRequest("未能从 SubHD 页面提取字幕下载地址".into()))?;
        let final_url = if dl_raw.starts_with("http") {
            dl_raw
        } else if dl_raw.starts_with('/') {
            format!("https://subhd.tv{dl_raw}")
        } else {
            format!("https://subhd.tv/{dl_raw}")
        };
        return fetch_public_bytes(&subs.client, &final_url, Some(browser_ua), Some(detail_url)).await;
    }
    if url.starts_with("https://") || url.starts_with("http://") {
        let safe_url = provider::encode_raw_url_path(url);
        let ua = if safe_url.contains("subtitlecat.com") || safe_url.contains("geilijiasu.com") || safe_url.contains("xunlei.com") {
            "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 Chrome/124.0 Safari/537.36"
        } else {
            "TemporaryUserAgent"
        };
        return fetch_public_bytes(&subs.client, &safe_url, Some(ua), None).await;
    }
    Err(AppError::BadRequest("Unsupported subtitle URL scheme".into()))
}

async fn maybe_gunzip(url: &str, bytes: Vec<u8>) -> Vec<u8> {
    let is_gz = url.ends_with(".gz") || bytes.starts_with(&[0x1f, 0x8b]);
    if !is_gz {
        return bytes;
    }
    // 移交所有权并在失败时退回原字节，避免预克隆 15 MiB
    match tokio::task::spawn_blocking(move || {
        use std::io::Read;
        let dec = flate2::read::GzDecoder::new(&bytes[..]);
        let mut limited = dec.take((MAX_SUBTITLE_DOWNLOAD_BYTES + 1) as u64);
        let mut out = Vec::new();
        if limited.read_to_end(&mut out).is_ok()
            && !out.is_empty()
            && out.len() <= MAX_SUBTITLE_DOWNLOAD_BYTES
        {
            Ok(out)
        } else {
            Err(bytes)
        }
    })
    .await
    {
        Ok(Ok(decompressed)) => decompressed,
        Ok(Err(orig)) => orig,
        Err(_) => Vec::new(),
    }
}

async fn maybe_extract_archive(sevenzip_bin: &str, bytes: Vec<u8>, target_lang: &str) -> (Vec<u8>, Option<String>) {
    let is_zip = bytes.starts_with(b"PK\x03\x04");
    let is_rar = bytes.starts_with(b"Rar!");
    let is_7z = bytes.starts_with(&[0x37, 0x7A, 0xBC, 0xAF, 0x27, 0x1C]);
    if !is_zip && !is_rar && !is_7z {
        return (bytes, None);
    }

    let tmp_base = std::env::temp_dir().join(format!("korafs-sub-{}", uuid::Uuid::new_v4()));
    let out_dir = tmp_base.join("out");
    if tokio::fs::create_dir_all(&out_dir).await.is_err() {
        return (Vec::new(), None);
    }
    struct TmpDirGuard(PathBuf);
    impl Drop for TmpDirGuard {
        fn drop(&mut self) {
            let d = std::mem::take(&mut self.0);
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                handle.spawn_blocking(move || {
                    let _ = std::fs::remove_dir_all(&d);
                });
            } else {
                let _ = std::fs::remove_dir_all(&d);
            }
        }
    }
    let _guard = TmpDirGuard(tmp_base.clone());

    let ext = if is_rar { "rar" } else if is_7z { "7z" } else { "zip" };
    let arc_path = tmp_base.join(format!("sub.{ext}"));
    if tokio::fs::write(&arc_path, &bytes).await.is_err() {
        return (Vec::new(), None);
    }

    // 1. 解包前通过 7z l -slt 预检：拦截穿越路径、软/硬链接、条目炸弹与缺少/超大 Size 的体积炸弹（<= 32 MiB）
    let mut probe_cmd = Command::new(sevenzip_bin);
    probe_cmd
        .kill_on_drop(true)
        .stdin(std::process::Stdio::null())
        .args(["l", "-slt", "-ba", "-y", "-p", "--"])
        .arg(&arc_path);
    let probe_ok = match tokio::time::timeout(std::time::Duration::from_secs(5), probe_cmd.output()).await {
        Ok(Ok(out)) if out.status.success() => {
            let stdout = String::from_utf8_lossy(&out.stdout);
            let mut entries = 0usize;
            let mut total_sz = 0u64;
            let mut safe = true;
            let mut cur_is_dir = false;
            let mut cur_has_size = false;
            let mut saw_entry = false;
            for line in stdout.lines() {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    if saw_entry && !cur_is_dir && !cur_has_size {
                        safe = false;
                        break;
                    }
                    saw_entry = false;
                    cur_is_dir = false;
                    cur_has_size = false;
                    continue;
                }
                if let Some(p) = line.strip_prefix("Path = ").map(str::trim) {
                    if saw_entry && !cur_is_dir && !cur_has_size {
                        safe = false;
                        break;
                    }
                    saw_entry = true;
                    cur_is_dir = false;
                    cur_has_size = false;
                    entries += 1;
                    if entries > 500 || !korafs_core::sandbox::is_safe_archive_entry_path(p) {
                        safe = false;
                        break;
                    }
                } else if let Some(folder) = line.strip_prefix("Folder = ").map(str::trim) {
                    cur_is_dir = folder == "+";
                } else if let Some(sz_raw) = line.strip_prefix("Size = ").map(str::trim) {
                    let Some(sz) = sz_raw.parse::<u64>().ok() else {
                        safe = false;
                        break;
                    };
                    cur_has_size = true;
                    total_sz = total_sz.saturating_add(sz);
                    if total_sz > 32 * 1024 * 1024 {
                        safe = false;
                        break;
                    }
                } else if let Some(attr) = line.strip_prefix("Attributes = ").map(str::trim) {
                    if attr.contains('l') || attr.contains('L') {
                        safe = false;
                        break;
                    }
                    if attr.starts_with('D') || attr.starts_with('d') {
                        cur_is_dir = true;
                    }
                } else if line.starts_with("Symbolic Link = ") || line.starts_with("Hard Link = ") {
                    safe = false;
                    break;
                }
            }
            if safe && saw_entry && !cur_is_dir && !cur_has_size {
                safe = false;
            }
            safe
        }
        _ => false,
    };
    if !probe_ok {
        return (Vec::new(), None);
    }

    let mut ext_cmd = Command::new(sevenzip_bin);
    ext_cmd
        .kill_on_drop(true)
        .stdin(std::process::Stdio::null())
        .arg("x")
        .arg("-y")
        .arg("-p")
        .arg(format!("-o{}", out_dir.display()))
        .arg("--")
        .arg(&arc_path)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    let extracted = tokio::time::timeout(std::time::Duration::from_secs(10), ext_cmd.status())
        .await
        .ok()
        .and_then(|r| r.ok())
        .map(|st| st.success())
        .unwrap_or(false);

    let mut best: Option<(i32, Vec<u8>, String)> = None;
    let canon_out = tokio::fs::canonicalize(&out_dir).await.unwrap_or_else(|_| out_dir.clone());
    if extracted {
        let mut stack = vec![canon_out.clone()];
        let prefer_tw = target_lang.eq_ignore_ascii_case("zh-tw");
        while let Some(dir) = stack.pop() {
            if let Ok(mut rd) = tokio::fs::read_dir(&dir).await {
                while let Ok(Some(ent)) = rd.next_entry().await {
                    let path = ent.path();
                    // 严格使用 symlink_metadata 拦截任何软链接，杜绝读取宿主机文件
                    let Ok(meta) = tokio::fs::symlink_metadata(&path).await else {
                        continue;
                    };
                    if meta.file_type().is_symlink() {
                        continue;
                    }
                    let Ok(canon) = tokio::fs::canonicalize(&path).await else {
                        continue;
                    };
                    if !canon.starts_with(&canon_out) {
                        continue;
                    }
                    if meta.is_dir() {
                        stack.push(canon);
                        continue;
                    }
                    if !meta.is_file() || meta.len() > MAX_SUBTITLE_DOWNLOAD_BYTES as u64 {
                        continue;
                    }
                    let fname = canon.file_name().and_then(|n| n.to_str()).unwrap_or("").to_lowercase();
                    let sub_ext = if fname.ends_with(".ass") {
                        "ass"
                    } else if fname.ends_with(".ssa") {
                        "ssa"
                    } else if fname.ends_with(".srt") {
                        "srt"
                    } else if fname.ends_with(".vtt") {
                        "vtt"
                    } else {
                        continue;
                    };
                    if let Ok(data) = tokio::fs::read(&canon).await
                        && !data.is_empty()
                    {
                        let mut score = 0i32;
                        if sub_ext == "ass" { score += 10; }
                        else if sub_ext == "srt" { score += 8; }
                        if prefer_tw {
                            if fname.contains("cht") || fname.contains("繁") || fname.contains("zh-tw") { score += 25; }
                        } else if fname.contains("chs") || fname.contains("简") || fname.contains("zh-cn") || fname.contains(".sc.") {
                            score += 25;
                        }
                        if fname.contains("双语") || fname.contains("中英") { score += 8; }
                        if best.as_ref().is_none_or(|(b, _, _)| score > *b) {
                            best = Some((score, data, sub_ext.to_string()));
                        }
                    }
                }
            }
        }
    }

    best.map(|(_, d, e)| (d, Some(e))).unwrap_or_else(|| (Vec::new(), None))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn non_public_ip_classifier_blocks_internal_ranges() {
        for addr in [
            "127.0.0.1",
            "10.0.0.1",
            "172.16.0.1",
            "192.168.1.10",
            "169.254.169.254",
            "100.64.0.1",
            "0.0.0.0",
            "::1",
            "fc00::1",
            "fe80::1",
            "::ffff:127.0.0.1",
        ] {
            let ip: std::net::IpAddr = addr.parse().unwrap();
            assert!(is_non_public_ip(ip), "expected non-public IP: {addr}");
        }
        assert!(!is_non_public_ip("8.8.8.8".parse().unwrap()));
        assert!(!is_non_public_ip("1.1.1.1".parse().unwrap()));
    }

    #[tokio::test]
    async fn validate_public_http_url_blocks_ssrf_targets() {
        for bad in [
            "file:///etc/passwd",
            "ftp://example.com/a.srt",
            "http://user:pass@8.8.8.8/a.srt",
            "http://localhost:8080/api",
            "http://127.0.0.1:8080/api",
            "http://169.254.169.254/latest/meta-data/",
            "http://10.0.0.5/internal",
            "http://192.168.1.1/admin",
            "http://service.internal/x",
            "http://printer.local/x",
        ] {
            assert!(
                validate_public_http_url(bad).await.is_err(),
                "expected SSRF block for URL: {bad}"
            );
        }
        assert!(validate_public_http_url("https://8.8.8.8/sub.srt").await.is_ok());
    }
}

#[cfg(test)]
mod scoring_tests {
    use super::*;

    fn mk_cand(provider: &str, title: &str, score: i32, duration_ms: Option<i64>, hash_matched: bool) -> SubtitleCandidate {
        SubtitleCandidate {
            id: title.to_string(),
            provider: provider.to_string(),
            title: title.to_string(),
            lang: "zh-cn".to_string(),
            format: "srt".to_string(),
            score,
            download_url: format!("https://example.com/{title}"),
            duration_ms,
            hash_matched,
        }
    }

    #[test]
    fn filters_wrong_tv_episode_and_ranks_exact_episode_first() {
        let q = query::parse_query(
            "Game.of.Thrones.S01E01.1080p.BluRay.mkv",
            None,
            None,
            None,
            None,
            None,
            None,
            Some(3_625_000),
            vec!["zh-cn".into()],
        );
        let cands = vec![
            mk_cand("subtitlecat", "Game Of Thrones S08E06 The Iron Throne [简中]", 140, None, false),
            mk_cand("subtitlecat", "Game of Thrones S02E05 [简中]", 140, None, false),
            mk_cand("xunlei", "权力的游戏第一季 Game of Thrones S01E01.ass", 150, Some(3_625_680), false),
        ];
        let ranked = score_and_filter_candidates(&q, cands);
        assert_eq!(ranked.len(), 1);
        assert!(ranked[0].title.contains("S01E01"));
    }

    #[test]
    fn demotes_extras_and_wrong_sequel() {
        let q = query::parse_query(
            "鬼玩人6：炼狱.mp4",
            None,
            None,
            None,
            None,
            None,
            None,
            Some(5_400_000),
            vec!["zh-cn".into()],
        );
        let cands = vec![
            mk_cand("xunlei", "鬼玩人3(1992).ass", 150, Some(4_800_000), false),
            mk_cand("subtitlecat", "Army of Darkness (1992) 1080p.eng.forced [简中]", 145, None, false),
            mk_cand("xunlei", "鬼玩人6：炼狱 evil dead burn - itunes.ass", 150, Some(5_402_000), false),
        ];
        let ranked = score_and_filter_candidates(&q, cands);
        assert!(ranked[0].title.contains("鬼玩人6：炼狱"));
    }

    #[test]
    fn filters_wrong_av_catalog_codes() {
        let q = query::parse_query(
            "FC2-PPV-4522222.mp4",
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            vec!["zh-cn".into()],
        );
        let cands = vec![
            mk_cand("xunlei", "FC2 PPV 623862 .srt", 160, None, false),
            mk_cand("xunlei", "FC2 PPV 906670.srt", 160, None, false),
            mk_cand("subtitlecat", "FC2-PPV-4522222 WhisperjavDS [简中]", 130, None, false),
        ];
        let ranked = score_and_filter_candidates(&q, cands);
        assert_eq!(ranked.len(), 1);
        assert!(ranked[0].title.contains("4522222"));
    }
}
