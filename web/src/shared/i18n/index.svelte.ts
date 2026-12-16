import { ZH_CN } from './locales/zh-cn';
import { ZH_TW } from './locales/zh-tw';
import { EN } from './locales/en';

export type Locale = 'zh-cn' | 'zh-tw' | 'en';

export function normalizeLocale(raw?: string | null): Locale {
  const s = (raw || '').trim().toLowerCase();
  if (s === 'zh-tw' || s === 'zh_tw' || s === 'zh-hk' || s === 'cht') return 'zh-tw';
  if (s === 'en' || s.startsWith('en-')) return 'en';
  return 'zh-cn';
}

const DICTS: Record<Locale, Record<string, string>> = {
  'zh-cn': ZH_CN,
  'zh-tw': ZH_TW,
  en: EN,
};
export function translate(locale: Locale, key: string, vars?: Record<string, string | number>): string {
  const raw = DICTS[locale]?.[key] ?? ZH_CN[key] ?? key;
  if (!vars) return raw;
  return raw.replace(/\{(\w+)\}/g, (_, k) => String(vars[k] ?? ''));
}

const ERROR_PATTERNS: Array<[RegExp, string, string, string]> = [
  [/timeout fetching.*magnet.*metadata|解析元数据超时|获取磁力元数据超时|磁力.*超时/i, '解析元数据超时', '解析中繼資料逾時', 'Metadata resolution timed out'],
  [/aria2.*timeout|aria2.*timed out|aria2.*超时/i, 'aria2 响应超时', 'aria2 回應逾時', 'aria2 timed out'],
  [/qbittorrent.*timeout|qb.*timed out|qb.*超时/i, 'qBittorrent 响应超时', 'qBittorrent 回應逾時', 'qBittorrent timed out'],
  [/connection refused|failed to connect|error sending request|econnrefused|无法连接/i, '无法连接远程服务', '無法連線至遠端服務', 'Unable to connect to remote service'],
  [/request timed out|timed out|deadline has elapsed|timeout/i, '请求超时', '請求逾時', 'Request timed out'],
  [/network error|failed to fetch|load failed/i, '网络连接异常', '網路連線異常', 'Network error'],
  [/unauthorized|invalid token|token expired|未登录|登录已过期/i, '登录状态已过期', '登入狀態已過期', 'Session expired'],
  [/forbidden|permission denied|只读|无权限|仅限管理员/i, '无权执行此操作', '無權執行此操作', 'Permission denied'],
  [/not found|no such file|不存在|找不到/i, '目标文件或资源不存在', '目標檔案或資源不存在', 'Resource not found'],
  [/already exists|已存在/i, '同名文件或目录已存在', '同名檔案或目錄已存在', 'Already exists'],
  [/wrong password|invalid password|incorrect password|密码错误/i, '密码错误', '密碼錯誤', 'Incorrect password'],
  [/password required|encrypted|需要密码/i, '压缩包已加密', '壓縮檔已加密', 'Archive is encrypted'],
  [/no space left|disk full|磁盘空间不足/i, '服务器磁盘空间不足', '伺服器磁碟空間不足', 'Insufficient disk space'],
  [/aria2.*not configured|未配置.*aria2/i, '未配置 aria2 下载器', '尚未設定 aria2 下載器', 'aria2 not configured'],
  [/qbittorrent.*not configured|未配置.*qb/i, '未配置 qBittorrent 下载器', '尚未設定 qBittorrent 下載器', 'qBittorrent not configured'],
  [/qbittorrent.*login failed|qb.*登录失败|invalid credentials|用户名或密码错误/i, '账号或密码错误', '帳號或密碼錯誤', 'Invalid credentials'],
  [/magnet|torrent.*invalid|无效.*磁力|无效.*种子/i, '无效的磁力链接或种子文件', '無效的磁力連結或種子檔案', 'Invalid magnet or torrent'],
  [/gid.*not found|任务不存在/i, '下载任务不存在', '下載任務不存在', 'Download task not found'],
  [/share.*not found|分享.*不存在|分享.*失效/i, '分享链接不存在或已失效', '分享連結不存在或已失效', 'Share link not found'],
  [/file too large|payload too large|文件过大/i, '文件体积超出限制', '檔案體積超出限制', 'File too large'],
  [/unsupported.*format|不支持.*格式/i, '暂不支持该文件格式', '暫不支援此檔案格式', 'Unsupported format'],
  [/ffmpeg|ffprobe|transcode|转码失败/i, '媒体处理失败', '媒體處理失敗', 'Media processing failed'],
  [/压缩失败|解压失败|启动 7z 失败|ARCHIVE_CORRUPT/i, '压缩包处理失败', '壓縮檔處理失敗', 'Archive operation failed'],
  [/internal server error|服务器内部错误/i, '服务器内部错误', '伺服器內部錯誤', 'Internal server error'],
];

export function translateError(locale: Locale, raw?: string | null): string {
  const msg = (raw || '').trim();
  if (!msg) {
    return locale === 'en' ? 'Operation failed' : locale === 'zh-tw' ? '操作失敗' : '操作失败';
  }
  for (const [pattern, zhCn, zhTw, en] of ERROR_PATTERNS) {
    if (pattern.test(msg)) {
      return locale === 'en' ? en : locale === 'zh-tw' ? zhTw : zhCn;
    }
  }
  const isPureAscii = /^[\x20-\x7E\r\n\t]+$/.test(msg);
  if (isPureAscii && locale !== 'en') {
    if (/^http\s+\d+/i.test(msg) || /status\s+\d+/i.test(msg)) {
      return locale === 'zh-tw' ? '服務回應異常' : '服务响应异常';
    }
    return locale === 'zh-tw' ? '操作失敗' : '操作失败';
  }
  return msg;
}
