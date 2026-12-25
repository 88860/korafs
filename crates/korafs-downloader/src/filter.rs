use crate::model::InspectFile;
use regex::Regex;
use std::sync::OnceLock;

const VIDEO_EXTS: &[&str] = &[
    "mp4", "mkv", "avi", "mov", "wmv", "ts", "m2ts", "rmvb", "flv", "webm", "m4v", "mpg", "mpeg",
    "vob", "3gp",
];
const SUB_EXTS: &[&str] = &["srt", "ass", "ssa", "vtt", "sup", "sub", "idx"];
const AUDIO_EXTS: &[&str] = &["mp3", "flac", "wav", "aac", "m4a", "ogg", "opus", "ape", "dsf", "dff"];
const ARCHIVE_EXTS: &[&str] = &["zip", "rar", "7z", "tar", "gz", "xz", "bz2", "iso", "img"];
const IMAGE_EXTS: &[&str] = &["jpg", "jpeg", "png", "webp", "gif", "bmp", "tiff", "avif"];
const EXEC_EXTS: &[&str] = &["apk", "exe", "msi", "dmg", "pkg", "deb", "rpm"];
const ALWAYS_AD_EXTS: &[&str] = &[
    "url", "lnk", "webloc", "desktop", "html", "htm", "mht", "mhtml", "bat", "cmd", "scr", "pif",
    "vbs", "chm", "torrent", "pad",
];
const INFO_EXTS: &[&str] = &["txt", "nfo", "sfv", "md5", "sha1", "sha256", "nzb", "rtf"];

struct FilterPatterns {
    strong_ad: Regex,
    promo_soft: Regex,
    domain_promo: Regex,
    episode_whitelist: Regex,
    cover_whitelist: Regex,
}

fn patterns() -> &'static FilterPatterns {
    static PATS: OnceLock<FilterPatterns> = OnceLock::new();
    PATS.get_or_init(|| FilterPatterns {
        strong_ad: Regex::new(
            r"(?i)(宣传片|广告视频|博彩|赌博|澳门|威尼斯|葡京|开元|棋牌|真人视讯|美女荷官|体育投注|彩票|扫码下载|扫描二维码|二维码|加群|公众号|最新地址|最新域名|永久地址|永久域名|防迷路|发布页|备用网址|回家地址|官方入口|免费观看|免费看片|福利群|电报群|裸聊|同城约|约炮|点击进入|打开观看|app下载|更多精彩|站长推荐|_____padding_file|padding_file|__macosx|\.ds_store|thumbs\.db|desktop\.ini)",
        )
        .unwrap(),
        promo_soft: Regex::new(
            r"(?i)(宣传|广告|推广|扫码|微信|加v|vx|qq群|t\.me|telegram|qrcode|ewm|福利|入口|地址|必看|点我|新片首发|资源合集|免费资源|解压密码|找回密码|sample|trailer|rarbg\.com|yts\.mx|yify)",
        )
        .unwrap(),
        domain_promo: Regex::new(
            r"(?i)(https?[-_:]|www\.[a-z0-9-]{2,}\.[a-z]{2,}|[a-z0-9-]{3,}\.(vip|xyz|top|cc|la|pw|icu|fun|buzz|cfd|sbs)\b)",
        )
        .unwrap(),
        episode_whitelist: Regex::new(
            r"(?i)(\bs\d{1,2}e\d{1,3}\b|\bep?\d{1,3}\b|第\s*\d{1,4}\s*[集话期回季]|cd\s*\d|part\s*\d|\bova\b|\boad\b|\bsp\d*\b|\bncop\b|\bnced\b|\bost\b|\bmenu\b)",
        )
        .unwrap(),
        cover_whitelist: Regex::new(
            r"(?i)^(poster|cover|folder|fanart|backdrop|banner|front|back|disc|cd|jacket|thumb|artwork|clearlogo)([._ -].*)?$",
        )
        .unwrap(),
    })
}

/// 智能资源分级与去广告选取（对标迅雷：主内容类型识别 + 剧集/封面白名单保护 + 强/弱广告词库与体积占比判定）
pub fn classify_and_filter(mut files: Vec<InspectFile>) -> Vec<InspectFile> {
    let p = patterns();

    let mut video_total: u64 = 0;
    let mut audio_total: u64 = 0;
    let mut archive_total: u64 = 0;
    let mut image_total: u64 = 0;
    let mut max_video_size: u64 = 0;

    for f in &files {
        let ext = file_ext(&f.name);
        if VIDEO_EXTS.contains(&ext.as_str()) {
            video_total = video_total.saturating_add(f.size);
            if f.size > max_video_size {
                max_video_size = f.size;
            }
        } else if AUDIO_EXTS.contains(&ext.as_str()) {
            audio_total = audio_total.saturating_add(f.size);
        } else if ARCHIVE_EXTS.contains(&ext.as_str()) {
            archive_total = archive_total.saturating_add(f.size);
        } else if IMAGE_EXTS.contains(&ext.as_str()) {
            image_total = image_total.saturating_add(f.size);
        }
    }

    let total_all: u64 = files.iter().map(|f| f.size).sum();
    // 判定是否为“影视主导型”种子：最大视频 >= 80MB 且视频总占比 >= 50%（或存在 >= 150MB 正片）
    let is_video_pack = max_video_size >= 150 * 1024 * 1024
        || (max_video_size >= 80 * 1024 * 1024 && total_all > 0 && video_total.saturating_mul(2) >= total_all);
    let is_image_pack = !is_video_pack && total_all > 0 && image_total.saturating_mul(2) >= total_all;
    let is_audio_pack = !is_video_pack && total_all > 0 && audio_total.saturating_mul(2) >= total_all;
    let is_software_pack = !is_video_pack && (archive_total > 0 || files.iter().any(|f| EXEC_EXTS.contains(&file_ext(&f.name).as_str()) && f.size >= 20 * 1024 * 1024));

    for f in &mut files {
        let ext = file_ext(&f.name);
        let lower_full = f.name.replace('\\', "/").to_lowercase();
        let base_name = lower_full.rsplit('/').next().unwrap_or(&lower_full);
        let stem = base_name.rsplit_once('.').map(|(s, _)| s).unwrap_or(base_name);

        // 1. 绝对系统垃圾与对齐块
        if lower_full.contains("/.pad/")
            || lower_full.starts_with(".pad/")
            || lower_full.contains("__macosx/")
            || base_name.contains("padding_file")
            || base_name.starts_with("._")
            || matches!(base_name, ".ds_store" | "thumbs.db" | "desktop.ini")
        {
            f.category = "ad".into();
            f.is_ad = true;
            f.recommended = false;
            continue;
        }

        // 2. 快捷方式 / 网页跳转 / 恶意脚本（任何种子中均视为广告垃圾）
        if ALWAYS_AD_EXTS.contains(&ext.as_str()) {
            f.category = "ad".into();
            f.is_ad = true;
            f.recommended = false;
            continue;
        }

        let strong_hit = p.strong_ad.is_match(base_name);
        let soft_hit = strong_hit || p.promo_soft.is_match(base_name);
        let domain_hit = p.domain_promo.is_match(base_name);
        let is_episode = p.episode_whitelist.is_match(base_name);
        let is_cover_img = p.cover_whitelist.is_match(stem);

        if VIDEO_EXTS.contains(&ext.as_str()) {
            f.category = "video".into();
            let is_major_video = f.size >= 80 * 1024 * 1024
                || (max_video_size > 0 && f.size.saturating_mul(10) >= max_video_size);
            let tiny_video = f.size < 512 * 1024;
            let promo_clip = is_video_pack
                && !is_major_video
                && !is_episode
                && ((f.size < 15 * 1024 * 1024 && max_video_size > 0 && f.size.saturating_mul(50) < max_video_size)
                    || (f.size < 60 * 1024 * 1024 && (soft_hit || domain_hit)));
            let ad = tiny_video || (!is_major_video && strong_hit) || promo_clip;
            f.is_ad = ad;
            f.recommended = !ad;
        } else if SUB_EXTS.contains(&ext.as_str()) {
            f.category = "subtitle".into();
            let ad = strong_hit || f.size == 0;
            f.is_ad = ad;
            f.recommended = !ad;
        } else if AUDIO_EXTS.contains(&ext.as_str()) {
            f.category = "audio".into();
            let ad = strong_hit || (is_video_pack && !is_audio_pack && f.size < 2 * 1024 * 1024 && (soft_hit || domain_hit));
            f.is_ad = ad;
            f.recommended = !ad;
        } else if ARCHIVE_EXTS.contains(&ext.as_str()) {
            f.category = "archive".into();
            let ad = strong_hit || (is_video_pack && !is_software_pack && f.size < 5 * 1024 * 1024 && (soft_hit || domain_hit));
            f.is_ad = ad;
            f.recommended = !ad && (!is_video_pack || f.size >= 5 * 1024 * 1024);
        } else if IMAGE_EXTS.contains(&ext.as_str()) {
            f.category = "image".into();
            if is_image_pack {
                let ad = strong_hit;
                f.is_ad = ad;
                f.recommended = !ad;
            } else if is_video_pack {
                // 影视包中的 poster/cover/fanart 不标为广告；仅含广告词/引流域名或可疑推广小图才标广告
                let ad = !is_cover_img && (soft_hit || domain_hit || f.size < 40 * 1024);
                f.is_ad = ad;
                f.recommended = false;
            } else {
                let ad = strong_hit || (!is_cover_img && domain_hit);
                f.is_ad = ad;
                f.recommended = !ad;
            }
        } else if EXEC_EXTS.contains(&ext.as_str()) {
            if is_video_pack && !is_software_pack {
                // 影视种子中夹带的 .apk / .exe 一律视为推广安装包广告
                f.category = "ad".into();
                f.is_ad = true;
                f.recommended = false;
            } else {
                f.category = "other".into();
                f.is_ad = strong_hit;
                f.recommended = !strong_hit;
            }
        } else if INFO_EXTS.contains(&ext.as_str()) {
            if strong_hit || domain_hit || (is_video_pack && soft_hit) {
                f.category = "ad".into();
                f.is_ad = true;
                f.recommended = false;
            } else if is_video_pack {
                // 影视包里的普通 README.txt / .nfo 不误标为广告，仅默认不勾选
                f.category = "other".into();
                f.is_ad = false;
                f.recommended = false;
            } else {
                f.category = "other".into();
                f.is_ad = false;
                f.recommended = f.size > 0;
            }
        } else if strong_hit || base_name.starts_with('.') {
            f.category = "ad".into();
            f.is_ad = true;
            f.recommended = false;
        } else {
            f.category = "other".into();
            f.is_ad = false;
            f.recommended = !is_video_pack && f.size > 0;
        }
    }

    files
}

fn file_ext(name: &str) -> String {
    name.rsplit_once('.').map(|(_, e)| e.to_lowercase()).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk(index: usize, name: &str, size: u64) -> InspectFile {
        InspectFile {
            index,
            name: name.into(),
            size,
            category: "other".into(),
            is_ad: false,
            recommended: true,
        }
    }

    #[test]
    fn video_pack_filters_ads_without_false_positives() {
        let mb = 1024 * 1024;
        let files = classify_and_filter(vec![
            mk(0, "Show.S01E01.1080p.mkv", 1500 * mb),
            mk(1, "Show.S01E02.OVA.1080p.mkv", 20 * mb),
            mk(2, "Show.S01E01.chs.ass", 120 * 1024),
            mk(3, "poster.jpg", 350 * 1024),
            mk(4, "最新地址防迷路.url", 256),
            mk(5, "扫码下载APP.apk", 18 * mb),
            mk(6, "澳门威尼斯宣传片.mp4", 12 * mb),
            mk(7, "README.txt", 4 * 1024),
            mk(8, "扫码进群二维码.png", 80 * 1024),
        ]);
        assert!(!files[0].is_ad && files[0].recommended); // main episode
        assert!(!files[1].is_ad && files[1].recommended); // whitelisted OVA short episode
        assert!(!files[2].is_ad && files[2].recommended); // subtitle
        assert!(!files[3].is_ad); // poster.jpg NOT falsely marked as ad
        assert!(files[4].is_ad && !files[4].recommended); // .url ad
        assert!(files[5].is_ad && !files[5].recommended); // .apk inside video pack
        assert!(files[6].is_ad && !files[6].recommended); // gambling promo video
        assert!(!files[7].is_ad && !files[7].recommended); // normal README.txt not branded as ad
        assert!(files[8].is_ad && !files[8].recommended); // QR code promo image
    }

    #[test]
    fn image_pack_keeps_images() {
        let mb = 1024 * 1024;
        let files = classify_and_filter(vec![
            mk(0, "001.jpg", 4 * mb),
            mk(1, "002.png", 6 * mb),
            mk(2, "最新地址.html", 2048),
        ]);
        assert!(!files[0].is_ad && files[0].recommended);
        assert!(!files[1].is_ad && files[1].recommended);
        assert!(files[2].is_ad && !files[2].recommended);
    }
}
