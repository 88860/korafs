use regex::Regex;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;

pub fn normalize_to_utf8_for_lang(bytes: &[u8], lang: &str) -> String {
    if bytes.starts_with(&[0xFF, 0xFE]) {
        let (decoded, _, _) = encoding_rs::UTF_16LE.decode(&bytes[2..]);
        return decoded.into_owned();
    }
    if bytes.starts_with(&[0xFE, 0xFF]) {
        let (decoded, _, _) = encoding_rs::UTF_16BE.decode(&bytes[2..]);
        return decoded.into_owned();
    }
    if let Ok(s) = std::str::from_utf8(bytes) {
        return s.trim_start_matches('\u{feff}').to_string();
    }
    let norm = lang.trim().to_ascii_lowercase();
    let encodings: &[&'static encoding_rs::Encoding] = match norm.as_str() {
        "ja" | "jpn" => &[encoding_rs::SHIFT_JIS, encoding_rs::EUC_JP, encoding_rs::GB18030],
        "ko" | "kor" => &[encoding_rs::EUC_KR, encoding_rs::GB18030],
        "en" | "eng" | "fr" | "fra" | "fre" | "es" | "spa" | "de" | "deu" | "ger" | "pt" | "por" | "it" | "ita" => {
            &[encoding_rs::WINDOWS_1252]
        }
        "zh-tw" | "cht" | "zht" => &[encoding_rs::BIG5, encoding_rs::GB18030],
        _ => &[encoding_rs::GB18030, encoding_rs::BIG5, encoding_rs::WINDOWS_1252],
    };
    for enc in encodings {
        let (decoded, had_err) = enc.decode_without_bom_handling(bytes);
        if !had_err {
            return decoded.into_owned();
        }
    }
    encodings[0].decode_without_bom_handling(bytes).0.into_owned()
}

pub fn normalize_to_utf8(bytes: &[u8]) -> String {
    normalize_to_utf8_for_lang(bytes, "")
}

/// 校验字幕正文实际语种，拦截第三方源标签挂中文实为纯英文/其他语种的脏数据
pub fn verify_cue_language(content: &str, target_lang: &str) -> bool {
    let target = target_lang.trim().to_lowercase();
    if target.is_empty() || target == "all" || target == "sub" {
        return true;
    }

    let mut cjk = 0usize;
    let mut kana = 0usize;
    let mut hangul = 0usize;
    let mut latin = 0usize;

    for line in content.lines() {
        let t = line.trim();
        if t.is_empty()
            || t.starts_with("WEBVTT")
            || t.starts_with("NOTE")
            || t.starts_with("[Script")
            || t.starts_with("Title:")
            || t.starts_with("Style:")
            || t.starts_with("Format:")
            || t.starts_with("Comment:")
            || t.contains("-->")
            || t.chars().all(|c| c.is_ascii_digit())
        {
            continue;
        }
        // 对于 ASS Dialogue 行，仅取最后一个逗号或第 9 个逗号之后的正文
        let body = if let Some(rest) = t.strip_prefix("Dialogue:") {
            rest.splitn(10, ',').nth(9).unwrap_or(rest)
        } else {
            t
        };

        let mut in_tag = false;
        let mut in_brace = false;
        for ch in body.chars() {
            match ch {
                '<' => in_tag = true,
                '>' => in_tag = false,
                '{' => in_brace = true,
                '}' => in_brace = false,
                _ if in_tag || in_brace => {}
                '\u{4E00}'..='\u{9FFF}' | '\u{3400}'..='\u{4DBF}' => cjk += 1,
                '\u{3040}'..='\u{309F}' | '\u{30A0}'..='\u{30FF}' => kana += 1,
                '\u{AC00}'..='\u{D7AF}' | '\u{1100}'..='\u{11FF}' => hangul += 1,
                'A'..='Z' | 'a'..='z' => latin += 1,
                _ => {}
            }
        }
    }

    match target.as_str() {
        "zh-cn" | "zh-tw" | "zh" | "chs" | "cht" | "cn" => cjk >= 8 && kana <= cjk / 2 + 4,
        "ja" | "jpn" => kana >= 5 || (cjk >= 8 && latin < cjk),
        "ko" | "kor" => hangul >= 5,
        "en" | "eng" => latin >= 20 && latin > cjk * 2,
        _ => true,
    }
}

/// 实时重写 SRT / WebVTT 时间戳偏移（秒，可正可负，兼容 HH:MM:SS.mmm 与短格式 MM:SS.mmm）
pub fn shift_vtt_or_srt(content: &str, shift_sec: f64) -> String {
    static SHIFT_RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    let re = SHIFT_RE.get_or_init(|| Regex::new(r"(?:(\d{1,2}):)?(\d{2}):(\d{2})([.,])(\d{3})").unwrap());
    let shift_ms = (shift_sec * 1000.0).round() as i64;
    re.replace_all(content, |caps: &regex::Captures| {
        let had_hour = caps.get(1).is_some();
        let h: i64 = caps.get(1).and_then(|m| m.as_str().parse().ok()).unwrap_or(0);
        let m: i64 = caps[2].parse().unwrap_or(0);
        let s: i64 = caps[3].parse().unwrap_or(0);
        let sep = &caps[4];
        let ms: i64 = caps[5].parse().unwrap_or(0);
        let total = (h * 3_600_000 + m * 60_000 + s * 1000 + ms + shift_ms).max(0);
        let nh = total / 3_600_000;
        let nm = (total % 3_600_000) / 60_000;
        let ns = (total % 60_000) / 1000;
        let nms = total % 1000;
        if had_hour || nh > 0 {
            format!("{nh:02}:{nm:02}:{ns:02}{sep}{nms:03}")
        } else {
            format!("{nm:02}:{ns:02}{sep}{nms:03}")
        }
    })
    .into_owned()
}

pub fn srt_to_vtt(content: &str) -> String {
    let normalized = content.replace("\r\n", "\n").replace('\r', "\n");
    if normalized.trim_start().starts_with("WEBVTT") {
        return normalized;
    }
    static VTT_TS_RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    let ts_re = VTT_TS_RE.get_or_init(|| Regex::new(r"(\d{1,2}):(\d{2}:\d{2}),(\d{3})").unwrap());
    let body = ts_re.replace_all(&normalized, |caps: &regex::Captures| {
        let h: u32 = caps[1].parse().unwrap_or(0);
        format!("{h:02}:{}.{}", &caps[2], &caps[3])
    });
    format!("WEBVTT\n\n{body}")
}

/// 统一将 SRT / ASS / SSA / VTT 转为浏览器原生可播的 WebVTT
pub async fn to_webvtt(ffmpeg_bin: &str, content: &str, ext: &str) -> String {
    let lower = ext.to_lowercase();
    if lower == "vtt" {
        let normalized = content.replace("\r\n", "\n").replace('\r', "\n");
        return if normalized.trim_start().starts_with("WEBVTT") {
            normalized
        } else {
            format!("WEBVTT\n\n{normalized}")
        };
    }
    if (lower == "ass" || lower == "ssa")
        && let Ok(mut child) = Command::new(ffmpeg_bin)
            .kill_on_drop(true)
            .args(["-v", "error", "-f", "ass", "-i", "pipe:0", "-f", "webvtt", "pipe:1"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()
    {
        // 并发写入 stdin 与读取 stdout，彻底避免 >64KB 字幕触发 OS 管道缓冲区永久死锁
        let stdin_payload = content.as_bytes().to_vec();
        if let Some(mut stdin) = child.stdin.take() {
            tokio::spawn(async move {
                let _ = stdin.write_all(&stdin_payload).await;
                let _ = stdin.shutdown().await;
            });
        }
        if let Ok(Ok(out)) = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            child.wait_with_output(),
        )
        .await
            && out.status.success()
            && !out.stdout.is_empty()
        {
            return String::from_utf8_lossy(&out.stdout).into_owned();
        }
    }
    srt_to_vtt(content)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_to_utf8_for_lang_decodes_foreign_encodings() {
        let (sjis_bytes, _, _) = encoding_rs::SHIFT_JIS.encode("1\n00:00:01,000 --> 00:00:03,000\nおい、ちょっと待ってくれ\n");
        let ja_text = normalize_to_utf8_for_lang(&sjis_bytes, "ja");
        assert!(ja_text.contains("ちょっと待ってくれ"));
        assert!(verify_cue_language(&ja_text, "ja"));

        let (euckr_bytes, _, _) = encoding_rs::EUC_KR.encode("1\n00:00:01,000 --> 00:00:03,000\n잠깐만 기다려 주세요\n");
        let ko_text = normalize_to_utf8_for_lang(&euckr_bytes, "ko");
        assert!(ko_text.contains("기다려"));
        assert!(verify_cue_language(&ko_text, "ko"));

        let (win1252_bytes, _, _) = encoding_rs::WINDOWS_1252.encode("1\n00:00:01,000 --> 00:00:03,000\nAre you ready to go now? Let’s move!\n");
        let en_text = normalize_to_utf8_for_lang(&win1252_bytes, "en");
        assert!(en_text.contains("Let’s move!"));
        assert!(verify_cue_language(&en_text, "en"));
    }
}
