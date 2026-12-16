pub mod provider;
pub mod query;
pub mod transform;

use axum::{body::Body, extract::{Query, State}, http::{header, StatusCode}, response::Response, Json};
use korafs_auth::jwt::AuthUser;
use korafs_core::config::{SubtitleProviderConfig, SubtitlesConfig};
use korafs_core::context::CoreState;
use korafs_core::error::AppError;
use provider::{build_providers, SubtitleCandidate, SubtitleProvider};
use query::SubtitleQuery;
use serde::Deserialize;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;

pub struct SubtitleManager {
    providers: Vec<Arc<dyn SubtitleProvider>>,
    local_roots: Vec<PathBuf>,
    client: reqwest::Client,
}

impl SubtitleManager {
    pub fn new(cfg: &SubtitlesConfig) -> Self {
        let (providers, local_roots) = build_providers(&cfg.providers);
        let client = reqwest::Client::builder().timeout(std::time::Duration::from_secs(15)).redirect(reqwest::redirect::Policy::none()).build().unwrap_or_default();
        Self { providers, local_roots, client }
    }

    pub async fn search_all(&self, q: &SubtitleQuery) -> Vec<SubtitleCandidate> {
        let mut handles = Vec::new();
        for p in &self.providers {
            let (p, q) = (p.clone(), q.clone());
            handles.push(tokio::spawn(async move { p.search(&q).await.unwrap_or_default() }));
        }
        let mut results = Vec::new();
        for h in handles {
            if let Ok(mut list) = h.await { results.append(&mut list); }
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
                    else { c.score -= 35; }
                }
                "en" => {
                    if is_en { c.score += 55; }
                    else { c.score -= 40; }
                }
                "ja" => {
                    if is_ja { c.score += 55; }
                    else { c.score -= 40; }
                }
                "ko" => {
                    if is_ko { c.score += 55; }
                    else { c.score -= 40; }
                }
                "all" => {
                    if is_chs { c.score += 35; }
                    else if is_zh { c.score += 18; }
                }
                _ => {
                    if is_chs { c.score += 45; }
                    else if is_zh { c.score += 22; }
                    else { c.score -= 25; }
                }
            }
        }
        if !matches!(target.as_str(), "all") {
            let matched: Vec<SubtitleCandidate> = results
                .iter()
                .filter(|c| {
                    let l = c.lang.to_lowercase();
                    let t = c.title.to_lowercase();
                    match target.as_str() {
                        "en" => l == "en" || l == "eng",
                        "ja" => l == "ja" || l == "jpn",
                        "ko" => l == "ko" || l == "kor",
                        "zh-tw" => l.starts_with("zh") || l == "cht" || l == "zht" || t.contains("繁") || t.contains("中文"),
                        _ => l.starts_with("zh") || l == "chs" || l == "cn" || t.contains("中") || t.contains("简") || t.contains("双语"),
                    }
                })
                .cloned()
                .collect();
            results = matched;
        }
        score_and_filter_candidates(q, results)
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
    let langs = match q.lang.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some("zh-tw") => vec!["zh-tw".into(), "zh".into()],
        Some("en") => vec!["en".into()],
        Some("ja") => vec!["ja".into()],
        Some("ko") => vec!["ko".into()],
        Some("all") => vec!["all".into(), "zh-cn".into(), "en".into()],
        _ => vec!["zh-cn".into(), "zh".into(), "chs".into()],
    };
    let (file_hash, os_moviehash, xunlei_cid, file_size, duration_ms) = if let (Some(m), Some(p)) = (&q.mount, &q.path)
        && !m.is_empty()
        && !p.is_empty()
        && let Ok((_, full, _)) = core.mounts.resolve_for_user(m, p, &user.root_dir, user.readonly, user.can_access_hidden())
    {
        let (fp_fut, dur_fut) = (
            query::compute_file_fingerprints(&full),
            probe_video_duration_ms(&core.config.media.ffprobe_bin, &full),
        );
        let ((sh, os, xl, sz), dur) = tokio::join!(fp_fut, dur_fut);
        (sh, os, xl, sz, dur)
    } else {
        (None, None, None, None, None)
    };
    let parent_name = q.path.as_deref()
        .and_then(|p| std::path::Path::new(p).parent())
        .and_then(|d| d.file_name())
        .and_then(|s| s.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let mut parsed = query::parse_query(
        &q.filename,
        parent_name,
        q.embedded_title.as_deref(),
        file_hash,
        os_moviehash,
        xunlei_cid,
        file_size,
        duration_ms,
        langs,
    );
    if let Some(custom_q) = q.q.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        parsed.parsed_title = custom_q.to_string();
        if let Some(code) = query::extract_catalog_code(custom_q) {
            parsed.catalog_code = Some(code);
        }
    }
    if let Some(code) = parsed.catalog_code.clone() {
        parsed.detected_title = Some(code);
    } else if let Some((imdb_id, english_title)) = query::resolve_imdb_meta(&subs.client, &parsed.parsed_title).await {
        let is_bare_tt = english_title.eq_ignore_ascii_case(&imdb_id);
        if !imdb_id.is_empty() {
            parsed.imdb_id = Some(imdb_id);
        }
        if !english_title.is_empty() && !is_bare_tt {
            parsed.detected_title = Some(english_title.clone());
            parsed.english_title = Some(english_title);
        }
    }
    let items = subs.search_all(&parsed).await;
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
    let (_, full, _) = core.mounts.resolve_for_user(&q.mount, &q.path, &user.root_dir, user.readonly, user.can_access_hidden())?;
    let out = Command::new(&core.config.media.ffmpeg_bin)
        .args(["-v", "error", "-i"]).arg(&full)
        .args(["-map", &format!("0:{}", q.index), "-f", "webvtt", "pipe:1"])
        .output().await.map_err(|e| AppError::Internal(e.to_string()))?;
    if !out.status.success() { return Err(AppError::BadRequest("Failed to extract subtitle track".into())); }
    let text = transform::normalize_to_utf8(&out.stdout);
    let shifted = if q.shift.abs() > 0.01 { transform::shift_vtt_or_srt(&text, q.shift) } else { text };
    Ok(Response::builder().status(StatusCode::OK).header(header::CONTENT_TYPE, "text/vtt; charset=utf-8").body(Body::from(shifted)).unwrap())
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
    let raw = tokio::fs::read(&full).await?;
    let text = transform::normalize_to_utf8(&raw);
    let shifted = if q.shift.abs() > 0.01 { transform::shift_vtt_or_srt(&text, q.shift) } else { text };
    if q.vtt == "1" || q.vtt.eq_ignore_ascii_case("true") {
        let ext = full.extension().and_then(|e| e.to_str()).unwrap_or("srt");
        let vtt_text = transform::to_webvtt(&core.config.media.ffmpeg_bin, &shifted, ext).await;
        return Ok(Response::builder().status(StatusCode::OK).header(header::CONTENT_TYPE, "text/vtt; charset=utf-8").body(Body::from(vtt_text)).unwrap());
    }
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
    let raw_bytes = fetch_subtitle_bytes(&core, &subs, &req.download_url).await?;
    let gunzipped = maybe_gunzip(&req.download_url, raw_bytes).await;
    let plain_bytes = maybe_extract_archive(&core.config.media.sevenzip_bin, gunzipped, &req.lang).await;
    let text = transform::normalize_to_utf8(&plain_bytes);
    if !transform::verify_cue_language(&text, &req.lang) {
        return Err(AppError::BadRequest(
            "该字幕正文实际语种与所选目标语言不符，已自动拦截，请选择其他候选字幕".into(),
        ));
    }
    let shifted = if req.shift.abs() > 0.01 { transform::shift_vtt_or_srt(&text, req.shift) } else { text };

    let ext = match req.format.to_lowercase().as_str() {
        "ass" | "ssa" | "vtt" | "srt" => req.format.to_lowercase(),
        _ => "srt".into(),
    };

    let should_save = req.save_beside_video.unwrap_or(core.config.subtitles.auto_save_beside_video);
    let mut saved_path: Option<String> = None;

    if should_save
        && !req.mount.is_empty()
        && !req.video_path.is_empty()
        && let Ok((mount, video_full, clean_rel)) = core.mounts.resolve_for_user(&req.mount, &req.video_path, &user.root_dir, user.readonly, user.can_access_hidden())
        && !mount.readonly
    {
        let stem = video_full.file_stem().and_then(|s| s.to_str()).unwrap_or("subtitle");
        let lang_tag = req.lang.chars().filter(|c| c.is_ascii_alphanumeric()).take(8).collect::<String>();
        let suffix = if lang_tag.is_empty() { "sub".to_string() } else { lang_tag };
        let sub_name = format!("{stem}.{suffix}.{ext}");
        if let Some(parent) = video_full.parent() {
            let target = parent.join(&sub_name);
            if tokio::fs::write(&target, shifted.as_bytes()).await.is_ok() {
                let rel_dir = std::path::Path::new(&clean_rel).parent().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
                saved_path = Some(if rel_dir.is_empty() { sub_name } else { format!("{rel_dir}/{sub_name}") });
            }
        }
    }

    let vtt_content = transform::to_webvtt(&core.config.media.ffmpeg_bin, &shifted, &ext).await;
    Ok(Json(serde_json::json!({
        "saved_path": saved_path,
        "format": ext,
        "vtt_content": vtt_content,
    })))
}


const MAX_SUBTITLE_DOWNLOAD_BYTES: usize = 15 * 1024 * 1024;

fn is_non_public_ip(ip: std::net::IpAddr) -> bool {
    match ip {
        std::net::IpAddr::V4(v4) => {
            let [a, b, _, _] = v4.octets();
            v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                || v4.is_unspecified()
                || v4.is_broadcast()
                || v4.is_multicast()
                || (a == 100 && (64..=127).contains(&b)) // CGNAT 100.64.0.0/10
                || a == 0
        }
        std::net::IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return is_non_public_ip(std::net::IpAddr::V4(v4));
            }
            let seg0 = v6.segments()[0];
            v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || (seg0 & 0xfe00) == 0xfc00 // unique local fc00::/7
                || (seg0 & 0xffc0) == 0xfe80 // link local fe80::/10
        }
    }
}

async fn validate_public_http_url(raw_url: &str) -> Result<(), AppError> {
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
    if host.is_empty()
        || host == "localhost"
        || host.ends_with(".localhost")
        || host.ends_with(".local")
        || host.ends_with(".internal")
    {
        return Err(AppError::Forbidden("禁止访问内网或本地地址".into()));
    }
    if let Ok(ip) = host.parse::<std::net::IpAddr>() {
        if is_non_public_ip(ip) {
            return Err(AppError::Forbidden("禁止访问内网或保留 IP 地址".into()));
        }
        return Ok(());
    }
    let port = parsed.port_or_known_default().unwrap_or(80);
    let addrs = tokio::net::lookup_host((host.as_str(), port))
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
        let resp = req.send().await.map_err(|e| AppError::Internal(e.to_string()))?;
        if resp.status().is_redirection() {
            let Some(loc) = resp.headers().get(reqwest::header::LOCATION).and_then(|v| v.to_str().ok()) else {
                return Err(AppError::BadRequest("外部字幕重定向缺少目标地址".into()));
            };
            let base = reqwest::Url::parse(&current_url)
                .map_err(|_| AppError::Forbidden("非法外部字幕链接".into()))?;
            let next = base
                .join(loc.trim())
                .map_err(|_| AppError::Forbidden("非法外部字幕重定向地址".into()))?;
            current_referer = Some(current_url);
            current_url = next.to_string();
            continue;
        }
        if let Some(cl) = resp.content_length()
            && cl > MAX_SUBTITLE_DOWNLOAD_BYTES as u64
        {
            return Err(AppError::BadRequest("字幕文件体积超过 15MB 限制".into()));
        }
        let bytes = resp.bytes().await.map_err(|e| AppError::Internal(e.to_string()))?;
        if bytes.len() > MAX_SUBTITLE_DOWNLOAD_BYTES {
            return Err(AppError::BadRequest("字幕文件体积超过 15MB 限制".into()));
        }
        return Ok(bytes.to_vec());
    }
    Err(AppError::BadRequest("外部字幕重定向次数过多".into()))
}

async fn fetch_subtitle_bytes(core: &CoreState, subs: &SubtitleManager, url: &str) -> Result<Vec<u8>, AppError> {
    if let Some(rel) = url.strip_prefix("local://") {
        let fname = std::path::Path::new(rel).file_name().ok_or_else(|| AppError::Forbidden("Invalid local subtitle name".into()))?;
        for root in &subs.local_roots {
            let p = root.join(fname);
            if p.is_file() {
                return Ok(tokio::fs::read(&p).await?);
            }
        }
        return Err(AppError::NotFound("Local subtitle not found".into()));
    }
    if let Some(file_id) = url.strip_prefix("opensubtitles://") {
        let api_key = core.config.subtitles.providers.iter().find_map(|p| match p {
            SubtitleProviderConfig::Opensubtitles { api_key, .. } if !api_key.is_empty() => Some(api_key.clone()),
            _ => None,
        }).ok_or_else(|| AppError::BadRequest("OpenSubtitles API key not configured".into()))?;
        let dl_meta: serde_json::Value = subs.client
            .post("https://api.opensubtitles.com/api/v1/download")
            .header("Api-Key", api_key)
            .header("User-Agent", concat!("KoraFS/", env!("CARGO_PKG_VERSION")))
            .json(&serde_json::json!({ "file_id": file_id.parse::<i64>().unwrap_or(0) }))
            .send().await.map_err(|e| AppError::Internal(e.to_string()))?
            .json().await.map_err(|e| AppError::Internal(e.to_string()))?;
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
        let detail: serde_json::Value = subs
            .client
            .get("https://api.assrt.net/v1/sub/detail")
            .query(&[("token", token.as_str()), ("id", sub_id)])
            .send()
            .await
            .map_err(|e| AppError::Internal(e.to_string()))?
            .json()
            .await
            .map_err(|e| AppError::Internal(e.to_string()))?;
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
    if let Ok(mut child) = Command::new("gzip")
        .arg("-dc")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
    {
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(&bytes).await;
        }
        if let Ok(out) = child.wait_with_output().await
            && out.status.success()
            && !out.stdout.is_empty()
        {
            return out.stdout;
        }
    }
    bytes
}

async fn maybe_extract_archive(sevenzip_bin: &str, bytes: Vec<u8>, target_lang: &str) -> Vec<u8> {
    let is_zip = bytes.starts_with(b"PK\x03\x04");
    let is_rar = bytes.starts_with(b"Rar!");
    let is_7z = bytes.starts_with(&[0x37, 0x7A, 0xBC, 0xAF, 0x27, 0x1C]);
    if !is_zip && !is_rar && !is_7z {
        return bytes;
    }

    let tmp_base = std::env::temp_dir().join(format!("korafs-sub-{}", uuid::Uuid::new_v4()));
    let out_dir = tmp_base.join("out");
    if tokio::fs::create_dir_all(&out_dir).await.is_err() {
        return bytes;
    }
    let ext = if is_rar { "rar" } else if is_7z { "7z" } else { "zip" };
    let arc_path = tmp_base.join(format!("sub.{ext}"));
    if tokio::fs::write(&arc_path, &bytes).await.is_err() {
        let _ = tokio::fs::remove_dir_all(&tmp_base).await;
        return bytes;
    }

    let mut extracted = Command::new(sevenzip_bin)
        .arg("x")
        .arg("-y")
        .arg(format!("-o{}", out_dir.display()))
        .arg(&arc_path)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .await
        .map(|st| st.success())
        .unwrap_or(false);

    if !extracted && is_zip {
        extracted = Command::new("unzip")
            .args(["-o", "-q"])
            .arg(&arc_path)
            .arg("-d")
            .arg(&out_dir)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .await
            .map(|st| st.success())
            .unwrap_or(false);
    }

    let mut best: Option<(i32, Vec<u8>)> = None;
    if extracted {
        let mut stack = vec![out_dir.clone()];
        let prefer_tw = target_lang.eq_ignore_ascii_case("zh-tw");
        while let Some(dir) = stack.pop() {
            if let Ok(mut rd) = tokio::fs::read_dir(&dir).await {
                while let Ok(Some(ent)) = rd.next_entry().await {
                    let path = ent.path();
                    if path.is_dir() {
                        stack.push(path);
                        continue;
                    }
                    let fname = path.file_name().and_then(|n| n.to_str()).unwrap_or("").to_lowercase();
                    if !(fname.ends_with(".ass") || fname.ends_with(".ssa") || fname.ends_with(".srt") || fname.ends_with(".vtt")) {
                        continue;
                    }
                    if let Ok(data) = tokio::fs::read(&path).await
                        && !data.is_empty()
                    {
                        let mut score = 0i32;
                        if fname.ends_with(".ass") { score += 10; }
                        else if fname.ends_with(".srt") { score += 8; }
                        if prefer_tw {
                            if fname.contains("cht") || fname.contains("繁") || fname.contains("zh-tw") { score += 25; }
                        } else if fname.contains("chs") || fname.contains("简") || fname.contains("zh-cn") || fname.contains(".sc.") {
                            score += 25;
                        }
                        if fname.contains("双语") || fname.contains("中英") { score += 8; }
                        if best.as_ref().is_none_or(|(b, _)| score > *b) {
                            best = Some((score, data));
                        }
                    }
                }
            }
        }
    }

    let _ = tokio::fs::remove_dir_all(&tmp_base).await;
    best.map(|(_, d)| d).unwrap_or(bytes)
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

async fn probe_video_duration_ms(ffprobe_bin: &str, path: &std::path::Path) -> Option<i64> {
    let fut = Command::new(ffprobe_bin)
        .args([
            "-v",
            "error",
            "-show_entries",
            "format=duration",
            "-of",
            "default=noprint_wrappers=1:nokey=1",
        ])
        .arg(path)
        .output();
    let out = tokio::time::timeout(std::time::Duration::from_secs(2), fut).await.ok()?.ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let secs = text.trim().parse::<f64>().ok()?;
    if secs.is_finite() && secs > 1.0 {
        Some((secs * 1000.0).round() as i64)
    } else {
        None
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
