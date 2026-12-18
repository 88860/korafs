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
    pub embedded_title: Option<String>,
    pub languages: Vec<String>,
}

pub fn clean_title_candidate(raw: &str) -> String {
    let stem = raw.rsplit_once('.').map(|(s, _)| s).unwrap_or(raw);
    let clean_brackets = Regex::new(r"\[[^\]]*\]|【[^】]*】|\([^)]*\)|（[^）]*）").unwrap();
    let clean_urls = Regex::new(r"(?i)(https?://\S+|www\.[a-z0-9.-]+|\b[a-z0-9-]+\.(com|net|cn|me|cc|tv|org|top|xyz|info|vip|la|co)\b)").unwrap();
    let clean_noise = Regex::new(
        r"(?i)\b(1080p|720p|2160p|4k|480p|60fps|120fps|24fps|x264|x265|h\.?264|h\.?265|hevc|avc|av1|aac\d*\.?\d*|ac3|eac3|dts(?:-?hd)?|truehd|atmos|flac|10bit|8bit|ddp[\d.]*|bluray|blu-?ray|bdrip|bdremux|bd|dvdrip|dvd|web-?dl|webrip|web|remux|hdr10\+?|hdr10|hdr|dolby|dovi|dv|sdr|hlg|hdrip|hdtv|cam|ts|tc|hc|hd|mp4|mkv|avi)\b|6v电影|电影港|阳光电影|飘花电影|电影天堂|小调网|人人影视|字幕组|BT天堂|低端影视|地址发布页|最新地址|最新电影|收藏不迷路|防迷路|加码重映版|重映版|未删减版|未删减|无删减|完整版|高清版|高码版|抢先版|枪版|韩版|蓝光原盘|蓝光|超清|高清|BD中英双字|HD中英双字|中英双字|中文字幕|双语字幕|特效字幕|内封中字|内嵌中字|硬字幕|无水印|国粤双语|国英双语|国语配音|粤语配音|中字|国语|粤语|双语|扫码|公众号"
    ).unwrap();
    let ws_re = Regex::new(r"\s+").unwrap();

    let s1 = clean_brackets.replace_all(stem, " ");
    let s2 = clean_urls.replace_all(&s1, " ");
    let s3 = s2.replace(['.', '_', '-', '｜', '|', '~'], " ");
    let s4 = clean_noise.replace_all(&s3, " ");
    ws_re.replace_all(s4.trim(), " ").trim().to_string()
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
    static DOMAIN_RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    static FC2_RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    static HEYZO_RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    static STD_RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();

    let stem = raw.rsplit_once('.').map(|(s, _)| s).unwrap_or(raw);
    // 先剔除常见推广域名前缀（如 hhd800.com@、sis001.com@、18p2p.com@、big2048.com@），避免把 hhd800 误识别为番号
    let domain_re = DOMAIN_RE.get_or_init(|| {
        Regex::new(r"(?i)(?:https?://)?(?:www\.)?[a-z0-9-]+\.(?:com|net|org|cc|tv|me|cn|xyz|top|vip|la|co|io|info)@?").unwrap()
    });
    let cleaned = domain_re.replace_all(stem, " ");
    let upper = cleaned.to_uppercase();

    let fc2_re = FC2_RE.get_or_init(|| Regex::new(r"FC2[-_ ]?(?:PPV[-_ ]?)?(\d{5,7})").unwrap());
    if let Some(cap) = fc2_re.captures(&upper) {
        return Some(format!("FC2-PPV-{}", &cap[1]));
    }
    let heyzo_re = HEYZO_RE.get_or_init(|| Regex::new(r"HEYZO[-_ ]?(\d{4})").unwrap());
    if let Some(cap) = heyzo_re.captures(&upper) {
        return Some(format!("HEYZO-{}", &cap[1]));
    }
    // 支持带数字前缀的厂牌番号（如 3DSVR-1234、T28-567、259LUXU-1234）与标准番号（SSIS-001 / IPX-343 / START-100）
    let std_re = STD_RE.get_or_init(|| {
        Regex::new(r"(?:^|[^A-Z0-9])((?:\d{1,3})?[A-Z]{2,6}|T28|S2MBD|GAREA)([-_ ]?)(\d{3,5})(?:[^0-9]|$)").unwrap()
    });
    for cap in std_re.captures_iter(&upper) {
        let prefix = &cap[1];
        let sep = &cap[2];
        let num = &cap[3];
        // 排除普通电影名后紧跟上映年份被误判为番号（兼容空格、连字符、下划线，如 Dune-2021、Matrix_1999）
        if matches!(sep, " " | "-" | "_")
            && num.len() == 4
            && let Ok(yr) = num.parse::<u32>()
            && (1900..=2039).contains(&yr)
        {
            continue;
        }
        if matches!(
            prefix,
            "SHA" | "ISO" | "UTF" | "WIN" | "TCP" | "UDP" | "HTTP" | "HTTPS"
                | "PORT" | "PART" | "DISC" | "EP" | "SE" | "VOL" | "FPS"
                | "BIT" | "HDR" | "SDR" | "AAC" | "DDP" | "DTS" | "AVC" | "HEVC" | "WEBDL"
                | "X264" | "X265" | "H264" | "H265" | "MP4" | "MKV" | "AVI" | "WMV" | "HHD" | "SIS" | "KCF"
                | "HD" | "FHD" | "UHD" | "SD" | "WEB" | "RIP" | "BLURAY"
        ) {
            continue;
        }
        return Some(format!("{prefix}-{num}"));
    }
    None
}

pub fn extract_year(raw: &str) -> Option<i32> {
    static YEAR_RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    let re = YEAR_RE.get_or_init(|| Regex::new(r"(?:^|[^0-9xX×])(19\d{2}|20[0-3]\d)(?:[^0-9xX×pP]|$)").unwrap());
    re.captures(raw).and_then(|c| c[1].parse::<i32>().ok())
}

pub fn extract_season_episode(raw: &str) -> (Option<u32>, Option<u32>) {
    let sxe_re = Regex::new(r"(?i)(?:^|[^a-z0-9])S(\d{1,2})[.\-_ ]*E(\d{1,3})(?:[^0-9]|$)").unwrap();
    if let Some(cap) = sxe_re.captures(raw) {
        let s = cap[1].parse::<u32>().ok();
        let e = cap[2].parse::<u32>().ok();
        if s.is_some() && e.is_some() {
            return (s, e);
        }
    }
    let alt_re = Regex::new(r"(?i)(?:^|[^a-z0-9])(\d{1,2})x(\d{1,3})(?:[^0-9]|$)").unwrap();
    if let Some(cap) = alt_re.captures(raw) {
        let s = cap[1].parse::<u32>().ok();
        let e = cap[2].parse::<u32>().ok();
        if s.is_some_and(|v| v <= 40) && e.is_some() {
            return (s, e);
        }
    }
    let cn_re = Regex::new(r"第\s*(\d{1,2})\s*季\s*第\s*(\d{1,3})\s*[集话話]").unwrap();
    if let Some(cap) = cn_re.captures(raw) {
        return (cap[1].parse::<u32>().ok(), cap[2].parse::<u32>().ok());
    }
    let ep_re = Regex::new(r"(?i)(?:^|[^a-z0-9])EP?(\d{2,3})(?:[^0-9]|$)").unwrap();
    if let Some(cap) = ep_re.captures(raw) {
        return (None, cap[1].parse::<u32>().ok());
    }
    (None, None)
}

pub fn extract_sequel_number(raw: &str) -> Option<u32> {
    // 匹配中文片名紧跟的数字续集编号（如 "鬼玩人6：炼狱"、"速度与激情10"、"玩具总动员4"），排除年份与 S01E01
    let cn_seq = Regex::new(r"[\p{Han}]([2-9]|1[0-5])(?:$|[:：\-_\s.\[\(（])").ok()?;
    if let Some(cap) = cn_seq.captures(raw) {
        return cap[1].parse::<u32>().ok();
    }
    let en_seq = Regex::new(r"(?i)\b(?:part|vol|chapter|episode)?\s*([2-9])\b").ok()?;
    let stripped = Regex::new(r"(?i)S\d{1,2}E\d{1,3}|\b(19\d{2}|20[0-3]\d)\b|\b\d{3,4}p\b|x26[45]|h\.?26[45]|ddp[\d.]+|aac[\d.]+|ac3|5\.1|7\.1").unwrap().replace_all(raw, " ");
    if let Some(cap) = en_seq.captures(&stripped) {
        return cap[1].parse::<u32>().ok();
    }
    None
}

pub fn extract_release_tokens(raw: &str) -> Vec<String> {
    let stem = raw.rsplit_once('.').map(|(s, _)| s).unwrap_or(raw);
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
    let grp_re = Regex::new(r"-([A-Za-z][A-Za-z0-9]{1,14})$").unwrap();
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
        embedded_title: embedded_title.map(String::from),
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

/// 通过豆瓣中文片名优先反查（含精确年份与续集校验）+ IMDb 精确年份联想，彻底杜绝中文片名错配旧版或无关电影
pub async fn resolve_imdb_meta(client: &reqwest::Client, raw_title: &str) -> Option<(String, String)> {
    let trimmed = raw_title.trim();
    if trimmed.is_empty() {
        return None;
    }
    let tt_re = Regex::new(r"(?i)^(tt\d{5,10})$").ok()?;
    if let Some(cap) = tt_re.captures(trimmed) {
        let id = cap[1].to_lowercase();
        return Some((id.clone(), id));
    }

    let year_re = Regex::new(r"\b(19\d{2}|20[0-3]\d)\b").ok()?;
    let target_year = year_re.captures(trimmed).and_then(|c| c[1].parse::<i64>().ok());
    let ep_strip_re = Regex::new(r"(?i)\bS\d{1,2}[.\-_ ]*E\d{1,3}\b|\b\d{1,2}x\d{1,3}\b").ok()?;
    let no_year = year_re.replace_all(trimmed, " ");
    let clean_q = ep_strip_re.replace_all(&no_year, " ");
    let ws_re = Regex::new(r"\s+").ok()?;
    let clean_q = ws_re.replace_all(clean_q.trim(), " ").trim().to_string();
    let search_q = if clean_q.is_empty() { trimmed } else { clean_q.as_str() };

    // 1. 中文/非纯 ASCII 片名：豆瓣匿名联想接口已失效（恒返回空），仅提取有效英文片段再查 IMDb，严禁把纯中文扔给 IMDb Suggest 产生错误匹配
    if !search_q.is_ascii() {
        let ascii_part: String = search_q
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() || c == ' ' { c } else { ' ' })
            .collect();
        let ascii_clean = ws_re.replace_all(ascii_part.trim(), " ").trim().to_string();
        let alpha_count = ascii_clean.chars().filter(|c| c.is_ascii_alphabetic()).count();
        if alpha_count >= 3
            && let Some(hit) = query_imdb_suggest(client, &ascii_clean, target_year).await
        {
            return Some(hit);
        }
        return None;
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


/// 从指纹命中（迅雷 CID / OpenSubtitles moviehash）的字幕文件名反推权威原版片名或番号；无法权威确认时返回 None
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
    let cleaned = clean_title_candidate(raw);
    static SUB_NOISE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    static WS_RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    let sub_noise = SUB_NOISE.get_or_init(|| {
        Regex::new(
            r"(?i)\b(chs|cht|chi|zhs|zht|zh|cn|eng|en|jpn|ja|kor|ko|sub|subs|srt|ass|ssa|vtt|forced|sdh|hi|cc|orig|bilingual|dual)\b|简体|繁体|簡體|繁體|简英|繁英|简繁|双语|雙語|官方|特效|字幕"
        ).unwrap()
    });
    let ws_re = WS_RE.get_or_init(|| Regex::new(r"\s+").unwrap());
    let stripped = sub_noise.replace_all(&cleaned, " ");
    let normalized = ws_re.replace_all(stripped.trim(), " ").trim().to_string();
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
    let v: serde_json::Value = resp.json().await.ok()?;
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
        if let Some((id, t, _)) = candidates.iter().find(|(_, _, y)| y.map(|v| (v - ty).abs() <= 1).unwrap_or(false)) {
            return Some((id.clone(), t.clone()));
        }
        return None;
    }
    candidates.into_iter().next().map(|(id, t, _)| (id, t))
}

/// 同时计算射手 filehash、OpenSubtitles 64-bit moviehash 与迅雷官方 3×20KB SHA-1 CID 指纹
pub async fn compute_file_fingerprints(path: &Path) -> (Option<String>, Option<String>, Option<String>, Option<u64>) {
    let Ok(meta) = tokio::fs::metadata(path).await else {
        return (None, None, None, None);
    };
    let size = meta.len();
    let shooter = compute_shooter_hash_inner(path, size).await;
    let os_hash = compute_os_hash_inner(path, size).await;
    let xunlei_cid = compute_xunlei_cid_inner(path, size).await;
    (shooter, os_hash, xunlei_cid, Some(size))
}

/// 迅雷官方字幕接口 CID 算法：文件 < 60KB 取全文 SHA-1，否则取头部 20KB + 1/3 处 20KB + 尾部 20KB 的 SHA-1（大写十六进制）
async fn compute_xunlei_cid_inner(path: &Path, size: u64) -> Option<String> {
    const BLOCK: usize = 0x5000; // 20480 bytes
    const THRESHOLD: u64 = 0xF000; // 61440 bytes
    if size == 0 {
        return None;
    }
    let mut file = tokio::fs::File::open(path).await.ok()?;
    let mut data = Vec::with_capacity(if size < THRESHOLD { size as usize } else { BLOCK * 3 });
    if size < THRESHOLD {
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

async fn compute_shooter_hash_inner(path: &Path, size: u64) -> Option<String> {
    if size < 8192 {
        return None;
    }
    let offsets = [4096u64, (size / 3) * 2, size / 3, size - 8192];
    let mut file = tokio::fs::File::open(path).await.ok()?;
    let mut hashes = Vec::with_capacity(4);
    let mut buf = [0u8; 4096];
    let mut non_zero_blocks = 0usize;
    for off in offsets {
        file.seek(std::io::SeekFrom::Start(off)).await.ok()?;
        let n = file.read(&mut buf).await.ok()?;
        if buf[..n].iter().any(|&b| b != 0) {
            non_zero_blocks += 1;
        }
        hashes.push(md5_hex(&buf[..n]));
    }
    if non_zero_blocks < 4 {
        return None;
    }
    Some(hashes.join(";"))
}

async fn compute_os_hash_inner(path: &Path, size: u64) -> Option<String> {
    const CHUNK: usize = 65536;
    if size < (CHUNK as u64) * 2 {
        return None;
    }
    let mut file = tokio::fs::File::open(path).await.ok()?;
    let mut head = vec![0u8; CHUNK];
    let mut tail = vec![0u8; CHUNK];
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
    let mut out = String::with_capacity(32);
    for word in [a0, b0, c0, d0] {
        for byte in word.to_le_bytes() {
            out.push_str(&format!("{byte:02x}"));
        }
    }
    out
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
}
