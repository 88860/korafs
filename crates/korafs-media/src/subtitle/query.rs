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
    pub file_hash: Option<String>,
    pub os_moviehash: Option<String>,
    pub file_size: Option<u64>,
    pub embedded_title: Option<String>,
    pub languages: Vec<String>,
}

fn clean_title_candidate(raw: &str) -> String {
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
    // 纯数字且像集数或编号（如 01, 123）或极短纯 ASCII 乱码
    t.chars().all(|c| c.is_ascii_digit() || c == ' ') && t.len() <= 5
}

pub fn extract_catalog_code(raw: &str) -> Option<String> {
    let stem = raw.rsplit_once('.').map(|(s, _)| s).unwrap_or(raw);
    let upper = stem.to_uppercase();
    let fc2_re = Regex::new(r"FC2[-_ ]?PPV[-_ ]?(\d{5,7})").unwrap();
    if let Some(cap) = fc2_re.captures(&upper) {
        return Some(format!("FC2-PPV-{}", &cap[1]));
    }
    let std_re = Regex::new(r"(?:^|[^A-Z0-9])([A-Z]{2,6})[-_ ]?(\d{3,5})(?:[^0-9]|$)").unwrap();
    for cap in std_re.captures_iter(&upper) {
        let prefix = &cap[1];
        if matches!(
            prefix,
            "SHA" | "ISO" | "UTF" | "WIN" | "TCP" | "UDP" | "HTTP" | "HTTPS"
                | "PORT" | "PART" | "DISC" | "EP" | "SE" | "VOL" | "FPS"
                | "BIT" | "HDR" | "SDR" | "AAC" | "DDP" | "DTS" | "AVC" | "HEVC" | "WEBDL"
        ) {
            continue;
        }
        return Some(format!("{}-{}", prefix, &cap[2]));
    }
    None
}

pub fn parse_query(
    filename: &str,
    parent_name: Option<&str>,
    embedded_title: Option<&str>,
    file_hash: Option<String>,
    os_moviehash: Option<String>,
    file_size: Option<u64>,
    languages: Vec<String>,
) -> SubtitleQuery {
    let stem = filename.rsplit_once('.').map(|(s, _)| s).unwrap_or(filename);
    let catalog_code = extract_catalog_code(filename)
        .or_else(|| parent_name.and_then(extract_catalog_code));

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
        file_hash,
        os_moviehash,
        file_size,
        embedded_title: embedded_title.map(String::from),
        languages,
    }
}

/// 通过豆瓣中文片名优先反查（含精确年份）+ IMDb 精确年份联想，彻底杜绝中文片名错配旧版电影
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
    let clean_q = year_re.replace_all(trimmed, " ").trim().to_string();
    let search_q = if clean_q.is_empty() { trimmed } else { clean_q.as_str() };

    // 1. 中文/非纯 ASCII 片名：必须先走豆瓣联想拿官方英文原名 + 准确上映年份，严禁先用中文模糊搜 IMDb 错配老片
    if !search_q.is_ascii() {
        let mut douban_queries = vec![search_q.to_string()];
        for seg in search_q.split([':', '：', ' ']).map(str::trim) {
            if seg.chars().count() >= 2 && !douban_queries.iter().any(|x| x == seg) {
                douban_queries.push(seg.to_string());
            }
        }
        for dq in &douban_queries {
            if let Some((en_sub, db_year)) = query_douban_english_alias(client, dq, target_year).await {
                let y = target_year.or(db_year);
                if let Some(hit) = query_imdb_suggest(client, &en_sub, y).await {
                    return Some(hit);
                }
                return Some((String::new(), en_sub));
            }
        }
    }

    // 2. 纯英文片名或豆瓣未命中时，走 IMDb 联想
    if let Some(hit) = query_imdb_suggest(client, search_q, target_year).await {
        return Some(hit);
    }

    // 3. 多词失败时回退主标题核心前缀再查一次
    if let Some(short_q) = search_q.split([':', '：', ' ']).next().map(str::trim).filter(|s| s.chars().count() >= 2 && *s != search_q)
        && let Some(hit) = query_imdb_suggest(client, short_q, target_year).await
    {
        return Some(hit);
    }

    None
}

async fn query_imdb_suggest(client: &reqwest::Client, q: &str, target_year: Option<i64>) -> Option<(String, String)> {
    let encoded = utf8_percent_encode(q, NON_ALPHANUMERIC).to_string();
    let url = format!("https://v3.sg.media-imdb.com/suggestion/x/{}.json", encoded);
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
        // 年份差异过大（如 2026 新片错配到 1992 老片）时绝不乱配，返回 None 让调用方保留正确英文名
        return None;
    }
    candidates.into_iter().next().map(|(id, t, _)| (id, t))
}

async fn query_douban_english_alias(client: &reqwest::Client, q: &str, target_year: Option<i64>) -> Option<(String, Option<i64>)> {
    let encoded = utf8_percent_encode(q, NON_ALPHANUMERIC).to_string();
    let url = format!("https://movie.douban.com/j/subject_suggest?q={}", encoded);
    let resp = client.get(&url).header("User-Agent", "Mozilla/5.0").send().await.ok()?;
    let arr: Vec<serde_json::Value> = resp.json().await.ok()?;
    let picked = target_year
        .and_then(|ty| arr.iter().find(|v| v["year"].as_str().and_then(|y| y.parse::<i64>().ok()) == Some(ty)))
        .or_else(|| arr.iter().find(|v| v["type"].as_str() == Some("movie")))
        .or_else(|| arr.first())?;
    let sub_title = picked["sub_title"].as_str().unwrap_or("").trim();
    if sub_title.chars().any(|c| c.is_ascii_alphabetic()) {
        let y = picked["year"].as_str().and_then(|s| s.parse::<i64>().ok());
        Some((sub_title.to_string(), y))
    } else {
        None
    }
}

/// 同时计算射手 filehash 与 OpenSubtitles 64-bit moviehash（文件名为乱码或未命名时亦可精准命中）
pub async fn compute_file_fingerprints(path: &Path) -> (Option<String>, Option<String>, Option<u64>) {
    let Ok(meta) = tokio::fs::metadata(path).await else {
        return (None, None, None);
    };
    let size = meta.len();
    let shooter = compute_shooter_hash_inner(path, size).await;
    let os_hash = compute_os_hash_inner(path, size).await;
    (shooter, os_hash, Some(size))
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
    // 若稀疏预分配尾部等区块全为 0，说明尚未下载完毕，跳过错误指纹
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
    Some(format!("{:016x}", hash))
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
            out.push_str(&format!("{:02x}", byte));
        }
    }
    out
}
