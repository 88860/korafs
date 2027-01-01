use crate::subtitle::query::SubtitleQuery;
use korafs_core::config::SubtitleProviderConfig;
use percent_encoding::{utf8_percent_encode, NON_ALPHANUMERIC};
use serde::{Deserialize, Serialize};
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubtitleCandidate {
    pub id: String,
    pub provider: String,
    pub title: String,
    pub lang: String,
    pub format: String,
    pub score: i32,
    pub download_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<i64>,
    #[serde(default)]
    pub hash_matched: bool,
}

pub trait SubtitleProvider: Send + Sync {
    fn search<'a>(&'a self, query: &'a SubtitleQuery) -> Pin<Box<dyn Future<Output = Result<Vec<SubtitleCandidate>, String>> + Send + 'a>>;
}

pub struct LocalRepoProvider { pub name: String, pub root: PathBuf }

fn infer_local_sub_lang(fname: &str) -> &'static str {
    let low = fname.to_ascii_lowercase();
    if low.contains(".en.") || low.contains(".eng.") || low.contains("_en.") || low.contains("-en.") {
        "en"
    } else if low.contains(".ja.") || low.contains(".jpn.") || low.contains("_ja.") || low.contains("-ja.") {
        "ja"
    } else if low.contains(".ko.") || low.contains(".kor.") || low.contains("_ko.") || low.contains("-ko.") {
        "ko"
    } else if low.contains("cht") || low.contains("zh-tw") || low.contains("zh_tw") || low.contains("繁") || low.contains("big5") {
        "zh-tw"
    } else if low.contains("chs") || low.contains("zh-cn") || low.contains("zh_cn") || low.contains("简") || low.contains("gb") || low.contains("中") {
        "zh-cn"
    } else {
        "all"
    }
}

impl SubtitleProvider for LocalRepoProvider {
    fn search<'a>(&'a self, query: &'a SubtitleQuery) -> Pin<Box<dyn Future<Output = Result<Vec<SubtitleCandidate>, String>> + Send + 'a>> {
        Box::pin(async move {
            let mut out = Vec::new();
            let needle = query.catalog_code.as_deref().unwrap_or(&query.parsed_title).to_lowercase();
            if needle.is_empty() { return Ok(out); }
            if let Ok(mut rd) = tokio::fs::read_dir(&self.root).await {
                while let Ok(Some(ent)) = rd.next_entry().await {
                    let fname = ent.file_name().to_string_lossy().into_owned();
                    if fname.to_lowercase().contains(&needle) {
                        let ext = fname.rsplit_once('.').map(|(_, e)| e.to_lowercase()).unwrap_or_default();
                        if matches!(ext.as_str(), "srt" | "ass" | "ssa" | "vtt") {
                            out.push(SubtitleCandidate {
                                id: fname.clone(), provider: self.name.clone(), title: fname.clone(),
                                lang: infer_local_sub_lang(&fname).into(), format: ext, score: 100, download_url: format!("local://{fname}"), duration_ms: None, hash_matched: false });
                        }
                    }
                }
            }
            Ok(out)
        })
    }
}

pub fn normalize_lang_code(raw: &str) -> String {
    let low = raw.trim().to_ascii_lowercase();
    match low.as_str() {
        "chi" | "zho" | "zh" | "chs" | "zhs" | "cn" | "zh-cn" => "zh-cn".into(),
        "zht" | "cht" | "tw" | "zh-tw" | "zh-hk" => "zh-tw".into(),
        "eng" | "en" => "en".into(),
        "jpn" | "ja" | "jp" => "ja".into(),
        "kor" | "ko" | "kr" => "ko".into(),
        "fre" | "fra" | "fr" => "fr".into(),
        "spa" | "spl" | "es" => "es".into(),
        "ger" | "deu" | "de" => "de".into(),
        "rus" | "ru" => "ru".into(),
        "por" | "pob" | "pt" => "pt".into(),
        "ita" | "it" => "it".into(),
        "tha" | "th" => "th".into(),
        "vie" | "vi" => "vi".into(),
        "ara" | "ar" => "ar".into(),
        _ if (2..=3).contains(&low.len()) && low.bytes().all(|b| b.is_ascii_lowercase()) => low,
        _ => String::new(),
    }
}

fn os_sublanguage_id(norm: &str) -> Option<&'static str> {
    match norm {
        "zh-cn" => Some("chi"),
        "zh-tw" => Some("zht"),
        "en" => Some("eng"),
        "ja" => Some("jpn"),
        "ko" => Some("kor"),
        "fr" => Some("fre"),
        "es" => Some("spa"),
        "de" => Some("ger"),
        "ru" => Some("rus"),
        "pt" => Some("por"),
        "it" => Some("ita"),
        "th" => Some("tha"),
        "vi" => Some("vie"),
        "ar" => Some("ara"),
        _ => None,
    }
}

pub struct OpenSubtitlesProvider { pub name: String, pub api_key: String, pub client: reqwest::Client }

impl SubtitleProvider for OpenSubtitlesProvider {
    fn search<'a>(&'a self, query: &'a SubtitleQuery) -> Pin<Box<dyn Future<Output = Result<Vec<SubtitleCandidate>, String>> + Send + 'a>> {
        Box::pin(async move {
            if !self.api_key.is_empty() {
                let target = query.languages.first().map(|s| s.to_lowercase()).unwrap_or_else(|| "zh-cn".into());
                let os_langs = match target.as_str() {
                    "all" => String::new(),
                    "zh-cn" | "zh" | "chs" | "cn" => "zh-cn".to_string(),
                    "zh-tw" | "cht" | "zht" => "zh-tw".to_string(),
                    other => normalize_lang_code(other),
                };
                let mut params: Vec<(&str, String)> = Vec::new();
                if !os_langs.is_empty() {
                    params.push(("languages", os_langs));
                }
                if let Some(mh) = query.os_moviehash.as_deref().filter(|s| !s.is_empty()) {
                    params.push(("moviehash", mh.to_string()));
                }
                if let Some(sv) = query.season {
                    params.push(("season_number", sv.to_string()));
                }
                if let Some(ev) = query.episode {
                    params.push(("episode_number", ev.to_string()));
                }
                let q_str = query.english_title.as_deref().unwrap_or(&query.parsed_title);
                if let Some(tt) = &query.imdb_id {
                    params.push(("imdb_id", tt.trim_start_matches("tt").to_string()));
                } else {
                    params.push(("query", q_str.to_string()));
                }
                let resp = self.client
                    .get("https://api.opensubtitles.com/api/v1/subtitles")
                    .header("Api-Key", &self.api_key)
                    .header("User-Agent", korafs_core::build_info::USER_AGENT)
                    .query(&params)
                    .send().await.map_err(|e| e.without_url().to_string())?;
                let v: serde_json::Value = super::read_json_bounded(resp, 4 * 1024 * 1024).await?;
                let mut out = Vec::new();
                if let Some(arr) = v["data"].as_array() {
                    for item in arr.iter().take(15) {
                        let attr = &item["attributes"];
                        let Some(fid_num) = attr["files"][0]["file_id"].as_i64().filter(|&n| n > 0) else {
                            continue;
                        };
                        let fid = fid_num.to_string();
                        let norm_lang = normalize_lang_code(attr["language"].as_str().unwrap_or("en"));
                        let hash_matched = attr["moviehash_match"].as_bool().unwrap_or(false);
                        out.push(SubtitleCandidate {
                            id: fid.clone(),
                            provider: self.name.clone(),
                            title: attr["release"].as_str().unwrap_or("subtitle").into(),
                            lang: if norm_lang.is_empty() { "en".into() } else { norm_lang },
                            format: "srt".into(),
                            score: if hash_matched { 102 } else { 90 },
                            download_url: format!("opensubtitles://{fid}"),
                            duration_ms: None,
                            hash_matched,
                        });
                    }
                }
                return Ok(out);
            }

            let mut out = Vec::new();
            let mut seen = std::collections::HashSet::new();
            let target = query.languages.first().map(|s| s.to_lowercase()).unwrap_or_else(|| "zh-cn".into());
            let os_sub_langs: Vec<(&'static str, String, i32)> = match target.as_str() {
                "zh-tw" => vec![("zht", "zh-tw".into(), 100), ("chi", "zh-tw".into(), 88)],
                "en" => vec![("eng", "en".into(), 98)],
                "ja" => vec![("jpn", "ja".into(), 98)],
                "ko" => vec![("kor", "ko".into(), 98)],
                "all" => vec![
                    ("chi", "zh-cn".into(), 100),
                    ("zht", "zh-tw".into(), 94),
                    ("eng", "en".into(), 90),
                    ("jpn", "ja".into(), 86),
                    ("kor", "ko".into(), 86),
                ],
                "zh-cn" | "zh" | "chs" | "cn" => vec![("chi", "zh-cn".into(), 100), ("zht", "zh-tw".into(), 90)],
                other => os_sublanguage_id(other)
                    .map(|id| vec![(id, other.to_string(), 98)])
                    .unwrap_or_else(|| vec![("chi", "zh-cn".into(), 100), ("zht", "zh-tw".into(), 90)]),
            };

            let mut tasks = Vec::new();
            // 0. 最高优先级：文件 64-bit 指纹精确命中（并发请求）
            if let (Some(mh), Some(sz)) = (&query.os_moviehash, query.file_size) {
                for (sub_id, norm_lang, base_score) in &os_sub_langs {
                    let client = self.client.clone();
                    let url = format!("https://rest.opensubtitles.org/search/moviebytesize-{sz}/moviehash-{mh}/sublanguageid-{sub_id}");
                    let norm_lang = norm_lang.clone();
                    let base_score = *base_score;
                    tasks.push(tokio::spawn(async move {
                        let mut found = Vec::new();
                        if let Ok(resp) = client.get(&url).header("User-Agent", "TemporaryUserAgent").send().await
                            && let Ok(arr) = super::read_json_bounded::<Vec<serde_json::Value>>(resp, 4 * 1024 * 1024).await
                        {
                            for item in arr.into_iter().take(10) {
                                let link = item["SubDownloadLink"].as_str().unwrap_or("").to_string();
                                if link.is_empty() { continue; }
                                let fmt = item["SubFormat"].as_str().unwrap_or("srt").to_lowercase();
                                if !matches!(fmt.as_str(), "srt" | "ass" | "ssa" | "vtt") { continue; }
                                let title = item["SubFileName"].as_str().unwrap_or("subtitle").to_string();
                                found.push(SubtitleCandidate {
                                    id: item["IDSubtitleFile"].as_str().unwrap_or(&link).to_string(),
                                    provider: "opensubtitles-hash".into(),
                                    title,
                                    lang: norm_lang.clone(),
                                    format: fmt,
                                    score: base_score,
                                    download_url: link,
                                    duration_ms: None,
                                    hash_matched: true,
                                });
                            }
                        }
                        found
                    }));
                }
            }

            // 1. 优先用 IMDb ID 并发命中目标语言字幕与 Stremio OpenSubtitles v3 UTF-8 直链源
            if let Some(tt) = query.imdb_id.as_deref().filter(|s| !s.is_empty()) {
                let num = tt.trim_start_matches("tt");
                let ep_seg = match (query.season, query.episode) {
                    (Some(sv), Some(ev)) => format!("/episode-{ev}/season-{sv}"),
                    _ => String::new(),
                };
                for (sub_id, norm_lang, base_score) in &os_sub_langs {
                    let client = self.client.clone();
                    let prov_name = self.name.clone();
                    let url = format!("https://rest.opensubtitles.org/search{ep_seg}/imdbid-{num}/sublanguageid-{sub_id}");
                    let norm_lang = norm_lang.clone();
                    let base_score = *base_score;
                    tasks.push(tokio::spawn(async move {
                        let mut found = Vec::new();
                        if let Ok(resp) = client.get(&url).header("User-Agent", "TemporaryUserAgent").send().await
                            && let Ok(arr) = super::read_json_bounded::<Vec<serde_json::Value>>(resp, 4 * 1024 * 1024).await
                        {
                            for item in arr.into_iter().take(10) {
                                let link = item["SubDownloadLink"].as_str().unwrap_or("").to_string();
                                if link.is_empty() { continue; }
                                let fmt = item["SubFormat"].as_str().unwrap_or("srt").to_lowercase();
                                if !matches!(fmt.as_str(), "srt" | "ass" | "ssa" | "vtt") { continue; }
                                let title = item["SubFileName"].as_str().unwrap_or("subtitle").to_string();
                                found.push(SubtitleCandidate {
                                    id: item["IDSubtitleFile"].as_str().unwrap_or(&link).to_string(),
                                    provider: prov_name.clone(),
                                    title,
                                    lang: norm_lang.clone(),
                                    format: fmt,
                                    score: base_score - 2,
                                    download_url: link,
                                    duration_ms: None,
                                    hash_matched: false,
                                });
                            }
                        }
                        found
                    }));
                }

                let client = self.client.clone();
                let stremio_url = match (query.season, query.episode) {
                    (Some(sv), Some(ev)) => format!("https://opensubtitles-v3.strem.io/subtitles/series/{tt}:{sv}:{ev}.json"),
                    _ => format!("https://opensubtitles-v3.strem.io/subtitles/movie/{tt}.json"),
                };
                let target_owned = target.clone();
                tasks.push(tokio::spawn(async move {
                    let mut found = Vec::new();
                    let mut per_lang_counts: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
                    let per_lang_cap = if target_owned == "all" { 6 } else { 20 };
                    if let Ok(resp) = client.get(stremio_url).header("User-Agent", "Mozilla/5.0").send().await
                        && let Ok(v) = super::read_json_bounded::<serde_json::Value>(resp, 4 * 1024 * 1024).await
                        && let Some(subs) = v["subtitles"].as_array()
                    {
                        for s in subs {
                            let raw_lang = s["lang"].as_str().unwrap_or("");
                            let norm_lang = normalize_lang_code(raw_lang);
                            if norm_lang.is_empty() {
                                continue;
                            }
                            let lang_ok = match target_owned.as_str() {
                                "all" => matches!(norm_lang.as_str(), "zh-cn" | "zh-tw" | "en" | "ja" | "ko"),
                                "zh-tw" => norm_lang == "zh-tw" || norm_lang == "zh-cn",
                                "zh-cn" | "zh" | "chs" | "cn" => norm_lang == "zh-cn" || norm_lang == "zh-tw",
                                other => norm_lang == other,
                            };
                            if !lang_ok {
                                continue;
                            }
                            let cnt = per_lang_counts.entry(norm_lang.clone()).or_insert(0);
                            if *cnt >= per_lang_cap {
                                continue;
                            }
                            let link = s["url"].as_str().unwrap_or("").to_string();
                            if link.is_empty() { continue; }
                            let fname = s["subtitleFileName"].as_str().unwrap_or("subtitle.srt");
                            let clean_name = fname.rsplit(['\\', '/']).next().unwrap_or(fname).to_string();
                            let ext = clean_name.rsplit_once('.').map(|(_, e)| e.to_lowercase()).unwrap_or_else(|| "srt".into());
                            let sc = match norm_lang.as_str() {
                                "zh-cn" | "zh-tw" => 96,
                                _ => 84,
                            };
                            *cnt += 1;
                            found.push(SubtitleCandidate {
                                id: s["id"].as_str().unwrap_or(&link).to_string(),
                                provider: "opensubtitles-v3".into(),
                                title: clean_name,
                                lang: norm_lang,
                                format: if matches!(ext.as_str(), "srt" | "ass" | "ssa" | "vtt") { ext } else { "srt".into() },
                                score: sc,
                                download_url: link,
                                duration_ms: None,
                                hash_matched: false,
                            });
                        }
                    }
                    found
                }));
            } else if query.catalog_code.is_none() {
                // 3. 无 IMDb ID 且非 AV 番号时，仅当存在有效 ASCII 英文词才并发走 query 搜索
                let ascii_source = query.english_title.as_deref().unwrap_or(&query.parsed_title);
                let ascii_only: String = ascii_source
                    .chars()
                    .map(|c| if c.is_ascii_alphanumeric() || c == ' ' { c } else { ' ' })
                    .collect();
                let trimmed = ascii_only.split_whitespace().collect::<Vec<_>>().join(" ");
                if trimmed.len() >= 2 {
                    let q_enc = utf8_percent_encode(&trimmed, NON_ALPHANUMERIC).to_string();
                    for (sub_id, norm_lang, base_score) in &os_sub_langs {
                        let client = self.client.clone();
                        let prov_name = self.name.clone();
                        let url = format!("https://rest.opensubtitles.org/search/query-{q_enc}/sublanguageid-{sub_id}");
                        let norm_lang = norm_lang.clone();
                        let base_score = *base_score;
                        tasks.push(tokio::spawn(async move {
                            let mut found = Vec::new();
                            if let Ok(resp) = client.get(&url).header("User-Agent", "TemporaryUserAgent").send().await
                                && let Ok(arr) = super::read_json_bounded::<Vec<serde_json::Value>>(resp, 4 * 1024 * 1024).await
                            {
                                for item in arr.into_iter().take(10) {
                                    let link = item["SubDownloadLink"].as_str().unwrap_or("").to_string();
                                    if link.is_empty() { continue; }
                                    let fmt = item["SubFormat"].as_str().unwrap_or("srt").to_lowercase();
                                    if !matches!(fmt.as_str(), "srt" | "ass" | "ssa" | "vtt") { continue; }
                                    let title = item["SubFileName"].as_str().unwrap_or("subtitle").to_string();
                                    found.push(SubtitleCandidate {
                                        id: item["IDSubtitleFile"].as_str().unwrap_or(&link).to_string(),
                                        provider: prov_name.clone(),
                                        title,
                                        lang: norm_lang.clone(),
                                        format: fmt,
                                        score: base_score - 8,
                                        download_url: link,
                                        duration_ms: None,
                                        hash_matched: false,
                                    });
                                }
                            }
                            found
                        }));
                    }
                }
            }

            for t in tasks {
                if let Ok(list) = t.await {
                    for c in list {
                        if seen.insert(c.download_url.clone()) {
                            out.push(c);
                        }
                    }
                }
            }
            Ok(out)
        })
    }
}

pub struct ShooterProvider { pub name: String, pub client: reqwest::Client }

impl SubtitleProvider for ShooterProvider {
    fn search<'a>(&'a self, query: &'a SubtitleQuery) -> Pin<Box<dyn Future<Output = Result<Vec<SubtitleCandidate>, String>> + Send + 'a>> {
        Box::pin(async move {
            // 仅在存在文件哈希时调用射手指纹接口精确匹配
            let Some(hash) = query.file_hash.as_deref() else {
                return Ok(vec![]);
            };
            let pathinfo = if query.parsed_title.is_empty() { &query.filename } else { &query.parsed_title };
            let target = query.languages.first().map(|s| s.to_lowercase()).unwrap_or_else(|| "zh-cn".into());
            let shooter_langs: &[(&str, &str)] = match target.as_str() {
                "en" => &[("Eng", "en")],
                "all" => &[("Chn", "zh-cn"), ("Eng", "en")],
                "zh-tw" => &[("Chn", "zh-tw")],
                "zh-cn" | "zh" | "chs" | "cn" => &[("Chn", "zh-cn")],
                _ => &[],
            };
            let mut out = Vec::new();
            let mut seen = std::collections::HashSet::new();
            for &(lang_code, lang_label) in shooter_langs {
                let resp = self.client
                    .post("https://www.shooter.cn/api/subapi.php")
                    .form(&[
                        ("filehash", hash),
                        ("pathinfo", pathinfo.as_str()),
                        ("format", "json"),
                        ("lang", lang_code),
                    ])
                    .send().await;
                if let Ok(r) = resp
                    && let Ok(arr) = super::read_json_bounded::<Vec<serde_json::Value>>(r, 4 * 1024 * 1024).await
                {
                    for (idx, item) in arr.into_iter().take(6).enumerate() {
                        let desc = item["Desc"].as_str().unwrap_or("").trim();
                        if let Some(files) = item["Files"].as_array() {
                            for f in files {
                                let link = f["Link"].as_str().unwrap_or("").to_string();
                                let ext = f["Ext"].as_str().unwrap_or("srt").to_lowercase();
                                if link.is_empty() || !matches!(ext.as_str(), "srt" | "ass" | "ssa" | "vtt") || !seen.insert(link.clone()) {
                                    continue;
                                }
                                let title = if desc.is_empty() {
                                    format!("{} ({} #{})", query.parsed_title, lang_label, idx + 1)
                                } else {
                                    desc.to_string()
                                };
                                out.push(SubtitleCandidate {
                                    id: format!("shooter-{}-{}", lang_code, out.len()),
                                    provider: self.name.clone(),
                                    title,
                                    lang: lang_label.into(),
                                    format: ext,
                                    score: 99,
                                    download_url: link, duration_ms: None, hash_matched: true });
                            }
                        }
                    }
                }
            }
            Ok(out)
        })
    }
}

pub struct CustomHttpProvider { pub name: String, pub endpoint: String, pub client: reqwest::Client }

#[derive(Deserialize)]
struct CustomHttpResp { items: Vec<CustomHttpItem> }
#[derive(Deserialize)]
struct CustomHttpItem { id: String, title: String, lang: String, format: String, score: i32, download_url: String }

impl SubtitleProvider for CustomHttpProvider {
    fn search<'a>(&'a self, query: &'a SubtitleQuery) -> Pin<Box<dyn Future<Output = Result<Vec<SubtitleCandidate>, String>> + Send + 'a>> {
        Box::pin(async move {
            super::validate_public_http_url(&self.endpoint)
                .await
                .map_err(|e| e.to_string())?;
            let resp = self.client.post(&self.endpoint).json(query).send().await.map_err(|e| e.to_string())?;
            if resp.status().is_redirection() {
                return Err("custom subtitle provider redirect blocked".into());
            }
            let data: CustomHttpResp = super::read_json_bounded(resp, 4 * 1024 * 1024).await?;
            Ok(data.items.into_iter().map(|i| SubtitleCandidate {
                id: i.id, provider: self.name.clone(), title: i.title, lang: i.lang,
                format: i.format, score: i.score, download_url: i.download_url, duration_ms: None, hash_matched: false }).collect())
        })
    }
}

fn encode_url_path_bytes(p: &str, escape_delims: bool) -> String {
    let mut out = String::with_capacity(p.len() + 16);
    for &b in p.as_bytes() {
        match b {
            b' ' => out.push_str("%20"),
            b'[' => out.push_str("%5B"),
            b']' => out.push_str("%5D"),
            b'#' if escape_delims => out.push_str("%23"),
            b'?' if escape_delims => out.push_str("%3F"),
            0x80..=0xFF => out.push_str(&format!("%{b:02X}")),
            _ => out.push(b as char),
        }
    }
    out
}

pub fn encode_raw_url_path(p: &str) -> String {
    if let Some(scheme_pos) = p.find("://") {
        let after_scheme = scheme_pos + 3;
        let path_start = p[after_scheme..]
            .find(['/', '?', '#'])
            .map(|rel| after_scheme + rel)
            .unwrap_or(p.len());
        let (origin, rest) = p.split_at(path_start);
        return format!("{origin}{}", encode_url_path_bytes(rest, false));
    }
    encode_url_path_bytes(p, true)
}

/// 经线上实测验证的 AV / 番号多语种字幕源（SubtitleCat，支持番号直搜与简中/繁中/英/日/韩 SRT 下载）
pub struct SubtitleCatProvider {
    pub name: String,
    pub client: reqwest::Client,
}

impl SubtitleProvider for SubtitleCatProvider {
    fn search<'a>(&'a self, query: &'a SubtitleQuery) -> Pin<Box<dyn Future<Output = Result<Vec<SubtitleCandidate>, String>> + Send + 'a>> {
        Box::pin(async move {
            let catalog_code = query
                .catalog_code
                .clone()
                .or_else(|| crate::subtitle::query::extract_catalog_code(&query.parsed_title));
            let base_term = if let Some(code) = &catalog_code {
                code.clone()
            } else if let Some(en) = query.english_title.as_deref().map(str::trim).filter(|s| s.len() >= 2) {
                en.to_string()
            } else if query.parsed_title.trim().chars().count() >= 2 {
                query.parsed_title.trim().to_string()
            } else {
                return Ok(vec![]);
            };
            let search_term = match (catalog_code.is_none(), query.season, query.episode) {
                (true, Some(sv), Some(ev)) if !base_term.to_lowercase().contains(&format!("s{sv:02}e{ev:02}")) => {
                    format!("{base_term} S{sv:02}E{ev:02}")
                }
                _ => base_term,
            };
            let q_enc = utf8_percent_encode(&search_term, NON_ALPHANUMERIC).to_string();
            let search_url = format!("https://www.subtitlecat.com/index.php?search={q_enc}");
            let ua = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 Chrome/124.0 Safari/537.36";

            let resp = self
                .client
                .get(&search_url)
                .header("User-Agent", ua)
                .send()
                .await
                .map_err(|e| e.without_url().to_string())?;
            let html = super::read_text_bounded(resp, 4 * 1024 * 1024).await?;

            static ROW_RE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
                regex::Regex::new(r#"<a href="(subs/\d+/[^"]+\.html)">([^<]+)</a>"#).unwrap()
            });
            static SRT_RE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
                regex::Regex::new(r#"href="(/subs/\d+/[^"]+\.srt)""#).unwrap()
            });
            static CN_TAG_RE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
                regex::Regex::new(r"(?i)(-c\b|cn|chs|cht|zh|whisperjav|色花堂|中字|中文|简体|繁体|字幕)").unwrap()
            });
            let code_flat = catalog_code.as_deref().map(|c| c.to_lowercase().replace(['-', '_'], ""));
            let term_words: Vec<String> = search_term
                .to_lowercase()
                .split(|c: char| !c.is_alphanumeric())
                .filter(|w| w.chars().count() >= 2)
                .map(String::from)
                .collect();

            let target = query.languages.first().map(|s| s.to_lowercase()).unwrap_or_else(|| "zh-cn".into());
            let prefer_cn = matches!(target.as_str(), "zh-cn" | "zh-tw" | "zh" | "chs" | "cht" | "cn" | "all");
            let mut pages: Vec<(i32, String, String)> = Vec::new();
            for cap in ROW_RE.captures_iter(&html) {
                let href = cap[1].to_string();
                let title = cap[2].trim().to_string();
                // 若当前查询带明确季集号，直接剔除明显属于其他季集的字幕页面
                if let (Some(qs), Some(qe)) = (query.season, query.episode) {
                    let (ts, te) = crate::subtitle::query::extract_season_episode(&title);
                    if (ts.is_some() && ts != Some(qs)) || (te.is_some() && te != Some(qe)) {
                        continue;
                    }
                }
                let tlow = title.to_lowercase();
                let tflat = tlow.replace(['-', '_'], "");
                let mut prio = 0;
                if let Some(cf) = &code_flat {
                    let fc2_num = cf.strip_prefix("fc2ppv");
                    let exact_hit = tflat.contains(cf)
                        || fc2_num.is_some_and(|num| tflat.contains("fc2") && tflat.contains(num));
                    if exact_hit {
                        prio += 22;
                    }
                } else if !term_words.is_empty() {
                    let matched = term_words.iter().filter(|w| tlow.contains(w.as_str())).count();
                    if matched * 2 >= term_words.len() {
                        prio += 10 + (matched as i32) * 3;
                    }
                }
                if prefer_cn && CN_TAG_RE.is_match(&title) {
                    prio += 8;
                }
                if prio > 0 {
                    pages.push((prio, href, title));
                }
            }
            pages.sort_by_key(|x| std::cmp::Reverse(x.0));
            pages.truncate(if code_flat.is_some() { 6 } else { 8 });

            let mut handles = Vec::new();
            for (prio, href, title) in pages {
                let client = self.client.clone();
                let durl = format!("https://www.subtitlecat.com/{}", encode_raw_url_path(&href));
                handles.push(tokio::spawn(async move {
                    let Ok(resp) = client.get(&durl).header("User-Agent", ua).send().await else {
                        return None;
                    };
                    let Ok(dhtml) = super::read_text_bounded(resp, 4 * 1024 * 1024).await else {
                        return None;
                    };
                    Some((prio, title, dhtml))
                }));
            }

            let mut out = Vec::new();
            let mut seen = std::collections::HashSet::new();
            for h in handles {
                let Ok(Some((prio, title, dhtml))) = h.await else {
                    continue;
                };
                let native_cn = CN_TAG_RE.is_match(&title);
                for cap in SRT_RE.captures_iter(&dhtml) {
                    let lk = &cap[1];
                    let low = lk.to_lowercase();
                    let (lang, lang_label, bonus) = if low.ends_with("-zh-cn.srt") {
                        ("zh-cn", "简中", if catalog_code.is_some() { 22 } else { 10 })
                    } else if low.ends_with("-zh-tw.srt") {
                        ("zh-tw", "繁中", if catalog_code.is_some() { 16 } else { 6 })
                    } else if low.ends_with("-en.srt") {
                        ("en", "EN", 6)
                    } else if low.ends_with("-ja.srt") {
                        ("ja", "JP", 6)
                    } else if low.ends_with("-ko.srt") {
                        ("ko", "KR", 6)
                    } else if low.ends_with("-fr.srt") {
                        ("fr", "FR", 6)
                    } else if low.ends_with("-es.srt") {
                        ("es", "ES", 6)
                    } else if low.ends_with("-de.srt") {
                        ("de", "DE", 6)
                    } else if low.ends_with("-ru.srt") {
                        ("ru", "RU", 6)
                    } else if low.ends_with("-pt.srt") {
                        ("pt", "PT", 6)
                    } else if low.ends_with("-it.srt") {
                        ("it", "IT", 6)
                    } else if low.ends_with("-th.srt") {
                        ("th", "TH", 6)
                    } else if low.ends_with("-vi.srt") {
                        ("vi", "VI", 6)
                    } else if low.ends_with("-ar.srt") {
                        ("ar", "AR", 6)
                    } else if low.ends_with("-orig.srt") {
                        if native_cn {
                            ("zh-cn", "原版中字", 22)
                        } else if catalog_code.is_some() || title.chars().any(|c| ('\u{3040}'..='\u{30FF}').contains(&c)) {
                            ("ja", "原版", 8)
                        } else {
                            continue;
                        }
                    } else {
                        continue;
                    };
                    let subcat_ok = match target.as_str() {
                        "all" => matches!(lang, "zh-cn" | "zh-tw" | "en" | "ja" | "ko"),
                        "zh-tw" => lang == "zh-tw" || lang == "zh-cn",
                        "zh-cn" | "zh" | "chs" | "cn" => lang == "zh-cn" || lang == "zh-tw",
                        other => lang == other,
                    };
                    if !subcat_ok {
                        continue;
                    }
                    let full_dl = format!("https://www.subtitlecat.com{}", encode_raw_url_path(lk));
                    if !seen.insert(full_dl.clone()) {
                        continue;
                    }
                    out.push(SubtitleCandidate {
                        id: format!("subcat-{}", out.len()),
                        provider: self.name.clone(),
                        title: format!("{title} [{lang_label}]"),
                        lang: lang.into(),
                        format: "srt".into(),
                        score: 66 + prio.min(14) + bonus,
                        download_url: full_dl, duration_ms: None, hash_matched: false });
                }
            }
            Ok(out)
        })
    }
}

pub struct SubdlProvider {
    pub name: String,
    pub api_key: String,
    pub client: reqwest::Client,
}

impl SubtitleProvider for SubdlProvider {
    fn search<'a>(
        &'a self,
        query: &'a SubtitleQuery,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<SubtitleCandidate>, String>> + Send + 'a>> {
        Box::pin(async move {
            let target = query.languages.first().map(|s| s.to_lowercase()).unwrap_or_else(|| "zh-cn".into());
            let subdl_upper = target.to_ascii_uppercase();
            let subdl_langs = match target.as_str() {
                "zh-tw" => "ZH_BG,ZH",
                "en" => "EN",
                "ja" => "JA",
                "ko" => "KO",
                "all" => "ZH,ZH_BG,EN,JA,KO",
                "zh-cn" | "zh" | "chs" | "cn" => "ZH",
                _ => subdl_upper.as_str(),
            };
            let q_str = query.english_title.as_deref().unwrap_or(&query.parsed_title);
            let mut req = self
                .client
                .get("https://api.subdl.com/api/v1/subtitles")
                .query(&[("api_key", self.api_key.as_str()), ("languages", subdl_langs), ("subs_per_page", "15")]);
            if let Some(sv) = query.season {
                req = req.query(&[("season_number", sv.to_string())]);
            }
            if let Some(ev) = query.episode {
                req = req.query(&[("episode_number", ev.to_string())]);
            }
            if let Some(tt) = query.imdb_id.as_deref().filter(|s| !s.is_empty()) {
                req = req.query(&[("imdb_id", tt)]);
            } else {
                req = req.query(&[("film_name", q_str)]);
            }
            let resp = req
                .send()
                .await
                .map_err(|e| e.without_url().to_string())?;
            let v: serde_json::Value = super::read_json_bounded(resp, 4 * 1024 * 1024).await?;
            let mut out = Vec::new();
            if let Some(arr) = v["subtitles"].as_array() {
                for item in arr.iter().take(12) {
                    let rel_url = item["url"].as_str().unwrap_or("").trim();
                    if rel_url.is_empty() {
                        continue;
                    }
                    let dl = if rel_url.starts_with("http") {
                        rel_url.to_string()
                    } else if rel_url.starts_with('/') {
                        format!("https://dl.subdl.com{rel_url}")
                    } else {
                        format!("https://dl.subdl.com/{rel_url}")
                    };
                    let title = item["release_name"]
                        .as_str()
                        .or_else(|| item["name"].as_str())
                        .unwrap_or("subdl")
                        .to_string();
                    let raw_lang = item["language"]
                        .as_str()
                        .or_else(|| item["lang"].as_str())
                        .unwrap_or("")
                        .to_ascii_lowercase();
                    let norm_lang = match raw_lang.as_str() {
                        "chinese bg code" | "zh_bg" | "zh-tw" | "traditional chinese" => "zh-tw".to_string(),
                        "chinese" | "zh" | "zh-cn" | "simplified chinese" => {
                            if target == "zh-tw" { "zh-tw".to_string() } else { "zh-cn".to_string() }
                        }
                        "english" => "en".to_string(),
                        "japanese" => "ja".to_string(),
                        "korean" => "ko".to_string(),
                        other => {
                            let n = normalize_lang_code(other);
                            if n.is_empty() {
                                if target == "all" { "zh-cn".to_string() } else { target.clone() }
                            } else {
                                n
                            }
                        }
                    };
                    let fmt = if rel_url.to_ascii_lowercase().ends_with(".ass") { "ass" } else { "srt" };
                    out.push(SubtitleCandidate {
                        id: format!("subdl-{}", out.len()),
                        provider: self.name.clone(),
                        title,
                        lang: norm_lang,
                        format: fmt.into(),
                        score: 92,
                        download_url: dl, duration_ms: None, hash_matched: false });
                }
            }
            Ok(out)
        })
    }
}

pub struct AssrtProvider {
    pub name: String,
    pub token: String,
    pub client: reqwest::Client,
}

impl SubtitleProvider for AssrtProvider {
    fn search<'a>(
        &'a self,
        query: &'a SubtitleQuery,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<SubtitleCandidate>, String>> + Send + 'a>> {
        Box::pin(async move {
            let target = query.languages.first().map(|s| s.to_lowercase()).unwrap_or_else(|| "zh-cn".into());
            if !matches!(target.as_str(), "zh-cn" | "zh-tw" | "zh" | "chs" | "cht" | "cn" | "en" | "all") {
                return Ok(vec![]);
            }
            let q_str = if !query.parsed_title.is_empty() {
                query.parsed_title.as_str()
            } else {
                query.filename.as_str()
            };
            if q_str.trim().len() < 2 {
                return Ok(vec![]);
            }
            let resp = self
                .client
                .get("https://api.assrt.net/v1/sub/search")
                .query(&[
                    ("token", self.token.as_str()),
                    ("q", q_str),
                    ("cnt", "12"),
                    ("no_muxer", "1"),
                ])
                .send()
                .await
                .map_err(|e| e.without_url().to_string())?;
            let v: serde_json::Value = super::read_json_bounded(resp, 4 * 1024 * 1024).await?;
            let mut out = Vec::new();
            if let Some(arr) = v["sub"]["subs"].as_array() {
                for item in arr {
                    let Some(id) = item["id"].as_i64() else {
                        continue;
                    };
                    let name = item["native_name"]
                        .as_str()
                        .filter(|s| !s.is_empty())
                        .or_else(|| item["videoname"].as_str())
                        .unwrap_or("assrt")
                        .to_string();
                    let lang_desc = item["lang"]["desc"].as_str().unwrap_or("");
                    let norm_lang = if lang_desc.contains("繁") {
                        "zh-tw"
                    } else if lang_desc.contains("英") && !lang_desc.contains("中") && !lang_desc.contains("双") {
                        "en"
                    } else {
                        "zh-cn"
                    };
                    let ok = match target.as_str() {
                        "all" => true,
                        "en" => norm_lang == "en",
                        "zh-tw" => norm_lang == "zh-tw" || norm_lang == "zh-cn",
                        _ => norm_lang == "zh-cn",
                    };
                    if !ok {
                        continue;
                    }
                    let subtype = item["subtype"].as_str().unwrap_or("srt").to_lowercase();
                    let fmt = if subtype.contains("ass") { "ass" } else { "srt" };
                    out.push(SubtitleCandidate {
                        id: format!("assrt-{id}"),
                        provider: self.name.clone(),
                        title: name,
                        lang: norm_lang.into(),
                        format: fmt.into(),
                        score: 95,
                        download_url: format!("assrt://{id}"), duration_ms: None, hash_matched: false });
                }
            }
            Ok(out)
        })
    }
}


fn infer_cn_sub_lang_and_fmt(title: &str) -> (&'static str, &'static str) {
    let lower = title.to_lowercase();
    let lang = if (lower.contains("繁") || lower.contains("cht") || lower.contains("zh-tw") || lower.contains("big5"))
        && !(lower.contains("简") || lower.contains("chs") || lower.contains("zh-cn") || lower.contains("gb"))
    {
        "zh-tw"
    } else {
        "zh-cn"
    };
    let fmt = if lower.contains("ass") || lower.contains("ssa") {
        "ass"
    } else if lower.contains("vtt") {
        "vtt"
    } else {
        "srt"
    };
    (lang, fmt)
}

fn strip_html_tags(raw: &str) -> String {
    static TAG_RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    static WS_RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let tag_re = TAG_RE.get_or_init(|| regex::Regex::new(r"<[^>]+>").unwrap());
    let ws_re = WS_RE.get_or_init(|| regex::Regex::new(r"\s+").unwrap());
    let cleaned = tag_re.replace_all(raw, " ");
    let decoded = cleaned
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&nbsp;", " ");
    ws_re.replace_all(decoded.trim(), " ").trim().to_string()
}

pub struct SubhdProvider {
    pub name: String,
    pub client: reqwest::Client,
}

impl SubtitleProvider for SubhdProvider {
    fn search<'a>(
        &'a self,
        query: &'a SubtitleQuery,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<SubtitleCandidate>, String>> + Send + 'a>> {
        Box::pin(async move {
            let target = query.languages.first().map(|s| s.to_lowercase()).unwrap_or_else(|| "zh-cn".into());
            if !matches!(target.as_str(), "zh-cn" | "zh-tw" | "zh" | "chs" | "cht" | "cn" | "all") {
                return Ok(vec![]);
            }
            let q_str = if !query.parsed_title.is_empty() {
                query.parsed_title.as_str()
            } else {
                query.english_title.as_deref().unwrap_or(&query.filename)
            };
            if q_str.trim().chars().count() < 2 {
                return Ok(vec![]);
            }
            let ua = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 Chrome/124.0 Safari/537.36";
            let q_enc = utf8_percent_encode(q_str.trim(), NON_ALPHANUMERIC).to_string();
            let url = format!("https://subhd.tv/search/{q_enc}");
            let resp = self
                .client
                .get(&url)
                .header("User-Agent", ua)
                .send()
                .await
                .map_err(|e| e.without_url().to_string())?;
            let html = super::read_text_bounded(resp, 4 * 1024 * 1024).await?;

            static SUBHD_LINK_RE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
                regex::Regex::new(r#"(?is)<a[^>]+href="(/a/[A-Za-z0-9]+)"[^>]*>(.*?)</a>"#).unwrap()
            });
            let mut out = Vec::new();
            let mut seen = std::collections::HashSet::new();
            for cap in SUBHD_LINK_RE.captures_iter(&html) {
                let href = cap[1].to_string();
                if !seen.insert(href.clone()) {
                    continue;
                }
                let title = strip_html_tags(&cap[2]);
                if title.len() < 2 {
                    continue;
                }
                let (lang, fmt) = infer_cn_sub_lang_and_fmt(&title);
                out.push(SubtitleCandidate {
                    id: format!("subhd-{}", href.trim_start_matches("/a/")),
                    provider: self.name.clone(),
                    title,
                    lang: lang.into(),
                    format: fmt.into(),
                    score: 94,
                    download_url: format!("subhd://https://subhd.tv{href}"), duration_ms: None, hash_matched: false });
                if out.len() >= 15 {
                    break;
                }
            }
            Ok(out)
        })
    }
}

/// 迅雷官方字幕库（国内覆盖率最高、免 Key、直链 SRT/ASS，自动过滤短预告片）
pub struct XunleiProvider {
    pub name: String,
    pub client: reqwest::Client,
}

fn has_word_token(hay: &str, needle: &str) -> bool {
    hay.split(|c: char| !c.is_ascii_alphanumeric())
        .any(|tok| tok.eq_ignore_ascii_case(needle))
}

impl XunleiProvider {
    pub(crate) async fn fetch_raw_items(
        client: &reqwest::Client,
        query: &SubtitleQuery,
        max_urls: usize,
        allow_en_fallback: bool,
    ) -> Vec<serde_json::Value> {
        let ua = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 Chrome/124.0 Safari/537.36";
        let mut req_urls: Vec<String> = Vec::new();
        let raw_fn = query.filename.trim();
        let cid_param = query.xunlei_cid.as_deref().filter(|c| c.len() == 40).unwrap_or("");
        if !cid_param.is_empty() && raw_fn.chars().count() >= 2 {
            let fn_enc = utf8_percent_encode(raw_fn, NON_ALPHANUMERIC).to_string();
            req_urls.push(format!(
                "https://api-shoulei-ssl.xunlei.com/oracle/subtitle?gcid=&cid={cid_param}&name={fn_enc}"
            ));
        }
        if let Some(code) = query.catalog_code.as_deref().filter(|c| c.len() >= 4) {
            let c_enc = utf8_percent_encode(code, NON_ALPHANUMERIC).to_string();
            let u = format!(
                "https://api-shoulei-ssl.xunlei.com/oracle/subtitle?gcid=&cid={cid_param}&name={c_enc}"
            );
            if !req_urls.contains(&u) {
                req_urls.push(u);
            }
        }
        if raw_fn.chars().count() >= 2 {
            let fn_enc = utf8_percent_encode(raw_fn, NON_ALPHANUMERIC).to_string();
            let u = format!("https://api-shoulei-ssl.xunlei.com/oracle/subtitle?gcid=&cid=&name={fn_enc}");
            if !req_urls.contains(&u) {
                req_urls.push(u);
            }
        }
        let clean = query.parsed_title.trim();
        if query.catalog_code.is_none() && clean.chars().count() >= 2 && !clean.eq_ignore_ascii_case(raw_fn) {
            let q_enc = utf8_percent_encode(clean, NON_ALPHANUMERIC).to_string();
            let u = format!("https://api-shoulei-ssl.xunlei.com/oracle/subtitle?gcid=&cid=&name={q_enc}");
            if !req_urls.contains(&u) {
                req_urls.push(u);
            }
        }
        req_urls.truncate(max_urls);

        let mut en_fallback_url: Option<String> = None;
        if allow_en_fallback
            && let Some(en) = query.english_title.as_deref().map(str::trim).filter(|s| s.len() >= 2)
            && !en.eq_ignore_ascii_case(clean)
        {
            let en_with_ep = match (query.season, query.episode) {
                (Some(sv), Some(ev)) => format!("{en} S{sv:02}E{ev:02}"),
                _ => en.to_string(),
            };
            let q_enc = utf8_percent_encode(&en_with_ep, NON_ALPHANUMERIC).to_string();
            en_fallback_url = Some(format!(
                "https://api-shoulei-ssl.xunlei.com/oracle/subtitle?name={q_enc}"
            ));
        }

        let mut raw_items: Vec<serde_json::Value> = Vec::new();
        let mut seen_urls = std::collections::HashSet::new();
        for url in req_urls {
            if let Ok(resp) = client.get(&url).header("User-Agent", ua).send().await
                && resp.status().is_success()
                && let Ok(v) = super::read_json_bounded::<serde_json::Value>(resp, 4 * 1024 * 1024).await
                && let Some(arr) = v["data"].as_array()
            {
                for item in arr {
                    let dl = item["url"].as_str().unwrap_or("").trim();
                    if dl.is_empty() || !seen_urls.insert(dl.to_string()) {
                        continue;
                    }
                    raw_items.push(item.clone());
                }
            }
            if raw_items.len() >= 30 {
                break;
            }
        }
        if raw_items.len() < 8
            && let Some(url) = en_fallback_url
            && let Ok(resp) = client.get(&url).header("User-Agent", ua).send().await
            && resp.status().is_success()
            && let Ok(v) = super::read_json_bounded::<serde_json::Value>(resp, 4 * 1024 * 1024).await
            && let Some(arr) = v["data"].as_array()
        {
            for item in arr {
                let dl = item["url"].as_str().unwrap_or("").trim();
                if dl.is_empty() || !seen_urls.insert(dl.to_string()) {
                    continue;
                }
                raw_items.push(item.clone());
            }
        }
        raw_items
    }

    pub(crate) fn titles_from_raw(items: &[serde_json::Value]) -> Vec<String> {
        let mut sorted: Vec<&serde_json::Value> = items.iter().collect();
        sorted.sort_by_key(|it| {
            let fp = it["fingerprintf_score"].as_f64().unwrap_or(0.0) > 0.0
                || matches!(it["mt"].as_i64().unwrap_or(5), 1..=3);
            let full = it["duration"].as_i64().unwrap_or(0) >= 600_000;
            std::cmp::Reverse((fp as u8, full as u8))
        });
        let mut out = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for it in sorted {
            let name = it["name"].as_str().unwrap_or("").trim();
            if name.len() >= 3 && seen.insert(name.to_lowercase()) {
                out.push(name.to_string());
                if out.len() >= 10 {
                    break;
                }
            }
        }
        out
    }

    pub(crate) fn map_raw_items(name_label: &str, query: &SubtitleQuery, raw_items: Vec<serde_json::Value>) -> Vec<SubtitleCandidate> {
        let target = query.languages.first().map(|s| s.to_lowercase()).unwrap_or_else(|| "zh-cn".into());
        if !matches!(target.as_str(), "all" | "zh-cn" | "zh-tw" | "zh" | "chs" | "cht" | "cn" | "en" | "ja" | "ko") {
            return Vec::new();
        }
        if raw_items.is_empty() {
            return Vec::new();
        }
        let video_is_long = query.duration_ms.is_some_and(|d| d >= 1_200_000);
        let has_full_length = video_is_long
            || raw_items
                .iter()
                .any(|it| it["duration"].as_i64().unwrap_or(0) >= 600_000);

        let mut out = Vec::new();
        let mut seen_title_dur = std::collections::HashSet::new();
        for item in raw_items {
            let dl = item["url"].as_str().unwrap_or("").trim().to_string();
            let ext = item["ext"].as_str().unwrap_or("srt").trim().to_lowercase();
            if dl.is_empty() || !matches!(ext.as_str(), "srt" | "ass" | "ssa" | "vtt") {
                continue;
            }
            let duration_ms = item["duration"].as_i64().unwrap_or(0);
            if has_full_length && duration_ms > 0 && duration_ms < 600_000 {
                continue;
            }
            let name = item["name"]
                .as_str()
                .filter(|s| !s.trim().is_empty())
                .or_else(|| item["simple_name"].as_str())
                .unwrap_or("xunlei.srt")
                .trim()
                .to_string();
            let simple_name = item["simple_name"].as_str().unwrap_or("").trim();
            let langs_joined: String = item["languages"]
                .as_array()
                .map(|arr| {
                    arr.iter()
                        .filter_map(|x| x.as_str())
                        .collect::<Vec<_>>()
                        .join(" ")
                })
                .unwrap_or_default();
            let combined_hint = format!("{langs_joined} {name} {simple_name}").to_lowercase();

            let norm_lang = if langs_joined.contains("简体")
                || has_word_token(&combined_hint, "chs")
                || combined_hint.contains("zh-cn")
                || combined_hint.contains("简中")
                || combined_hint.contains("简体")
            {
                "zh-cn"
            } else if langs_joined.contains("繁体")
                || has_word_token(&combined_hint, "cht")
                || combined_hint.contains("zh-tw")
                || combined_hint.contains("繁中")
                || combined_hint.contains("繁体")
                || combined_hint.contains("繁體")
                || combined_hint.contains("台灣")
            {
                "zh-tw"
            } else if langs_joined.contains("英")
                || combined_hint.contains("英文")
                || has_word_token(&combined_hint, "eng")
                || combined_hint.contains(".en.")
                || combined_hint.contains("_en.")
                || combined_hint.contains("-en.")
                || combined_hint.contains("[en]")
                || combined_hint.contains("english")
            {
                "en"
            } else if langs_joined.contains("日")
                || combined_hint.contains("日语")
                || combined_hint.contains("日文")
                || has_word_token(&combined_hint, "jpn")
                || combined_hint.contains(".ja.")
                || combined_hint.contains("japanese")
            {
                "ja"
            } else if langs_joined.contains("韩")
                || combined_hint.contains("韩语")
                || combined_hint.contains("韩文")
                || has_word_token(&combined_hint, "kor")
                || combined_hint.contains(".ko.")
                || combined_hint.contains("korean")
            {
                "ko"
            } else if langs_joined.contains("中")
                || combined_hint.contains("中文")
                || combined_hint.contains("双语")
                || target == "all"
            {
                "zh-cn"
            } else {
                continue;
            };

            let lang_ok = match target.as_str() {
                "all" => true,
                "zh-tw" => norm_lang == "zh-tw" || norm_lang == "zh-cn",
                "zh-cn" | "zh" | "chs" | "cn" => norm_lang == "zh-cn" || norm_lang == "zh-tw",
                other => norm_lang == other,
            };
            if !lang_ok {
                continue;
            }

            let fp_score = item["fingerprintf_score"].as_f64().unwrap_or(0.0);
            let mt = item["mt"].as_i64().unwrap_or(5);
            let hash_matched = fp_score > 0.0 || matches!(mt, 1..=3);

            let mut score = match norm_lang {
                "zh-cn" => 104,
                "zh-tw" => 96,
                _ => 88,
            };
            if hash_matched {
                score += 18;
            }
            if duration_ms >= 1_800_000 {
                score += 4;
            }
            if ext == "ass" {
                score += 2;
            }
            if !seen_title_dur.insert((name.to_lowercase(), duration_ms / 1000, norm_lang.to_string(), ext.clone())) {
                continue;
            }
            let cid = item["cid"].as_str().unwrap_or("");
            out.push(SubtitleCandidate {
                id: if cid.is_empty() { format!("xunlei-{}", out.len()) } else { format!("xunlei-{cid}") },
                provider: name_label.to_string(),
                title: name,
                lang: norm_lang.into(),
                format: ext,
                score,
                download_url: dl,
                duration_ms: if duration_ms > 0 { Some(duration_ms) } else { None },
                hash_matched,
            });
            if out.len() >= 25 {
                break;
            }
        }
        out
    }
}

impl SubtitleProvider for XunleiProvider {
    fn search<'a>(
        &'a self,
        query: &'a SubtitleQuery,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<SubtitleCandidate>, String>> + Send + 'a>> {
        Box::pin(async move {
            let target = query.languages.first().map(|s| s.to_lowercase()).unwrap_or_else(|| "zh-cn".into());
            if !matches!(target.as_str(), "all" | "zh-cn" | "zh-tw" | "zh" | "chs" | "cht" | "cn" | "en" | "ja" | "ko") {
                return Ok(vec![]);
            }
            let raw_items = Self::fetch_raw_items(&self.client, query, 4, true).await;
            Ok(Self::map_raw_items(&self.name, query, raw_items))
        })
    }
}

pub fn build_providers(configs: &[SubtitleProviderConfig]) -> (Vec<Arc<dyn SubtitleProvider>>, Vec<PathBuf>) {
    let mut list: Vec<Arc<dyn SubtitleProvider>> = Vec::new();
    let mut local_roots = Vec::new();
    let mut has_shooter = false;
    let mut has_os = false;
    let mut has_subcat = false;
    let shared_client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(8))
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .dns_resolver(Arc::new(super::PublicOnlyDnsResolver))
        .build()
        .expect("subtitle shared HTTP client initialization failed");

    // 迅雷官方字幕库由 SubtitleManager 单独托管以复用标题反查结果，避免重复请求

    for cfg in configs {
        match cfg {
            SubtitleProviderConfig::LocalRepo { name, path } => {
                local_roots.push(path.clone());
                list.push(Arc::new(LocalRepoProvider { name: name.clone(), root: path.clone() }));
            }
            SubtitleProviderConfig::Opensubtitles { name, api_key } => {
                has_os = true;
                list.push(Arc::new(OpenSubtitlesProvider {
                    name: name.clone(), api_key: api_key.clone(), client: shared_client.clone(),
                }));
            }
            SubtitleProviderConfig::Shooter { name } => {
                has_shooter = true;
                list.push(Arc::new(ShooterProvider { name: name.clone(), client: shared_client.clone() }));
            }
            SubtitleProviderConfig::Subtitlecat { name } => {
                has_subcat = true;
                list.push(Arc::new(SubtitleCatProvider { name: name.clone(), client: shared_client.clone() }));
            }
            SubtitleProviderConfig::Subhd { name } => {
                list.push(Arc::new(SubhdProvider { name: name.clone(), client: shared_client.clone() }));
            }
            SubtitleProviderConfig::Subdl { name, api_key } => {
                if !api_key.trim().is_empty() {
                    list.push(Arc::new(SubdlProvider {
                        name: name.clone(),
                        api_key: api_key.trim().to_string(),
                        client: shared_client.clone(),
                    }));
                }
            }
            SubtitleProviderConfig::Assrt { name, token } => {
                if !token.trim().is_empty() {
                    list.push(Arc::new(AssrtProvider {
                        name: name.clone(),
                        token: token.trim().to_string(),
                        client: shared_client.clone(),
                    }));
                }
            }
            SubtitleProviderConfig::CustomHttp { name, endpoint, timeout_sec } => {
                let client = reqwest::Client::builder()
                    .timeout(std::time::Duration::from_secs(*timeout_sec))
                    .redirect(reqwest::redirect::Policy::none())
                    .no_proxy()
                    .dns_resolver(Arc::new(super::PublicOnlyDnsResolver))
                    .build()
                    .expect("subtitle custom HTTP client initialization failed");
                list.push(Arc::new(CustomHttpProvider { name: name.clone(), endpoint: endpoint.clone(), client }));
            }
        }
    }
    if !has_subcat {
        list.push(Arc::new(SubtitleCatProvider { name: "subtitlecat".into(), client: shared_client.clone() }));
    }
    if !has_shooter {
        list.push(Arc::new(ShooterProvider { name: "shooter".into(), client: shared_client.clone() }));
    }
    if !has_os {
        list.push(Arc::new(OpenSubtitlesProvider { name: "opensubtitles".into(), api_key: String::new(), client: shared_client }));
    }
    (list, local_roots)
}
