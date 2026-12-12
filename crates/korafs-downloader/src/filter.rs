use crate::model::InspectFile;
use regex::Regex;

const VIDEO_EXTS: &[&str] = &[
    "mp4", "mkv", "avi", "mov", "wmv", "ts", "m2ts", "rmvb", "flv", "webm", "m4v", "mpg", "mpeg",
];
const SUB_EXTS: &[&str] = &["srt", "ass", "ssa", "vtt", "sup", "sub", "idx"];
const AUDIO_EXTS: &[&str] = &["mp3", "flac", "wav", "aac", "m4a", "ogg", "opus", "ape"];
const ARCHIVE_EXTS: &[&str] = &["zip", "rar", "7z", "tar", "gz", "xz", "iso"];
const IMAGE_EXTS: &[&str] = &["jpg", "jpeg", "png", "webp", "gif", "bmp"];
const AD_EXTS: &[&str] = &[
    "url", "lnk", "html", "htm", "mht", "apk", "exe", "bat", "cmd", "scr", "pif", "vbs", "chm",
    "nfo", "torrent", "sfv", "md5", "nzb", "pad",
];

/// 智能资源分级与去广告选取：完整保留种子全部文件，精准排除 BitComet 对齐块、博彩/域名宣传小样片与推广垃圾文件
pub fn classify_and_filter(mut files: Vec<InspectFile>) -> Vec<InspectFile> {
    let ad_re = Regex::new(
        r"(?i)(宣传|广告|博彩|赌博|澳门|威尼斯|葡京|开元|棋牌|扫码|二维码|微信|加群|公众号|最新地址|防迷路|发布页|备用网址|回家地址|免费看|福利|裸聊|同城|约炮|点击进入|sample|trailer|_____padding_file|padding_file|__macosx|\.ds_store|thumbs\.db|desktop\.ini)",
    )
    .unwrap();
    let domain_promo_re =
        Regex::new(r"(?i)(https?[-_:]|www\.[a-z0-9-]{2,}\.[a-z]{2,}|[a-z0-9-]{3,}\.(com|net|org|vip|xyz|top|cc|me|tv|la)\b)")
            .unwrap();

    let max_video_size = files
        .iter()
        .filter(|f| VIDEO_EXTS.contains(&file_ext(&f.name).as_str()))
        .map(|f| f.size)
        .max()
        .unwrap_or(0);
    let has_main_video = max_video_size >= 80 * 1024 * 1024;

    for f in &mut files {
        let ext = file_ext(&f.name);
        let lower_full = f.name.replace('\\', "/").to_lowercase();
        let base_name = lower_full.rsplit('/').next().unwrap_or(&lower_full);

        // BitComet / BitTorrent v2 padding files (e.g. _____padding_file_0_如果您看到此文件...)
        if lower_full.contains("/.pad/")
            || lower_full.starts_with(".pad/")
            || base_name.contains("padding_file")
        {
            f.category = "ad".into();
            f.is_ad = true;
            f.recommended = false;
            continue;
        }

        let is_real_video = VIDEO_EXTS.contains(&ext.as_str())
            && (f.size >= 45 * 1024 * 1024
                || (max_video_size > 0 && f.size * 5 >= max_video_size));
        let keyword_hit = !is_real_video && ad_re.is_match(base_name);
        let promo_clip = has_main_video
            && VIDEO_EXTS.contains(&ext.as_str())
            && (f.size < 25 * 1024 * 1024
                || (f.size < 45 * 1024 * 1024 && domain_promo_re.is_match(base_name)));
        let tiny_ad_txt = matches!(ext.as_str(), "txt" | "rtf" | "doc")
            && (f.size < 128 * 1024 || keyword_hit || (has_main_video && f.size < 512 * 1024));

        if VIDEO_EXTS.contains(&ext.as_str()) {
            f.category = "video".into();
            let ad = keyword_hit || promo_clip || f.size < 512 * 1024;
            f.is_ad = ad;
            f.recommended = !ad;
        } else if SUB_EXTS.contains(&ext.as_str()) {
            f.category = "subtitle".into();
            let ad = keyword_hit || f.size == 0;
            f.is_ad = ad;
            f.recommended = !ad;
        } else if AUDIO_EXTS.contains(&ext.as_str()) {
            f.category = "audio".into();
            let ad = keyword_hit || (has_main_video && f.size < 2 * 1024 * 1024);
            f.is_ad = ad;
            f.recommended = !ad;
        } else if ARCHIVE_EXTS.contains(&ext.as_str()) {
            f.category = "archive".into();
            let ad = keyword_hit || (has_main_video && f.size < 5 * 1024 * 1024);
            f.is_ad = ad;
            f.recommended = !ad;
        } else if IMAGE_EXTS.contains(&ext.as_str()) {
            f.category = "image".into();
            let ad = has_main_video || keyword_hit;
            f.is_ad = ad;
            f.recommended = !ad;
        } else if AD_EXTS.contains(&ext.as_str())
            || tiny_ad_txt
            || keyword_hit
            || base_name.starts_with('.')
        {
            f.category = "ad".into();
            f.is_ad = true;
            f.recommended = false;
        } else {
            f.category = "other".into();
            f.is_ad = false;
            f.recommended = !has_main_video && f.size > 0;
        }
    }

    files
}

fn file_ext(name: &str) -> String {
    name.rsplit_once('.').map(|(_, e)| e.to_lowercase()).unwrap_or_default()
}
