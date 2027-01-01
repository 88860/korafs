use percent_encoding::{utf8_percent_encode, NON_ALPHANUMERIC};
use regex::Regex;
use serde::Serialize;
use std::path::Path;
use tokio::io::{AsyncReadExt, AsyncSeekExt};

#[derive(Debug, Clone, Serialize)]
pub struct SubtitleQuery {
    pub filename: String,
    pub catalog_code: Option<String>,
    pub parsed_title: String,
    pub imdb_id: Option<String>,
    pub english_title: Option<String>,
    pub detected_title: Option<String>,
    pub file_hash: Option<String>,
    pub os_moviehash: Option<String>,
    pub xunlei_cid: Option<String>,
    pub file_size: Option<u64>,
    pub duration_ms: Option<i64>,
    pub year: Option<i32>,
    pub season: Option<u32>,
    pub episode: Option<u32>,
    pub release_tokens: Vec<String>,
    pub languages: Vec<String>,
}

static WS_RE: std::sync::LazyLock<Regex> =
    std::sync::LazyLock::new(|| Regex::new(r"\s+").unwrap());
static YEAR_RE: std::sync::LazyLock<Regex> =
    std::sync::LazyLock::new(|| Regex::new(r"(?:^|[^0-9xX×])(19\d{2}|20[0-3]\d)(?:[^0-9xX×pP]|$)").unwrap());

pub fn clean_title_candidate(raw: &str) -> String {
    static CLEAN_BRACKETS: std::sync::LazyLock<Regex> =
        std::sync::LazyLock::new(|| Regex::new(r"\[[^\]]*\]|【[^】]*】|\([^)]*\)|（[^）]*）").unwrap());
    static CLEAN_URLS: std::sync::LazyLock<Regex> =
        std::sync::LazyLock::new(|| Regex::new(r"(?i)(https?://\S+|www\.[a-z0-9.-]+|\b[a-z0-9-]+\.(com|net|cn|me|cc|tv|org|top|xyz|info|vip|la|co)\b)").unwrap());
    static CLEAN_NOISE: std::sync::LazyLock<Regex> = std::sync::LazyLock::new(|| {
        Regex::new(
            r"(?i)\b(1080p|720p|2160p|4k|480p|60fps|120fps|24fps|x264|x265|h\.?264|h\.?265|hevc|avc|av1|aac\d*\.?\d*|ac3|eac3|dts(?:-?hd)?|truehd|atmos|flac|10bit|8bit|ddp[\d.]*|bluray|blu-?ray|bdrip|bdremux|bd|dvdrip|dvd|web-?dl|webrip|web|remux|hdr10\+?|hdr10|hdr|dolby|dovi|dv|sdr|hlg|hdrip|hdtv|cam|ts|tc|hc|hd|mp4|mkv|avi)\b|6v电影|电影港|阳光电影|飘花电影|电影天堂|小调网|人人影视|字幕组|BT天堂|低端影视|地址发布页|最新地址|最新电影|收藏不迷路|防迷路|加码重映版|重映版|未删减版|未删减|无删减|完整版|高清版|高码版|抢先版|枪版|韩版|蓝光原盘|蓝光|超清|高清|BD中英双字|HD中英双字|中英双字|中文字幕|双语字幕|特效字幕|内封中字|内嵌中字|硬字幕|无水印|国粤双语|国英双语|国语配音|粤语配音|中字|国语|粤语|双语|扫码|公众号"
        ).unwrap()
    });
    let stem = strip_known_media_ext(raw);
    let s1 = CLEAN_BRACKETS.replace_all(stem, " ");
    let s2 = CLEAN_URLS.replace_all(&s1, " ");
    let s3 = s2.replace(['.', '_', '-', '｜', '|', '~', '@'], " ");
    let s4 = CLEAN_NOISE.replace_all(&s3, " ");
    WS_RE.replace_all(s4.trim(), " ").trim().to_string()
}

fn is_weak_title(s: &str) -> bool {
    let t = s.trim();
    if t.chars().count() < 2 {
        return true;
    }
    let lower = t.to_lowercase();
    if matches!(lower.as_str(), "movie" | "video" | "film" | "sample" | "trailer" | "download" | "unknown" | "untitled") {
        return true;
    }
    t.chars().all(|c| c.is_ascii_digit() || c == ' ') && t.len() <= 5
}

pub fn extract_catalog_code(raw: &str) -> Option<String> {
    static DOMAIN_RE: std::sync::LazyLock<Regex> = std::sync::LazyLock::new(|| {
        Regex::new(r"(?i)(?:https?://)?(?:www\.)?[a-z0-9-]+\.(?:com|net|org|cc|tv|me|cn|xyz|top|vip|la|co|io|info)@?").unwrap()
    });
    static SPEC_STRIP_RE: std::sync::LazyLock<Regex> = std::sync::LazyLock::new(|| {
        Regex::new(r"(?i)\b\d{3,4}[pi]\b|\b\d{2,3}fps\b|\bx26[45]\b|\bh\.?26[45]\b|\b\d{1,2}bit\b|\b\d{3,4}kbps\b").unwrap()
    });
    static FC2_RE: std::sync::LazyLock<Regex> =
        std::sync::LazyLock::new(|| Regex::new(r"FC2[-_ ]?(?:PPV[-_ ]?)?(\d{5,7})").unwrap());
    static HEYZO_RE: std::sync::LazyLock<Regex> =
        std::sync::LazyLock::new(|| Regex::new(r"HEYZO[-_ ]?(\d{4})").unwrap());
    static STD_RE: std::sync::LazyLock<Regex> = std::sync::LazyLock::new(|| {
        Regex::new(r"(?:^|[^A-Z0-9])((?:\d{1,3})?[A-Z]{2,6}|T28|S2MBD|GAREA)([-_ ])(\d{3,5})(?:[^0-9A-Z]|$)").unwrap()
    });
    static COMPACT_RE: std::sync::LazyLock<Regex> = std::sync::LazyLock::new(|| {
        Regex::new(r"(?:^|[^A-Z0-9])((?:\d{1,3})?[A-Z]{2,6}|T28|S2MBD|GAREA)(\d{3,5})(?:[^0-9A-Z]|$)").unwrap()
    });

    let stem = strip_known_media_ext(raw);
    let no_dom = DOMAIN_RE.replace_all(stem, " ");
    let cleaned = SPEC_STRIP_RE.replace_all(&no_dom, " ");
    let upper = cleaned.to_uppercase();

    if let Some(cap) = FC2_RE.captures(&upper) {
        return Some(format!("FC2-PPV-{}", &cap[1]));
    }
    if let Some(cap) = HEYZO_RE.captures(&upper) {
        return Some(format!("HEYZO-{}", &cap[1]));
    }
    let is_excluded = |prefix: &str, num: &str| {
        if num.len() == 4
            && let Ok(yr) = num.parse::<u32>()
            && (1900..=2039).contains(&yr)
        {
            return true;
        }
        matches!(
            prefix,
            "SHA" | "ISO" | "UTF" | "WIN" | "TCP" | "UDP" | "HTTP" | "HTTPS"
                | "PORT" | "PART" | "DISC" | "DISK" | "EP" | "EPISODE" | "SE" | "SEASON" | "TRACK" | "MOVIE" | "RUNNER" | "VOL" | "FPS"
                | "BIT" | "HDR" | "SDR" | "AAC" | "DDP" | "DTS" | "AVC" | "HEVC" | "WEBDL"
                | "X264" | "X265" | "H264" | "H265" | "MP4" | "MKV" | "AVI" | "WMV" | "HHD" | "SIS" | "KCF"
                | "HD" | "FHD" | "UHD" | "SD" | "WEB" | "RIP" | "BLURAY" | "ROOM" | "UNIT" | "AREA" | "CODE" | "NO"
        )
    };
    for cap in STD_RE.captures_iter(&upper) {
        let prefix = &cap[1];
        let sep = &cap[2];
        let num = &cap[3];
        if is_excluded(prefix, num) {
            continue;
        }
        // 空格分隔仅允许原文中前缀为全大写字母的厂牌码（如 "SSIS 001"），拦截 "Dune 2160" / "Room 1408" 等普通英文片名
        if sep == " " {
            let m = cap.get(1).unwrap();
            let orig_slice = cleaned.get(m.start()..m.end()).unwrap_or("");
            if !orig_slice.chars().all(|c| !c.is_ascii_lowercase()) {
                continue;
            }
        }
        return Some(format!("{prefix}-{num}"));
    }
    for cap in COMPACT_RE.captures_iter(&upper) {
        let prefix = &cap[1];
        let num = &cap[2];
        if is_excluded(prefix, num) {
            continue;
        }
        return Some(format!("{prefix}-{num}"));
    }
    None
}

fn strip_known_media_ext(raw: &str) -> &str {
    if let Some((stem, ext)) = raw.rsplit_once('.')
        && matches!(
            ext.to_ascii_lowercase().as_str(),
            "mp4" | "mkv" | "avi" | "mov" | "wmv" | "flv" | "webm" | "m4v" | "ts" | "m2ts" | "mpg" | "mpeg" | "rmvb" | "iso"
                | "srt" | "ass" | "ssa" | "vtt" | "sub" | "sup"
        )
    {
        stem
    } else {
        raw
    }
}

pub fn extract_year(raw: &str) -> Option<i32> {
    YEAR_RE.captures(raw).and_then(|c| c[1].parse::<i32>().ok())
}

pub fn extract_season_episode(raw: &str) -> (Option<u32>, Option<u32>) {
    static SXE_RE: std::sync::LazyLock<Regex> =
        std::sync::LazyLock::new(|| Regex::new(r"(?i)(?:^|[^a-z0-9])S(\d{1,2})[.\-_ ]*E(\d{1,3})(?:[^0-9]|$)").unwrap());
    if let Some(cap) = SXE_RE.captures(raw) {
        let s = cap[1].parse::<u32>().ok();
        let e = cap[2].parse::<u32>().ok();
        if s.is_some() && e.is_some() {
            return (s, e);
        }
    }
    static ALT_RE: std::sync::LazyLock<Regex> =
        std::sync::LazyLock::new(|| Regex::new(r"(?i)(?:^|[^a-z0-9])(\d{1,2})x(\d{1,3})(?:[^0-9]|$)").unwrap());
    if let Some(cap) = ALT_RE.captures(raw) {
        let s = cap[1].parse::<u32>().ok();
        let e = cap[2].parse::<u32>().ok();
        if s.is_some_and(|v| v <= 40) && e.is_some() {
            return (s, e);
        }
    }
    static CN_RE: std::sync::LazyLock<Regex> =
        std::sync::LazyLock::new(|| Regex::new(r"第\s*(\d{1,2})\s*季\s*第\s*(\d{1,3})\s*[集话話]").unwrap());
    if let Some(cap) = CN_RE.captures(raw) {
        return (cap[1].parse::<u32>().ok(), cap[2].parse::<u32>().ok());
    }
    // 严格要求 EP 前缀，避免误匹配 E30 / E100 等非剧集编号
    static EP_RE: std::sync::LazyLock<Regex> =
        std::sync::LazyLock::new(|| Regex::new(r"(?i)(?:^|[^a-z0-9])EP(\d{1,3})(?:[^0-9]|$)").unwrap());
    if let Some(cap) = EP_RE.captures(raw) {
        return (None, cap[1].parse::<u32>().ok());
    }
    (None, None)
}

pub fn extract_sequel_number(raw: &str) -> Option<u32> {
    static CN_SEQ: std::sync::LazyLock<Regex> =
        std::sync::LazyLock::new(|| Regex::new(r"[\p{Han}]([2-9]|1[0-5])(?:$|[:：\-_\s.\[\(（])").unwrap());
    static EN_SEQ: std::sync::LazyLock<Regex> =
        std::sync::LazyLock::new(|| Regex::new(r"(?i)\b(?:part|vol|chapter|episode)?\s*([2-9])\b").unwrap());
    static STRIP_RE: std::sync::LazyLock<Regex> = std::sync::LazyLock::new(|| {
        Regex::new(r"(?i)S\d{1,2}E\d{1,3}|\b(19\d{2}|20[0-3]\d)\b|\b\d{3,4}p\b|x26[45]|h\.?26[45]|ddp[\d.]+|aac[\d.]+|e?ac3|dts[\d.\-]*|flac|\b[2567]\.[01]\b").unwrap()
    });
    if let Some(cap) = CN_SEQ.captures(raw) {
        return cap[1].parse::<u32>().ok();
    }
    let stripped = STRIP_RE.replace_all(raw, " ");
    if let Some(cap) = EN_SEQ.captures(&stripped) {
        return cap[1].parse::<u32>().ok();
    }
    None
}

pub fn extract_release_tokens(raw: &str) -> Vec<String> {
    let stem = strip_known_media_ext(raw);
    let lower = stem.to_lowercase();
    let mut tokens = Vec::new();
    for kw in [
        "bluray", "blu-ray", "bdrip", "remux", "web-dl", "webdl", "webrip", "hdtv", "dvdrip",
        "2160p", "1080p", "720p", "imax", "extended", "unrated", "remastered", "dc", "directors.cut",
        "itunes", "nf", "netflix", "amzn", "dsnp", "hmax",
    ] {
        if lower.contains(kw) {
            let norm = match kw {
                "blu-ray" => "bluray",
                "webdl" => "web-dl",
                _ => kw,
            };
            if !tokens.iter().any(|t| t == norm) {
                tokens.push(norm.to_string());
            }
        }
    }
    // 提取末尾压制组名（如 -SPARKS / -CHD / -WiKi / -CMCT / -YIFY）
    static GRP_RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    let grp_re = GRP_RE.get_or_init(|| Regex::new(r"-([A-Za-z][A-Za-z0-9]{1,14})$").unwrap());
    if let Some(cap) = grp_re.captures(stem.trim()) {
        let g = cap[1].to_lowercase();
        if !matches!(g.as_str(), "dl" | "hd" | "chs" | "cht" | "eng" | "cn" | "zh" | "en")
            && !tokens.iter().any(|t| t == &g)
        {
            tokens.push(g);
        }
    }
    tokens
}

#[expect(clippy::too_many_arguments)]
pub fn parse_query(
    filename: &str,
    parent_name: Option<&str>,
    embedded_title: Option<&str>,
    file_hash: Option<String>,
    os_moviehash: Option<String>,
    xunlei_cid: Option<String>,
    file_size: Option<u64>,
    duration_ms: Option<i64>,
    languages: Vec<String>,
) -> SubtitleQuery {
    let stem = filename.rsplit_once('.').map(|(s, _)| s).unwrap_or(filename);
    let catalog_code = extract_catalog_code(filename)
        .or_else(|| parent_name.and_then(extract_catalog_code));
    let year = extract_year(filename).or_else(|| parent_name.and_then(extract_year));
    let (mut season, mut episode) = extract_season_episode(filename);
    if season.is_none() && episode.is_none()
        && let Some(par) = parent_name
    {
        let (ps, pe) = extract_season_episode(par);
        season = ps;
        episode = pe;
    }
    let release_tokens = extract_release_tokens(filename);

    let mut final_title = clean_title_candidate(filename);
    if is_weak_title(&final_title)
        && let Some(emb) = embedded_title
    {
        let c = clean_title_candidate(emb);
        if !is_weak_title(&c) {
            final_title = c;
        }
    }
    if is_weak_title(&final_title)
        && let Some(par) = parent_name
    {
        let c = clean_title_candidate(par);
        if !is_weak_title(&c) {
            final_title = c;
        }
    }
    if final_title.is_empty() {
        final_title = stem.replace('.', " ").trim().to_string();
    }

    SubtitleQuery {
        filename: filename.into(),
        catalog_code,
        parsed_title: final_title,
        imdb_id: None,
        english_title: None,
        detected_title: None,
        file_hash,
        os_moviehash,
        xunlei_cid,
        file_size,
        duration_ms,
        year,
        season,
        episode,
        release_tokens,
        languages,
    }
}

/// 校验 IMDb 联想结果是否与查询词高度相关，防止中文或生僻片名误匹配到完全无关的影片（如 "空枪" -> "V"、"鬼玩人6" -> 1992 老片）
fn imdb_title_matches_query(query_str: &str, imdb_title: &str) -> bool {
    let t = imdb_title.trim();
    if t.chars().count() < 2 {
        return false;
    }
    // 若查询包含续集数字（如 6），禁止匹配明显不同的续集数字（如 3）
    if let (Some(q_seq), Some(t_seq)) = (extract_sequel_number(query_str), extract_sequel_number(t))
        && q_seq != t_seq
    {
        return false;
    }
    let q_words: Vec<String> = query_str
        .to_lowercase()
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| w.len() >= 2 && !matches!(*w, "the" | "and" | "of" | "in" | "on" | "at" | "to"))
        .map(String::from)
        .collect();
    if q_words.is_empty() {
        // 纯非 ASCII 查询走 IMDb Suggest 误配率极高，拒绝直接盲配
        return false;
    }
    let t_low = t.to_lowercase();
    let matched = q_words.iter().filter(|w| t_low.contains(w.as_str())).count();
    matched >= 1 && (matched * 2 >= q_words.len() || matched >= 2)
}

/// 通过 Wikidata 影视条目与 IMDb 精确年份联想解析 IMDb ID 与原版片名
pub async fn resolve_imdb_meta(client: &reqwest::Client, raw_title: &str) -> Option<(String, String)> {
    resolve_imdb_meta_with_year(client, raw_title, None).await
}

pub async fn resolve_imdb_meta_with_year(
    client: &reqwest::Client,
    raw_title: &str,
    hint_year: Option<i64>,
) -> Option<(String, String)> {
    let trimmed = raw_title.trim();
    if trimmed.is_empty() {
        return None;
    }
    static TT_RE: std::sync::LazyLock<Regex> =
        std::sync::LazyLock::new(|| Regex::new(r"(?i)^(tt\d{5,10})$").unwrap());
    static EP_STRIP_RE: std::sync::LazyLock<Regex> = std::sync::LazyLock::new(|| {
        Regex::new(r"(?i)\bS\d{1,2}[.\-_ ]*E\d{1,3}\b|\b\d{1,2}x\d{1,3}\b").unwrap()
    });

    if let Some(cap) = TT_RE.captures(trimmed) {
        let id = cap[1].to_lowercase();
        return Some((id.clone(), id));
    }

    let target_year = YEAR_RE.captures(trimmed).and_then(|c| c[1].parse::<i64>().ok()).or(hint_year);
    let no_year = YEAR_RE.replace_all(trimmed, " ");
    let clean_q = EP_STRIP_RE.replace_all(&no_year, " ");
    let clean_q = WS_RE.replace_all(clean_q.trim(), " ").trim().to_string();
    let search_q = if clean_q.is_empty() { trimmed } else { clean_q.as_str() };

    // 1. 中文/非纯 ASCII 片名：先提取嵌入英文片段查 IMDb；否则通过 Wikidata 检索影视条目反查 IMDb ID 与英文片名
    if !search_q.is_ascii() {
        let ascii_part: String = search_q
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() || c == ' ' { c } else { ' ' })
            .collect();
        let ascii_clean = WS_RE.replace_all(ascii_part.trim(), " ").trim().to_string();
        let alpha_count = ascii_clean.chars().filter(|c| c.is_ascii_alphabetic()).count();
        if alpha_count >= 3
            && let Some(hit) = query_imdb_suggest(client, &ascii_clean, target_year).await
        {
            return Some(hit);
        }
        return query_wikidata_media(client, search_q, target_year).await;
    }

    // 2. 纯英文片名走 IMDb 联想（并验证标题相关性）
    if let Some(hit) = query_imdb_suggest(client, search_q, target_year).await {
        return Some(hit);
    }

    // 3. 多词失败时回退主标题核心前缀再查一次（去掉末尾压制组名如 SPARKS）
    let words: Vec<&str> = search_q.split_whitespace().collect();
    if words.len() >= 2 {
        let without_last = words[..words.len() - 1].join(" ");
        if without_last.len() >= 3
            && let Some(hit) = query_imdb_suggest(client, &without_last, target_year).await
        {
            return Some(hit);
        }
    }

    None
}


fn is_latin_media_title(s: &str) -> bool {
    let trimmed = s.trim();
    !trimmed.is_empty()
        && trimmed.chars().any(|c| c.is_ascii_alphabetic())
        && !trimmed
            .chars()
            .any(|c| ('\u{4E00}'..='\u{9FFF}').contains(&c) || ('\u{3400}'..='\u{4DBF}').contains(&c))
}

fn pick_wikidata_media_entity(
    entities_json: &serde_json::Value,
    ordered_ids: &[String],
    query_str: &str,
    target_year: Option<i64>,
) -> Option<(Option<String>, Option<String>)> {
    const MEDIA_P31: &[&str] = &[
        "Q11424", "Q5398426", "Q506240", "Q1259759", "Q21191270", "Q24862",
        "Q93204", "Q530079", "Q1107", "Q202866", "Q526877", "Q15416",
    ];
    const MEDIA_DESC_KWS: &[&str] = &[
        "film", "movie", "television", "series", "anime", "drama", "miniseries", "documentary",
    ];
    let q_seq = extract_sequel_number(query_str);
    let entities = entities_json["entities"].as_object()?;

    let mut best: Option<(i32, Option<String>, Option<String>)> = None;
    for (idx, qid) in ordered_ids.iter().enumerate() {
        let Some(ent) = entities.get(qid) else { continue };
        let claims = &ent["claims"];
        let imdb_id = claims["P345"]
            .as_array()
            .and_then(|arr| {
                arr.iter().find_map(|c| {
                    c["mainsnak"]["datavalue"]["value"]
                        .as_str()
                        .filter(|s| s.starts_with("tt") && s.len() >= 7)
                        .map(String::from)
                })
            });
        let p31_is_media = claims["P31"]
            .as_array()
            .is_some_and(|arr| {
                arr.iter().any(|c| {
                    c["mainsnak"]["datavalue"]["value"]["id"]
                        .as_str()
                        .is_some_and(|id| MEDIA_P31.contains(&id))
                })
            });
        let en_desc = ent["descriptions"]["en"]["value"].as_str().unwrap_or("");
        let desc_lower = en_desc.to_lowercase();
        let desc_is_media = MEDIA_DESC_KWS.iter().any(|kw| desc_lower.contains(kw));
        let is_media = p31_is_media || desc_is_media;
        if !is_media && imdb_id.is_none() {
            continue;
        }

        let entity_year = claims["P577"]
            .as_array()
            .and_then(|arr| {
                arr.iter().find_map(|c| {
                    let t = c["mainsnak"]["datavalue"]["value"]["time"].as_str()?;
                    let trimmed = t.trim_start_matches(['+', '-']);
                    trimmed.get(..4)?.parse::<i64>().ok()
                })
            })
            .or_else(|| YEAR_RE.captures(en_desc).and_then(|c| c[1].parse::<i64>().ok()));

        if let (Some(ty), Some(ey)) = (target_year, entity_year)
            && (ey - ty).abs() >= 2
        {
            continue;
        }

        let en_title = ent["labels"]["en"]["value"]
            .as_str()
            .filter(|s| is_latin_media_title(s))
            .or_else(|| {
                ent["labels"]["mul"]["value"]
                    .as_str()
                    .filter(|s| is_latin_media_title(s))
            })
            .or_else(|| {
                claims["P1476"].as_array().and_then(|arr| {
                    arr.iter().find_map(|c| {
                        c["mainsnak"]["datavalue"]["value"]["text"]
                            .as_str()
                            .filter(|s| is_latin_media_title(s))
                    })
                })
            })
            .map(|s| s.trim().to_string());

        if let Some(qs) = q_seq {
            let es = en_title
                .as_deref()
                .and_then(extract_sequel_number)
                .or_else(|| ent["labels"]["zh"]["value"].as_str().and_then(extract_sequel_number));
            if es != Some(qs) {
                continue;
            }
        }

        let mut score = (10usize.saturating_sub(idx.min(10))) as i32;
        if imdb_id.is_some() { score += 40; }
        if is_media { score += 25; }
        if en_title.is_some() { score += 15; }
        if let (Some(ty), Some(ey)) = (target_year, entity_year) {
            if ey == ty { score += 20; }
            else if (ey - ty).abs() == 1 { score += 10; }
        }
        if best.as_ref().is_none_or(|b| score > b.0) {
            best = Some((score, imdb_id, en_title));
        }
    }
    best.map(|(_, tt, en)| (tt, en))
}

async fn query_wikidata_media(
    client: &reqwest::Client,
    title: &str,
    target_year: Option<i64>,
) -> Option<(String, String)> {
    let lang = if title.chars().any(|c| ('\u{3040}'..='\u{30FF}').contains(&c)) {
        "ja"
    } else if title.chars().any(|c| ('\u{AC00}'..='\u{D7AF}').contains(&c)) {
        "ko"
    } else {
        "zh"
    };
    let search_resp = client
        .get("https://www.wikidata.org/w/api.php")
        .header("User-Agent", korafs_core::build_info::USER_AGENT)
        .query(&[
            ("action", "wbsearchentities"),
            ("search", title),
            ("language", lang),
            ("uselang", "en"),
            ("format", "json"),
            ("limit", "6"),
        ])
        .send()
        .await
        .ok()?;
    let search_json: serde_json::Value = super::read_json_bounded(search_resp, 4 * 1024 * 1024).await.ok()?;
    let ids: Vec<String> = search_json["search"]
        .as_array()?
        .iter()
        .filter_map(|it| it["id"].as_str().filter(|s| s.starts_with('Q')).map(String::from))
        .take(6)
        .collect();
    if ids.is_empty() {
        return None;
    }
    let ids_param = ids.join("|");
    let ent_resp = client
        .get("https://www.wikidata.org/w/api.php")
        .header("User-Agent", korafs_core::build_info::USER_AGENT)
        .query(&[
            ("action", "wbgetentities"),
            ("ids", ids_param.as_str()),
            ("props", "labels|descriptions|claims"),
            ("languages", "en|mul|zh|zh-hans|zh-hant|ja|ko"),
            ("format", "json"),
        ])
        .send()
        .await
        .ok()?;
    let entities_json: serde_json::Value = super::read_json_bounded(ent_resp, 4 * 1024 * 1024).await.ok()?;
    match pick_wikidata_media_entity(&entities_json, &ids, title, target_year)? {
        (Some(tt), Some(en_label)) => Some((tt, en_label)),
        (Some(tt), None) => Some((tt, title.to_string())),
        (None, Some(en_label)) => query_imdb_suggest(client, &en_label, target_year).await,
        (None, None) => None,
    }
}

pub fn extract_english_title_hint(candidate_title: &str) -> Option<(String, Option<i64>)> {
    static BRACKET_RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    static YEAR_RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    static ASCII_RUN_RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    let bracket_re = BRACKET_RE.get_or_init(|| Regex::new(r"\[[^\]]*\]|【[^】]*】").unwrap());
    let year_re = YEAR_RE.get_or_init(|| Regex::new(r"^(19\d{2}|20[0-3]\d)$").unwrap());
    let ascii_run_re = ASCII_RUN_RE.get_or_init(|| Regex::new(r"[A-Za-z0-9][A-Za-z0-9 ._\-&'()~:]+").unwrap());

    let after_at = candidate_title.rsplit_once("@@").map(|(_, right)| right).unwrap_or(candidate_title);
    let stem = strip_known_media_ext(after_at.trim());
    let no_brackets = bracket_re.replace_all(stem, " ");

    let mut best: Option<(bool, usize, String, Option<i64>)> = None;
    for m in ascii_run_re.find_iter(&no_brackets) {
        let seg = m.as_str().replace(['.', '_', '-', '(', ')', '~', '|', ':'], " ");
        let mut words: Vec<String> = Vec::new();
        let mut found_year: Option<i64> = None;
        for raw_w in seg.split_whitespace() {
            let low = raw_w.to_ascii_lowercase();
            if year_re.is_match(&low) {
                found_year = low.parse::<i64>().ok();
                if words.is_empty() {
                    continue;
                }
                break;
            }
            if matches!(
                low.as_str(),
                "1080p" | "2160p" | "720p" | "480p" | "4k" | "bluray" | "bdrip" | "bdremux" | "remux"
                    | "web" | "webdl" | "webrip" | "dvdrip" | "hdtv" | "x264" | "x265" | "h264" | "h265"
                    | "hevc" | "avc" | "xvid" | "divx" | "amzn" | "netflix" | "nf" | "it" | "ddp" | "ddp5"
                    | "aac" | "ac3" | "dts" | "atmos" | "hdr" | "hdr10" | "dv" | "dovi" | "cam" | "ts" | "tc"
                    | "telesync" | "dual" | "lat" | "gb" | "big5" | "chs" | "cht" | "chi" | "chz" | "eng"
                    | "jpn" | "kor" | "default" | "yify" | "btm" | "ethel" | "kyogo" | "asister"
                    | "srt" | "ass" | "ssa" | "vtt" | "sub" | "subs" | "hd" | "uhd" | "fhd"
                    | "mp4" | "mkv" | "avi" | "dl" | "hk" | "chseng" | "track05" | "official" | "trailer"
            ) || (low.starts_with("s0") && low.contains('e'))
                || (low.starts_with("s1") && low.contains('e'))
                || (low.starts_with("s2") && low.contains('e'))
                || low.starts_with("ddp")
            {
                break;
            }
            words.push(raw_w.to_string());
        }
        let cleaned = words.join(" ").trim().to_string();
        let alpha_len = cleaned.chars().filter(|c| c.is_ascii_alphabetic()).count();
        if alpha_len < 3 || extract_catalog_code(&cleaned).is_some() {
            continue;
        }
        let has_year = found_year.is_some();
        let replace = match &best {
            None => true,
            Some((prev_year, prev_len, _, _)) => {
                (has_year && !*prev_year) || (has_year == *prev_year && alpha_len > *prev_len)
            }
        };
        if replace {
            best = Some((has_year, alpha_len, cleaned, found_year));
        }
    }
    best.map(|(_, _, title, year)| (title, year))
}

/// 从指纹命中或候选字幕文件名反推权威原版片名或番号；无法权威确认时返回 None
pub async fn infer_authoritative_title(
    client: &reqwest::Client,
    candidate_title: &str,
) -> Option<(Option<String>, String)> {
    let raw = candidate_title.trim();
    if raw.is_empty() {
        return None;
    }
    if let Some(code) = extract_catalog_code(raw) {
        return Some((None, code));
    }
    if let Some((en_hint, year)) = extract_english_title_hint(raw)
        && let Some((tt_id, canonical_title)) = query_imdb_suggest(client, &en_hint, year).await
    {
        let is_bare_tt = canonical_title.eq_ignore_ascii_case(&tt_id);
        if !canonical_title.is_empty() && !is_bare_tt {
            return Some((Some(tt_id), canonical_title));
        }
    }
    let cleaned = clean_title_candidate(raw);
    static SUB_NOISE: std::sync::LazyLock<Regex> = std::sync::LazyLock::new(|| {
        Regex::new(
            r"(?i)\b(chs|cht|chi|chz|zhs|zht|zh|cn|gb|big5|eng|en|jpn|ja|kor|ko|sub|subs|srt|ass|ssa|vtt|forced|sdh|hi|cc|orig|bilingual|dual|default|lat|xvid|divx|amzn|netflix|nf|it|cam|ts|telesync|webrip|yify|btm|ethel|kyogo|asister)\b|简体|繁体|簡體|繁體|简英|繁英|简繁|双语|雙語|官方|特效|字幕"
        ).unwrap()
    });
    let stripped = SUB_NOISE.replace_all(&cleaned, " ");
    let normalized = WS_RE.replace_all(stripped.trim(), " ").trim().to_string();
    if normalized.len() < 2 {
        return None;
    }
    if let Some((tt_id, canonical_title)) = resolve_imdb_meta(client, &normalized).await {
        let is_bare_tt = canonical_title.eq_ignore_ascii_case(&tt_id);
        if !canonical_title.is_empty() && !is_bare_tt {
            return Some((Some(tt_id), canonical_title));
        }
    }
    None
}

async fn query_imdb_suggest(client: &reqwest::Client, q: &str, target_year: Option<i64>) -> Option<(String, String)> {
    let encoded = utf8_percent_encode(q, NON_ALPHANUMERIC).to_string();
    let url = format!("https://v3.sg.media-imdb.com/suggestion/x/{encoded}.json");
    let resp = client.get(&url).header("User-Agent", "Mozilla/5.0").send().await.ok()?;
    let v: serde_json::Value = super::read_json_bounded(resp, 4 * 1024 * 1024).await.ok()?;
    let arr = v["d"].as_array()?;

    let mut candidates = Vec::new();
    for item in arr {
        let id = item["id"].as_str().unwrap_or("");
        let title = item["l"].as_str().unwrap_or("");
        let qid = item["qid"].as_str().unwrap_or("");
        let y = item["y"].as_i64();
        if id.starts_with("tt")
            && !title.is_empty()
            && matches!(qid, "movie" | "feature" | "tvSeries" | "tvMiniSeries" | "tvMovie" | "")
            && imdb_title_matches_query(q, title)
        {
            candidates.push((id.to_string(), title.to_string(), y));
        }
    }
    if let Some(ty) = target_year {
        if let Some((id, t, _)) = candidates.iter().find(|(_, _, y)| *y == Some(ty)) {
            return Some((id.clone(), t.clone()));
        }
        if let Some((id, t, _)) = candidates.iter().find(|(_, _, y)| y.is_some_and(|v| (v - ty).abs() <= 1)) {
            return Some((id.clone(), t.clone()));
        }
        return None;
    }
    candidates.into_iter().next().map(|(id, t, _)| (id, t))
}

/// 单次打开文件同时计算射手 filehash、OpenSubtitles 64-bit moviehash 与迅雷官方 3×20KB SHA-1 CID 指纹
pub async fn compute_file_fingerprints(path: &Path) -> (Option<String>, Option<String>, Option<String>, Option<u64>) {
    let mut file = match tokio::fs::File::open(path).await {
        Ok(f) => f,
        Err(_) => return (None, None, None, None),
    };
    let Ok(meta) = file.metadata().await else {
        return (None, None, None, None);
    };
    let size = meta.len();
    let shooter = compute_shooter_hash_from_file(&mut file, size).await;
    let os_hash = compute_os_hash_from_file(&mut file, size).await;
    let xunlei_cid = compute_xunlei_cid_from_file(&mut file, size).await;
    (shooter, os_hash, xunlei_cid, Some(size))
}

/// 迅雷官方字幕接口 CID 算法：文件 < 60KB 取全文 SHA-1，否则取头部 20KB + 1/3 处 20KB + 尾部 20KB 的 SHA-1（大写十六进制）
async fn compute_xunlei_cid_from_file(file: &mut tokio::fs::File, size: u64) -> Option<String> {
    const BLOCK: usize = 0x5000; // 20480 bytes
    const THRESHOLD: u64 = 0xF000; // 61440 bytes
    if size == 0 {
        return None;
    }
    let mut data = Vec::with_capacity(if size < THRESHOLD { size as usize } else { BLOCK * 3 });
    if size < THRESHOLD {
        file.seek(std::io::SeekFrom::Start(0)).await.ok()?;
        file.read_to_end(&mut data).await.ok()?;
        if data.iter().all(|&b| b == 0) {
            return None;
        }
    } else {
        let mut buf = vec![0u8; BLOCK];
        let mut non_zero = 0usize;
        for off in [0u64, size / 3, size - BLOCK as u64] {
            file.seek(std::io::SeekFrom::Start(off)).await.ok()?;
            file.read_exact(&mut buf).await.ok()?;
            if buf.iter().any(|&b| b != 0) {
                non_zero += 1;
            }
            data.extend_from_slice(&buf);
        }
        if non_zero < 3 {
            return None;
        }
    }
    Some(sha1_hex_upper(&data))
}

async fn compute_shooter_hash_from_file(file: &mut tokio::fs::File, size: u64) -> Option<String> {
    if size < 8192 {
        return None;
    }
    let offsets = [4096u64, (size / 3) * 2, size / 3, size - 8192];
    let mut hashes = Vec::with_capacity(4);
    let mut buf = [0u8; 4096];
    let mut non_zero_blocks = 0usize;
    for off in offsets {
        file.seek(std::io::SeekFrom::Start(off)).await.ok()?;
        file.read_exact(&mut buf).await.ok()?;
        if buf.iter().any(|&b| b != 0) {
            non_zero_blocks += 1;
        }
        hashes.push(md5_hex(&buf));
    }
    if non_zero_blocks < 4 {
        return None;
    }
    Some(hashes.join(";"))
}

async fn compute_os_hash_from_file(file: &mut tokio::fs::File, size: u64) -> Option<String> {
    const CHUNK: usize = 65536;
    if size < (CHUNK as u64) * 2 {
        return None;
    }
    let mut head = vec![0u8; CHUNK];
    let mut tail = vec![0u8; CHUNK];
    file.seek(std::io::SeekFrom::Start(0)).await.ok()?;
    file.read_exact(&mut head).await.ok()?;
    file.seek(std::io::SeekFrom::Start(size - CHUNK as u64)).await.ok()?;
    file.read_exact(&mut tail).await.ok()?;
    if head.iter().all(|&b| b == 0) || tail.iter().all(|&b| b == 0) {
        return None;
    }
    let mut hash = size;
    for chunk in head.as_chunks::<8>().0.iter().chain(tail.as_chunks::<8>().0.iter()) {
        hash = hash.wrapping_add(u64::from_le_bytes(*chunk));
    }
    Some(format!("{hash:016x}"))
}

fn sha1_hex_upper(data: &[u8]) -> String {
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut msg = data.to_vec();
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());

    let (mut h0, mut h1, mut h2, mut h3, mut h4) = (
        0x67452301u32,
        0xEFCDAB89u32,
        0x98BADCFEu32,
        0x10325476u32,
        0xC3D2E1F0u32,
    );

    for chunk in msg.as_chunks::<64>().0 {
        let mut w = [0u32; 80];
        for (i, c) in chunk.as_chunks::<4>().0.iter().enumerate() {
            w[i] = u32::from_be_bytes(*c);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let (mut a, mut b, mut c, mut d, mut e) = (h0, h1, h2, h3, h4);
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A827999u32),
                20..=39 => (b ^ c ^ d, 0x6ED9EBA1u32),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1BBCDCu32),
                _ => (b ^ c ^ d, 0xCA62C1D6u32),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        h0 = h0.wrapping_add(a);
        h1 = h1.wrapping_add(b);
        h2 = h2.wrapping_add(c);
        h3 = h3.wrapping_add(d);
        h4 = h4.wrapping_add(e);
    }

    format!("{h0:08X}{h1:08X}{h2:08X}{h3:08X}{h4:08X}")
}

fn md5_hex(data: &[u8]) -> String {
    const S: [u32; 64] = [
        7,12,17,22,7,12,17,22,7,12,17,22,7,12,17,22,
        5, 9,14,20,5, 9,14,20,5, 9,14,20,5, 9,14,20,
        4,11,16,23,4,11,16,23,4,11,16,23,4,11,16,23,
        6,10,15,21,6,10,15,21,6,10,15,21,6,10,15,21,
    ];
    const K: [u32; 64] = [
        0xd76aa478,0xe8c7b756,0x242070db,0xc1bdceee,0xf57c0faf,0x4787c62a,0xa8304613,0xfd469501,
        0x698098d8,0x8b44f7af,0xffff5bb1,0x895cd7be,0x6b901122,0xfd987193,0xa679438e,0x49b40821,
        0xf61e2562,0xc040b340,0x265e5a51,0xe9b6c7aa,0xd62f105d,0x02441453,0xd8a1e681,0xe7d3fbc8,
        0x21e1cde6,0xc33707d6,0xf4d50d87,0x455a14ed,0xa9e3e905,0xfcefa3f8,0x676f02d9,0x8d2a4c8a,
        0xfffa3942,0x8771f681,0x6d9d6122,0xfde5380c,0xa4beea44,0x4bdecfa9,0xf6bb4b60,0xbebfbc70,
        0x289b7ec6,0xeaa127fa,0xd4ef3085,0x04881d05,0xd9d4d039,0xe6db99e5,0x1fa27cf8,0xc4ac5665,
        0xf4292244,0x432aff97,0xab9423a7,0xfc93a039,0x655b59c3,0x8f0ccc92,0xffeff47d,0x85845dd1,
        0x6fa87e4f,0xfe2ce6e0,0xa3014314,0x4e0811a1,0xf7537e82,0xbd3af235,0x2ad7d2bb,0xeb86d391,
    ];
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut msg = data.to_vec();
    msg.push(0x80);
    while msg.len() % 64 != 56 { msg.push(0); }
    msg.extend_from_slice(&bit_len.to_le_bytes());

    let (mut a0, mut b0, mut c0, mut d0) = (0x67452301u32, 0xefcdab89u32, 0x98badcfeu32, 0x10325476u32);
    for chunk in msg.as_chunks::<64>().0 {
        let mut m = [0u32; 16];
        for (w, c) in m.iter_mut().zip(chunk.as_chunks::<4>().0) {
            *w = u32::from_le_bytes(*c);
        }
        let (mut a, mut b, mut c, mut d) = (a0, b0, c0, d0);
        for (i, (&k_val, &s_val)) in K.iter().zip(S.iter()).enumerate() {
            let (f, g) = match i {
                0..=15 => ((b & c) | ((!b) & d), i),
                16..=31 => ((d & b) | ((!d) & c), (5 * i + 1) % 16),
                32..=47 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | (!d)), (7 * i) % 16),
            };
            let temp = d;
            d = c;
            c = b;
            b = b.wrapping_add(a.wrapping_add(f).wrapping_add(k_val).wrapping_add(m[g]).rotate_left(s_val));
            a = temp;
        }
        a0 = a0.wrapping_add(a);
        b0 = b0.wrapping_add(b);
        c0 = c0.wrapping_add(c);
        d0 = d0.wrapping_add(d);
    }
    let mut digest = [0u8; 16];
    for (i, word) in [a0, b0, c0, d0].into_iter().enumerate() {
        digest[i * 4..(i + 1) * 4].copy_from_slice(&word.to_le_bytes());
    }
    hex::encode(digest)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_sha1_rfc3174() {
        assert_eq!(sha1_hex_upper(b"abc"), "A9993E364706816ABA3E25717850C26C9CD0D89D");
        assert_eq!(sha1_hex_upper(b""), "DA39A3EE5E6B4B0D3255BFEF95601890AFD80709");
    }

    #[test]
    fn test_extract_season_episode_and_year() {
        assert_eq!(extract_season_episode("Game.of.Thrones.S01E01.1080p.BluRay.mkv"), (Some(1), Some(1)));
        assert_eq!(extract_season_episode("权力的游戏.第2季第5集.mp4"), (Some(2), Some(5)));
        assert_eq!(extract_year("Inception.2010.1080p.BluRay.x264-SPARKS.mkv"), Some(2010));
        assert_eq!(extract_sequel_number("鬼玩人6：炼狱.mp4"), Some(6));
        assert_eq!(extract_sequel_number("鬼玩人3(1992).ass"), Some(3));
        assert_eq!(extract_catalog_code("hhd800.com@SSIS-001-C.mp4"), Some("SSIS-001".into()));
        assert_eq!(extract_catalog_code("FC2-PPV-4522222.mp4"), Some("FC2-PPV-4522222".into()));
        assert_eq!(extract_catalog_code("sis001.com@IPX-343.mkv"), Some("IPX-343".into()));
    }

    #[test]
    fn test_imdb_guard_rejects_bad_matches() {
        assert!(!imdb_title_matches_query("空枪", "V"));
        assert!(!imdb_title_matches_query("鬼玩人6：炼狱", "Army of Darkness"));
        assert!(imdb_title_matches_query("Inception SPARKS", "Inception"));
        assert!(imdb_title_matches_query("Game of Thrones", "Game of Thrones"));
    }

    #[test]
    fn test_catalog_code_false_positive_guards_and_dotted_titles() {
        assert_eq!(extract_catalog_code("Dune.2021.2160p.WEB-DL.mkv"), None);
        assert_eq!(extract_catalog_code("Dune2021.mp4"), None);
        assert_eq!(extract_catalog_code("Season 001 Episode 002.mkv"), None);
        assert_eq!(extract_catalog_code("Blade.Runner.2049.1080p.mkv"), None);
        assert_eq!(extract_catalog_code("Matrix 1080p.mkv"), None);
        assert_eq!(extract_catalog_code("Dune 2160p.mp4"), None);
        assert_eq!(extract_catalog_code("Room 1408.mkv"), None);
        assert_eq!(extract_sequel_number("Movie.2020.FLAC.2.0.mkv"), None);
        assert_eq!(extract_season_episode("Model E100.mp4"), (None, None));
        assert_eq!(extract_season_episode("Show.EP05.mkv"), (None, Some(5)));
        assert_eq!(clean_title_candidate("Mr. Robot"), "Mr Robot");
        assert_eq!(clean_title_candidate("Mr.Robot.S01E01.1080p.BluRay.mkv"), "Mr Robot S01E01");
    }

    #[test]
    fn test_wikidata_entity_disambiguation_and_english_hints() {
        let entities = serde_json::json!({
            "entities": {
                "Q551747": {
                    "labels": { "en": { "value": "Clayface" } },
                    "descriptions": { "en": { "value": "fictional character in the DC Universe" } },
                    "claims": {}
                },
                "Q131460936": {
                    "labels": { "mul": { "value": "Clayface" } },
                    "descriptions": { "en": { "value": "2026 film directed by James Watkins" } },
                    "claims": {
                        "P31": [{ "mainsnak": { "datavalue": { "value": { "id": "Q11424" } } } }],
                        "P345": [{ "mainsnak": { "datavalue": { "value": "tt34890576" } } }]
                    }
                },
                "Q141080101": {
                    "labels": { "zh": { "value": "空枪" } },
                    "descriptions": { "en": { "value": "2026 film directed by Han Yan" } },
                    "claims": {
                        "P31": [{ "mainsnak": { "datavalue": { "value": { "id": "Q11424" } } } }],
                        "P345": [{ "mainsnak": { "datavalue": { "value": "tt38775487" } } }],
                        "P577": [{ "mainsnak": { "datavalue": { "value": { "time": "+2026-08-19T00:00:00Z" } } } }]
                    }
                }
            }
        });
        assert_eq!(
            pick_wikidata_media_entity(&entities, &["Q551747".into(), "Q131460936".into()], "泥面人", None),
            Some((Some("tt34890576".into()), Some("Clayface".into())))
        );
        assert_eq!(
            pick_wikidata_media_entity(&entities, &["Q141080101".into()], "空枪", None),
            Some((Some("tt38775487".into()), None))
        );
        assert_eq!(
            pick_wikidata_media_entity(&entities, &["Q131460936".into()], "泥面人2", None),
            None
        );

        assert_eq!(
            extract_english_title_hint("墨西哥之疯狂摔跤狂人@@WrestleManiac.2006.DVDRip.XviD-AsiSter.gb.srt"),
            Some(("WrestleManiac".into(), Some(2006)))
        );
        assert_eq!(
            extract_english_title_hint("[zmk.pw]I Play Rocky 我就是洛基 2026  I.Play.Rocky.2026.2160p.WEB.h265-ETHEL.srt"),
            Some(("I Play Rocky".into(), Some(2026)))
        );
        assert_eq!(
            extract_english_title_hint("Clayface.2026.1080p.WEB-DL.DDP5.1.Chs.ass"),
            Some(("Clayface".into(), Some(2026)))
        );
    }
}
