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
}

pub trait SubtitleProvider: Send + Sync {
    fn search<'a>(&'a self, query: &'a SubtitleQuery) -> Pin<Box<dyn Future<Output = Result<Vec<SubtitleCandidate>, String>> + Send + 'a>>;
}

pub struct LocalRepoProvider { pub name: String, pub root: PathBuf }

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
                                lang: "zh".into(), format: ext, score: 100, download_url: format!("local://{}", fname),
                            });
                        }
                    }
                }
            }
            Ok(out)
        })
    }
}

pub struct OpenSubtitlesProvider { pub name: String, pub api_key: String, pub client: reqwest::Client }

impl SubtitleProvider for OpenSubtitlesProvider {
    fn search<'a>(&'a self, query: &'a SubtitleQuery) -> Pin<Box<dyn Future<Output = Result<Vec<SubtitleCandidate>, String>> + Send + 'a>> {
        Box::pin(async move {
            if !self.api_key.is_empty() {
                let langs = query.languages.join(",");
                let mut params = vec![("languages", langs.as_str())];
                let q_str = query.english_title.as_deref().unwrap_or(&query.parsed_title);
                if let Some(tt) = &query.imdb_id {
                    params.push(("imdb_id", tt.trim_start_matches("tt")));
                } else {
                    params.push(("query", q_str));
                }
                let resp = self.client
                    .get("https://api.opensubtitles.com/api/v1/subtitles")
                    .header("Api-Key", &self.api_key)
                    .header("User-Agent", "KoraFS v0.1")
                    .query(&params)
                    .send().await.map_err(|e| e.to_string())?;
                let v: serde_json::Value = resp.json().await.map_err(|e| e.to_string())?;
                let mut out = Vec::new();
                if let Some(arr) = v["data"].as_array() {
                    for item in arr.iter().take(15) {
                        let attr = &item["attributes"];
                        let fid = attr["files"][0]["file_id"].as_i64().unwrap_or(0).to_string();
                        out.push(SubtitleCandidate {
                            id: fid.clone(),
                            provider: self.name.clone(),
                            title: attr["release"].as_str().unwrap_or("subtitle").into(),
                            lang: attr["language"].as_str().unwrap_or("en").into(),
                            format: "srt".into(),
                            score: 90,
                            download_url: format!("opensubtitles://{}", fid),
                        });
                    }
                }
                return Ok(out);
            }

            let mut out = Vec::new();
            let mut seen = std::collections::HashSet::new();
            let target = query.languages.first().map(|s| s.as_str()).unwrap_or("zh-cn");
            let os_sub_langs: Vec<(&str, &str, i32)> = match target {
                "zh-tw" => vec![("zht", "zh-tw", 100), ("chi", "zh-tw", 88)],
                "en" => vec![("eng", "en", 98)],
                "ja" => vec![("jpn", "ja", 98)],
                "ko" => vec![("kor", "ko", 98)],
                "all" => vec![("chi", "zh-cn", 100), ("zht", "zh-tw", 94), ("eng", "en", 86)],
                _ => vec![("chi", "zh-cn", 100), ("zht", "zh-tw", 90)],
            };

            // 0. 最高优先级：文件 64-bit 指纹精确命中
            if let (Some(mh), Some(sz)) = (&query.os_moviehash, query.file_size) {
                for &(sub_id, norm_lang, base_score) in &os_sub_langs {
                    let url = format!("https://rest.opensubtitles.org/search/moviebytesize-{}/moviehash-{}/sublanguageid-{}", sz, mh, sub_id);
                    if let Ok(resp) = self.client.get(&url).header("User-Agent", "TemporaryUserAgent").send().await
                        && let Ok(arr) = resp.json::<Vec<serde_json::Value>>().await
                    {
                        for item in arr.into_iter().take(10) {
                            let link = item["SubDownloadLink"].as_str().unwrap_or("").to_string();
                            if link.is_empty() || !seen.insert(link.clone()) { continue; }
                            let fmt = item["SubFormat"].as_str().unwrap_or("srt").to_lowercase();
                            if !matches!(fmt.as_str(), "srt" | "ass" | "ssa" | "vtt") { continue; }
                            let title = item["SubFileName"].as_str().unwrap_or("subtitle").to_string();
                            out.push(SubtitleCandidate {
                                id: item["IDSubtitleFile"].as_str().unwrap_or(&link).to_string(),
                                provider: "opensubtitles-hash".into(),
                                title,
                                lang: norm_lang.into(),
                                format: fmt,
                                score: base_score,
                                download_url: link,
                            });
                        }
                    }
                }
            }

            // 1. 优先用 IMDb ID 精确命中目标语言字幕
            if let Some(tt) = query.imdb_id.as_deref().filter(|s| !s.is_empty()) {
                let num = tt.trim_start_matches("tt");
                for &(sub_id, norm_lang, base_score) in &os_sub_langs {
                    let url = format!("https://rest.opensubtitles.org/search/imdbid-{}/sublanguageid-{}", num, sub_id);
                    if let Ok(resp) = self.client.get(&url).header("User-Agent", "TemporaryUserAgent").send().await
                        && let Ok(arr) = resp.json::<Vec<serde_json::Value>>().await
                    {
                        for item in arr.into_iter().take(10) {
                            let link = item["SubDownloadLink"].as_str().unwrap_or("").to_string();
                            if link.is_empty() || !seen.insert(link.clone()) { continue; }
                            let fmt = item["SubFormat"].as_str().unwrap_or("srt").to_lowercase();
                            if !matches!(fmt.as_str(), "srt" | "ass" | "ssa" | "vtt") { continue; }
                            let title = item["SubFileName"].as_str().unwrap_or("subtitle").to_string();
                            out.push(SubtitleCandidate {
                                id: item["IDSubtitleFile"].as_str().unwrap_or(&link).to_string(),
                                provider: self.name.clone(),
                                title,
                                lang: norm_lang.into(),
                                format: fmt,
                                score: base_score - 2,
                                download_url: link,
                            });
                        }
                    }
                }

                // 补充 Stremio OpenSubtitles v3 UTF-8 直链源
                if let Ok(resp) = self.client
                    .get(format!("https://opensubtitles-v3.strem.io/subtitles/movie/{}.json", tt))
                    .header("User-Agent", "Mozilla/5.0")
                    .send().await
                    && let Ok(v) = resp.json::<serde_json::Value>().await
                    && let Some(subs) = v["subtitles"].as_array()
                {
                    for s in subs {
                        let lang = s["lang"].as_str().unwrap_or("");
                        let mapped = match lang {
                            "zho" | "chi" | "zh" => Some(("zh-cn", 96)),
                            "zht" => Some(("zh-tw", 96)),
                            "eng" | "en" => Some(("en", 82)),
                            "jpn" | "ja" => Some(("ja", 82)),
                            "kor" | "ko" => Some(("ko", 82)),
                            _ => None,
                        };
                        let Some((norm_lang, sc)) = mapped else { continue; };
                        let lang_ok = match target {
                            "all" => true,
                            "zh-tw" => norm_lang == "zh-tw" || norm_lang == "zh-cn",
                            "en" => norm_lang == "en",
                            "ja" => norm_lang == "ja",
                            "ko" => norm_lang == "ko",
                            _ => norm_lang == "zh-cn" || norm_lang == "zh-tw",
                        };
                        if !lang_ok {
                            continue;
                        }
                        let link = s["url"].as_str().unwrap_or("").to_string();
                        if link.is_empty() || !seen.insert(link.clone()) { continue; }
                        let fname = s["subtitleFileName"].as_str().unwrap_or("subtitle.srt");
                        let clean_name = fname.rsplit(['\\', '/']).next().unwrap_or(fname).to_string();
                        let ext = clean_name.rsplit_once('.').map(|(_, e)| e.to_lowercase()).unwrap_or_else(|| "srt".into());
                        out.push(SubtitleCandidate {
                            id: s["id"].as_str().unwrap_or(&link).to_string(),
                            provider: "opensubtitles-v3".into(),
                            title: clean_name,
                            lang: norm_lang.into(),
                            format: if matches!(ext.as_str(), "srt" | "ass" | "ssa" | "vtt") { ext } else { "srt".into() },
                            score: sc,
                            download_url: link,
                        });
                        if out.len() >= 30 { break; }
                    }
                }
                return Ok(out);
            }

            // 2. 无 IMDb ID 时，仅当存在有效 ASCII 英文词才走 query 搜索
            let ascii_source = query.english_title.as_deref().unwrap_or(&query.parsed_title);
            let ascii_only: String = ascii_source
                .chars()
                .map(|c| if c.is_ascii_alphanumeric() || c == ' ' { c } else { ' ' })
                .collect();
            let trimmed = ascii_only.split_whitespace().collect::<Vec<_>>().join(" ");
            if trimmed.len() < 2 {
                return Ok(out);
            }
            let q_enc = utf8_percent_encode(&trimmed, NON_ALPHANUMERIC).to_string();
            for &(sub_id, norm_lang, base_score) in &os_sub_langs {
                let url = format!("https://rest.opensubtitles.org/search/query-{}/sublanguageid-{}", q_enc, sub_id);
                if let Ok(resp) = self.client.get(&url).header("User-Agent", "TemporaryUserAgent").send().await
                    && let Ok(arr) = resp.json::<Vec<serde_json::Value>>().await
                {
                    for item in arr.into_iter().take(10) {
                        let link = item["SubDownloadLink"].as_str().unwrap_or("").to_string();
                        if link.is_empty() || !seen.insert(link.clone()) { continue; }
                        let fmt = item["SubFormat"].as_str().unwrap_or("srt").to_lowercase();
                        if !matches!(fmt.as_str(), "srt" | "ass" | "ssa" | "vtt") { continue; }
                        let title = item["SubFileName"].as_str().unwrap_or("subtitle").to_string();
                        out.push(SubtitleCandidate {
                            id: item["IDSubtitleFile"].as_str().unwrap_or(&link).to_string(),
                            provider: self.name.clone(),
                            title,
                            lang: norm_lang.into(),
                            format: fmt,
                            score: base_score - 8,
                            download_url: link,
                        });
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
            // 无真实文件哈希且无英文名时，射手文本接口命中率极低；优先当有 file_hash 时提供精准匹配
            let Some(hash) = query.file_hash.as_deref() else {
                return Ok(vec![]);
            };
            let pathinfo = if query.parsed_title.is_empty() { &query.filename } else { &query.parsed_title };
            let target = query.languages.first().map(|s| s.as_str()).unwrap_or("zh-cn");
            let shooter_langs: &[(&str, &str)] = match target {
                "en" => &[("Eng", "en")],
                "ja" | "ko" => &[],
                "all" => &[("Chn", "zh-cn"), ("Eng", "en")],
                "zh-tw" => &[("Chn", "zh-tw")],
                _ => &[("Chn", "zh-cn")],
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
                    && let Ok(arr) = r.json::<Vec<serde_json::Value>>().await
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
                                    download_url: link,
                                });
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
            let resp = self.client.post(&self.endpoint).json(query).send().await.map_err(|e| e.to_string())?;
            let data: CustomHttpResp = resp.json().await.map_err(|e| e.to_string())?;
            Ok(data.items.into_iter().map(|i| SubtitleCandidate {
                id: i.id, provider: self.name.clone(), title: i.title, lang: i.lang,
                format: i.format, score: i.score, download_url: i.download_url,
            }).collect())
        })
    }
}

pub fn encode_raw_url_path(p: &str) -> String {
    let mut out = String::with_capacity(p.len() + 16);
    for &b in p.as_bytes() {
        match b {
            b' ' => out.push_str("%20"),
            b'[' => out.push_str("%5B"),
            b']' => out.push_str("%5D"),
            0x80..=0xFF => out.push_str(&format!("%{:02X}", b)),
            _ => out.push(b as char),
        }
    }
    out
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
            let search_term = if let Some(code) = &catalog_code {
                code.clone()
            } else if let Some(en) = query.english_title.as_deref().map(str::trim).filter(|s| s.len() >= 2) {
                en.to_string()
            } else if query.parsed_title.trim().chars().count() >= 2 {
                query.parsed_title.trim().to_string()
            } else {
                return Ok(vec![]);
            };
            let q_enc = utf8_percent_encode(&search_term, NON_ALPHANUMERIC).to_string();
            let search_url = format!("https://www.subtitlecat.com/index.php?search={}", q_enc);
            let ua = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 Chrome/124.0 Safari/537.36";

            let html = self
                .client
                .get(&search_url)
                .header("User-Agent", ua)
                .send()
                .await
                .map_err(|e| e.to_string())?
                .text()
                .await
                .map_err(|e| e.to_string())?;

            let row_re = regex::Regex::new(r#"<a href="(subs/\d+/[^"]+\.html)">([^<]+)</a>"#).map_err(|e| e.to_string())?;
            let srt_re = regex::Regex::new(r#"href="(/subs/\d+/[^"]+\.srt)""#).map_err(|e| e.to_string())?;
            let cn_tag_re = regex::Regex::new(r"(?i)(-c\b|cn|chs|zh|中)").map_err(|e| e.to_string())?;
            let code_flat = catalog_code.as_deref().map(|c| c.to_lowercase().replace(['-', '_'], ""));
            let term_words: Vec<String> = search_term
                .to_lowercase()
                .split(|c: char| !c.is_alphanumeric())
                .filter(|w| w.chars().count() >= 2)
                .map(String::from)
                .collect();

            let mut pages: Vec<(i32, String, String)> = Vec::new();
            for cap in row_re.captures_iter(&html) {
                let href = cap[1].to_string();
                let title = cap[2].trim().to_string();
                let tlow = title.to_lowercase();
                let tflat = tlow.replace(['-', '_'], "");
                let mut prio = 0;
                if let Some(cf) = &code_flat {
                    if tflat.contains(cf) {
                        prio += 20;
                    }
                } else if !term_words.is_empty() {
                    let matched = term_words.iter().filter(|w| tlow.contains(w.as_str())).count();
                    if matched * 2 >= term_words.len() {
                        prio += 10 + (matched as i32) * 3;
                    }
                }
                if cn_tag_re.is_match(&title) {
                    prio += 8;
                }
                if prio > 0 {
                    pages.push((prio, href, title));
                }
            }
            pages.sort_by_key(|x| std::cmp::Reverse(x.0));
            pages.truncate(if code_flat.is_some() { 3 } else { 8 });

            let mut handles = Vec::new();
            for (prio, href, title) in pages {
                let client = self.client.clone();
                let durl = format!("https://www.subtitlecat.com/{}", encode_raw_url_path(&href));
                handles.push(tokio::spawn(async move {
                    let Ok(resp) = client.get(&durl).header("User-Agent", ua).send().await else {
                        return None;
                    };
                    let Ok(dhtml) = resp.text().await else {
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
                let native_cn = cn_tag_re.is_match(&title);
                for cap in srt_re.captures_iter(&dhtml) {
                    let lk = &cap[1];
                    let low = lk.to_lowercase();
                    let (lang, lang_label, bonus) = if low.ends_with("-zh-cn.srt") {
                        ("zh-cn", "简中", 20)
                    } else if low.ends_with("-zh-tw.srt") {
                        ("zh-tw", "繁中", 12)
                    } else if low.ends_with("-en.srt") {
                        ("en", "EN", 6)
                    } else if low.ends_with("-ja.srt") {
                        ("ja", "JP", 6)
                    } else if low.ends_with("-ko.srt") {
                        ("ko", "KR", 6)
                    } else if low.ends_with("-orig.srt") {
                        if native_cn { ("zh-cn", "原版中字", 22) } else { ("ja", "原版", 8) }
                    } else {
                        continue;
                    };
                    let target = query.languages.first().map(|s| s.as_str()).unwrap_or("zh-cn");
                    let subcat_ok = match target {
                        "all" => true,
                        "zh-tw" => lang == "zh-tw" || lang == "zh-cn",
                        "en" => lang == "en",
                        "ja" => lang == "ja",
                        "ko" => lang == "ko",
                        _ => lang == "zh-cn" || lang == "zh-tw",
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
                        title: format!("{} [{}]", title, lang_label),
                        lang: lang.into(),
                        format: "srt".into(),
                        score: 76 + prio.min(20) + bonus,
                        download_url: full_dl,
                    });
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
            let target = query.languages.first().map(|s| s.as_str()).unwrap_or("zh-cn");
            let subdl_langs = match target {
                "zh-tw" => "ZH_BG,ZH",
                "en" => "EN",
                "ja" => "JA",
                "ko" => "KO",
                "all" => "ZH,ZH_BG,EN",
                _ => "ZH",
            };
            let q_str = query.english_title.as_deref().unwrap_or(&query.parsed_title);
            let mut req = self
                .client
                .get("https://api.subdl.com/api/v1/subtitles")
                .query(&[("api_key", self.api_key.as_str()), ("languages", subdl_langs), ("subs_per_page", "15")]);
            if let Some(tt) = query.imdb_id.as_deref().filter(|s| !s.is_empty()) {
                req = req.query(&[("imdb_id", tt)]);
            } else {
                req = req.query(&[("film_name", q_str)]);
            }
            let v: serde_json::Value = req
                .send()
                .await
                .map_err(|e| e.to_string())?
                .json()
                .await
                .map_err(|e| e.to_string())?;
            let mut out = Vec::new();
            if let Some(arr) = v["subtitles"].as_array() {
                for item in arr.iter().take(12) {
                    let rel_url = item["url"].as_str().unwrap_or("");
                    if rel_url.is_empty() || rel_url.ends_with(".zip") || rel_url.ends_with(".rar") {
                        continue;
                    }
                    let dl = if rel_url.starts_with("http") {
                        rel_url.to_string()
                    } else {
                        format!("https://dl.subdl.com{}", rel_url)
                    };
                    let title = item["release_name"]
                        .as_str()
                        .or_else(|| item["name"].as_str())
                        .unwrap_or("subdl")
                        .to_string();
                    out.push(SubtitleCandidate {
                        id: format!("subdl-{}", out.len()),
                        provider: self.name.clone(),
                        title,
                        lang: target.to_string(),
                        format: "srt".into(),
                        score: 92,
                        download_url: dl,
                    });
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
            let target = query.languages.first().map(|s| s.as_str()).unwrap_or("zh-cn");
            if matches!(target, "ja" | "ko") {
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
            let v: serde_json::Value = self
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
                .map_err(|e| e.to_string())?
                .json()
                .await
                .map_err(|e| e.to_string())?;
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
                    let ok = match target {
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
                        id: format!("assrt-{}", id),
                        provider: self.name.clone(),
                        title: name,
                        lang: norm_lang.into(),
                        format: fmt.into(),
                        score: 95,
                        download_url: format!("assrt://{}", id),
                    });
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
    let tag_re = regex::Regex::new(r"<[^>]+>").unwrap();
    let ws_re = regex::Regex::new(r"\s+").unwrap();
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

pub struct ZimukuProvider {
    pub name: String,
    pub client: reqwest::Client,
}

impl SubtitleProvider for ZimukuProvider {
    fn search<'a>(
        &'a self,
        query: &'a SubtitleQuery,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<SubtitleCandidate>, String>> + Send + 'a>> {
        Box::pin(async move {
            let target = query.languages.first().map(|s| s.as_str()).unwrap_or("zh-cn");
            if matches!(target, "en" | "ja" | "ko") {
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
            let mut html = String::new();
            let mut base_host = "https://zimuku.org";
            for host in ["https://zimuku.org", "https://srtku.com"] {
                let url = format!("{}/search?q={}", host, q_enc);
                if let Ok(resp) = self.client.get(&url).header("User-Agent", ua).send().await
                    && resp.status().is_success()
                    && let Ok(txt) = resp.text().await
                    && txt.contains("/detail/")
                {
                    base_host = host;
                    html = txt;
                    break;
                }
            }
            if html.is_empty() {
                return Ok(vec![]);
            }

            let re = regex::Regex::new(r#"(?is)<a[^>]+href="(/detail/\d+\.html)"[^>]*(?:title="([^"]+)")?[^>]*>(.*?)</a>"#)
                .map_err(|e| e.to_string())?;
            let mut out = Vec::new();
            let mut seen = std::collections::HashSet::new();
            for cap in re.captures_iter(&html) {
                let href = cap[1].to_string();
                if !seen.insert(href.clone()) {
                    continue;
                }
                let raw_title = cap
                    .get(2)
                    .map(|m| m.as_str())
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| cap.get(3).map(|m| m.as_str()).unwrap_or(""));
                let title = strip_html_tags(raw_title);
                if title.len() < 2 {
                    continue;
                }
                let (lang, fmt) = infer_cn_sub_lang_and_fmt(&title);
                out.push(SubtitleCandidate {
                    id: format!("zimuku-{}", href.trim_matches(|c: char| !c.is_ascii_digit())),
                    provider: self.name.clone(),
                    title,
                    lang: lang.into(),
                    format: fmt.into(),
                    score: 96,
                    download_url: format!("zimuku://{}{}", base_host, href),
                });
                if out.len() >= 15 {
                    break;
                }
            }
            Ok(out)
        })
    }
}

pub struct A4kProvider {
    pub name: String,
    pub client: reqwest::Client,
}

impl SubtitleProvider for A4kProvider {
    fn search<'a>(
        &'a self,
        query: &'a SubtitleQuery,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<SubtitleCandidate>, String>> + Send + 'a>> {
        Box::pin(async move {
            let target = query.languages.first().map(|s| s.as_str()).unwrap_or("zh-cn");
            if matches!(target, "en" | "ja" | "ko") {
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
            let url = format!("https://www.a4k.net/search?term={}", q_enc);
            let html = self
                .client
                .get(&url)
                .header("User-Agent", ua)
                .send()
                .await
                .map_err(|e| e.to_string())?
                .text()
                .await
                .map_err(|e| e.to_string())?;

            let re = regex::Regex::new(r#"(?is)<a[^>]+href="(/subtitle/\d+)"[^>]*>(.*?)</a>"#)
                .map_err(|e| e.to_string())?;
            let mut out = Vec::new();
            let mut seen = std::collections::HashSet::new();
            for cap in re.captures_iter(&html) {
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
                    id: format!("a4k-{}", href.trim_start_matches("/subtitle/")),
                    provider: self.name.clone(),
                    title,
                    lang: lang.into(),
                    format: fmt.into(),
                    score: 95,
                    download_url: format!("a4k://https://www.a4k.net{}", href),
                });
                if out.len() >= 15 {
                    break;
                }
            }
            Ok(out)
        })
    }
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
            let target = query.languages.first().map(|s| s.as_str()).unwrap_or("zh-cn");
            if matches!(target, "en" | "ja" | "ko") {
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
            let url = format!("https://subhd.tv/search/{}", q_enc);
            let html = self
                .client
                .get(&url)
                .header("User-Agent", ua)
                .send()
                .await
                .map_err(|e| e.to_string())?
                .text()
                .await
                .map_err(|e| e.to_string())?;

            let re = regex::Regex::new(r#"(?is)<a[^>]+href="(/a/[A-Za-z0-9]+)"[^>]*>(.*?)</a>"#)
                .map_err(|e| e.to_string())?;
            let mut out = Vec::new();
            let mut seen = std::collections::HashSet::new();
            for cap in re.captures_iter(&html) {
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
                    download_url: format!("subhd://https://subhd.tv{}", href),
                });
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

impl SubtitleProvider for XunleiProvider {
    fn search<'a>(
        &'a self,
        query: &'a SubtitleQuery,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<SubtitleCandidate>, String>> + Send + 'a>> {
        Box::pin(async move {
            let target = query.languages.first().map(|s| s.as_str()).unwrap_or("zh-cn");
            let mut terms: Vec<String> = Vec::new();
            if query.parsed_title.trim().chars().count() >= 2 {
                terms.push(query.parsed_title.trim().to_string());
            }
            if let Some(en) = query.english_title.as_deref().map(str::trim).filter(|s| s.len() >= 2)
                && !terms.iter().any(|t| t.eq_ignore_ascii_case(en))
            {
                terms.push(en.to_string());
            }
            if terms.is_empty() {
                return Ok(vec![]);
            }

            let ua = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 Chrome/124.0 Safari/537.36";
            let mut raw_items: Vec<serde_json::Value> = Vec::new();
            let mut seen_urls = std::collections::HashSet::new();

            for term in terms {
                let q_enc = utf8_percent_encode(&term, NON_ALPHANUMERIC).to_string();
                let url = format!("https://api-shoulei-ssl.xunlei.com/oracle/subtitle?name={}", q_enc);
                if let Ok(resp) = self.client.get(&url).header("User-Agent", ua).send().await
                    && resp.status().is_success()
                    && let Ok(v) = resp.json::<serde_json::Value>().await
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
                if raw_items.len() >= 25 {
                    break;
                }
            }

            // 若存在完整正片字幕（duration >= 10 分钟），过滤掉 1~2 分钟的预告片字幕
            let has_full_length = raw_items
                .iter()
                .any(|it| it["duration"].as_i64().unwrap_or(0) >= 600_000);

            let mut out = Vec::new();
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
                let langs_joined: String = item["languages"]
                    .as_array()
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|x| x.as_str())
                            .collect::<Vec<_>>()
                            .join(" ")
                    })
                    .unwrap_or_default();
                let combined_hint = format!("{} {}", langs_joined, name).to_lowercase();

                let norm_lang = if langs_joined.contains("简体")
                    || combined_hint.contains("chs")
                    || combined_hint.contains("zh-cn")
                    || combined_hint.contains("简")
                {
                    "zh-cn"
                } else if langs_joined.contains("繁体")
                    || combined_hint.contains("cht")
                    || combined_hint.contains("zh-tw")
                    || combined_hint.contains("繁")
                    || combined_hint.contains("台灣")
                {
                    "zh-tw"
                } else if (langs_joined.contains("英") || combined_hint.contains(".eng.") || combined_hint.contains("english"))
                    && !combined_hint.contains("中")
                    && !combined_hint.contains("双")
                {
                    "en"
                } else if langs_joined.contains("日") {
                    "ja"
                } else if langs_joined.contains("韩") {
                    "ko"
                } else {
                    "zh-cn"
                };

                let lang_ok = match target {
                    "all" => true,
                    "zh-tw" => norm_lang == "zh-tw" || norm_lang == "zh-cn",
                    "en" => norm_lang == "en",
                    "ja" => norm_lang == "ja",
                    "ko" => norm_lang == "ko",
                    _ => norm_lang == "zh-cn" || norm_lang == "zh-tw",
                };
                if !lang_ok {
                    continue;
                }

                let mut score = match norm_lang {
                    "zh-cn" => 102,
                    "zh-tw" => 96,
                    _ => 88,
                };
                if duration_ms >= 1_800_000 {
                    score += 4;
                }
                if ext == "ass" {
                    score += 2;
                }
                let cid = item["cid"].as_str().unwrap_or("");
                out.push(SubtitleCandidate {
                    id: if cid.is_empty() { format!("xunlei-{}", out.len()) } else { format!("xunlei-{}", cid) },
                    provider: self.name.clone(),
                    title: name,
                    lang: norm_lang.into(),
                    format: ext,
                    score,
                    download_url: dl,
                });
                if out.len() >= 20 {
                    break;
                }
            }
            Ok(out)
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
        .build()
        .unwrap_or_default();

    // 始终内置迅雷官方字幕库作为中文首选主力源（已实测免 Key 直链秒下）
    list.push(Arc::new(XunleiProvider {
        name: "xunlei".into(),
        client: shared_client.clone(),
    }));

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
            SubtitleProviderConfig::Zimuku { name } => {
                list.push(Arc::new(ZimukuProvider { name: name.clone(), client: shared_client.clone() }));
            }
            SubtitleProviderConfig::A4k { name } => {
                list.push(Arc::new(A4kProvider { name: name.clone(), client: shared_client.clone() }));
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
                let client = reqwest::Client::builder().timeout(std::time::Duration::from_secs(*timeout_sec)).build().unwrap_or_default();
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
