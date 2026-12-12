import type { FileEntry } from '../api/client';
import { normalizeLocale, translate, translateError, type Locale } from '../i18n/index.svelte';

export type ThemePresetId = 'liquid_glass' | 'sky_bloom' | 'obsidian_pulse' | 'mist_veil' | 'custom';

function svgDataUri(svg: string): string {
  return `data:image/svg+xml,${encodeURIComponent(svg.replace(/\s+/g, ' ').trim())}`;
}

const THEME_WEB_ICONS: Record<Exclude<ThemePresetId, 'custom'>, string> = {
  // 琉璃液态：深蓝玻璃质感 + 蓝青流光 + 立体折角 K 徽标
  liquid_glass: svgDataUri(`
    <svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64">
      <defs>
        <linearGradient id="lg_bg" x1="0" y1="0" x2="1" y2="1">
          <stop offset="0%" stop-color="#17305c"/>
          <stop offset="55%" stop-color="#0d1b36"/>
          <stop offset="100%" stop-color="#070d1c"/>
        </linearGradient>
        <radialGradient id="lg_glow" cx="28%" cy="22%" r="72%">
          <stop offset="0%" stop-color="#38bdf8" stop-opacity="0.72"/>
          <stop offset="55%" stop-color="#0a84ff" stop-opacity="0.28"/>
          <stop offset="100%" stop-color="#0a84ff" stop-opacity="0"/>
        </radialGradient>
        <linearGradient id="lg_k" x1="0" y1="0" x2="1" y2="1">
          <stop offset="0%" stop-color="#ffffff"/>
          <stop offset="100%" stop-color="#bae6fd"/>
        </linearGradient>
      </defs>
      <rect width="64" height="64" rx="16" fill="url(#lg_bg)"/>
      <rect width="64" height="64" rx="16" fill="url(#lg_glow)"/>
      <rect x="2" y="2" width="60" height="60" rx="14" fill="none" stroke="#ffffff" stroke-opacity="0.22" stroke-width="1.5"/>
      <path d="M12 15c0-2.2 1.8-4 4-4h32c2.2 0 4 1.8 4 4v9c-11 4.5-29 4.5-40 0v-9z" fill="#ffffff" fill-opacity="0.12"/>
      <path d="M21 18h6.5v11.8L38.2 18h8.1L34.2 31.2 47 46h-8.3L27.5 32.8V46H21V18z" fill="url(#lg_k)"/>
    </svg>
  `),
  // 晴空流光：明澈晴空蓝渐变 + 柔白云光 + 轻盈纯白 K 徽标
  sky_bloom: svgDataUri(`
    <svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64">
      <defs>
        <linearGradient id="sb_bg" x1="0" y1="0" x2="1" y2="1">
          <stop offset="0%" stop-color="#38bdf8"/>
          <stop offset="52%" stop-color="#0a59f7"/>
          <stop offset="100%" stop-color="#1d4ed8"/>
        </linearGradient>
        <radialGradient id="sb_bloom" cx="76%" cy="20%" r="58%">
          <stop offset="0%" stop-color="#ffffff" stop-opacity="0.55"/>
          <stop offset="60%" stop-color="#bae6fd" stop-opacity="0.16"/>
          <stop offset="100%" stop-color="#ffffff" stop-opacity="0"/>
        </radialGradient>
      </defs>
      <rect width="64" height="64" rx="18" fill="url(#sb_bg)"/>
      <rect width="64" height="64" rx="18" fill="url(#sb_bloom)"/>
      <circle cx="47" cy="17" r="9" fill="#ffffff" fill-opacity="0.2"/>
      <path d="M20.5 18.5c0-1.1.9-2 2-2h4.2c1.1 0 2 .9 2 2v10.2l9.8-11.4c.5-.6 1.3-.8 2-.8h4.9c1.2 0 1.8 1.4 1 2.3L35.4 31.4 47 44.3c.8.9.2 2.2-1 2.2h-5.3c-.8 0-1.5-.3-2-.9L28.7 34v10.5c0 1.1-.9 2-2 2h-4.2c-1.1 0-2-.9-2-2v-26z" fill="#ffffff"/>
    </svg>
  `),
  // 曜石极简：纯粹黑曜磨砂 + 鲜明脉冲橙焦点 + 锐利几何 K 徽标
  obsidian_pulse: svgDataUri(`
    <svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64">
      <defs>
        <linearGradient id="op_bg" x1="0" y1="0" x2="1" y2="1">
          <stop offset="0%" stop-color="#1e222b"/>
          <stop offset="100%" stop-color="#0c0e12"/>
        </linearGradient>
        <linearGradient id="op_accent" x1="0" y1="0" x2="1" y2="1">
          <stop offset="0%" stop-color="#ff922b"/>
          <stop offset="100%" stop-color="#ff5500"/>
        </linearGradient>
      </defs>
      <rect width="64" height="64" rx="15" fill="url(#op_bg)"/>
      <rect x="2" y="2" width="60" height="60" rx="13" fill="none" stroke="#ff6900" stroke-opacity="0.38" stroke-width="1.5"/>
      <rect x="20" y="17" width="6.5" height="30" rx="2" fill="#f8fafc"/>
      <path d="M29.5 31.5L41.8 17h7.4L36.7 31.5 49.5 47h-7.8L29.5 31.5z" fill="url(#op_accent)"/>
      <circle cx="46.5" cy="17.5" r="3" fill="#ffb366"/>
    </svg>
  `),
  // 晨雾轻透：清润青绿渐变 + 轻透斜向雾光 + 温润层叠 K 徽标
  mist_veil: svgDataUri(`
    <svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64">
      <defs>
        <linearGradient id="mv_bg" x1="0" y1="0" x2="1" y2="1">
          <stop offset="0%" stop-color="#2dd4bf"/>
          <stop offset="55%" stop-color="#0d9488"/>
          <stop offset="100%" stop-color="#0f766e"/>
        </linearGradient>
        <linearGradient id="mv_veil" x1="0" y1="0" x2="1" y2="1">
          <stop offset="0%" stop-color="#ffffff" stop-opacity="0.36"/>
          <stop offset="100%" stop-color="#ffffff" stop-opacity="0"/>
        </linearGradient>
      </defs>
      <rect width="64" height="64" rx="18" fill="url(#mv_bg)"/>
      <path d="M0 18C0 8 8 0 18 0h28L0 46V18z" fill="url(#mv_veil)"/>
      <rect x="2.5" y="2.5" width="59" height="59" rx="15.5" fill="none" stroke="#ffffff" stroke-opacity="0.3" stroke-width="1.5"/>
      <path d="M21 18h6.2v11.6L38 18h7.8L33.8 31.4 46.5 46h-8L27.2 33v13H21V18z" fill="#ffffff"/>
      <circle cx="45" cy="45" r="3.2" fill="#ccfbf1"/>
    </svg>
  `),
};

function getThemeWebIcon(presetId?: string | null): string {
  const key = (presetId || 'liquid_glass').trim().toLowerCase() as Exclude<ThemePresetId, 'custom'>;
  return THEME_WEB_ICONS[key] || THEME_WEB_ICONS.liquid_glass;
}

export function getEffectiveSiteIcon(ui?: Partial<UiConfig> | null): string {
  const custom = (ui?.site_icon_url || '').trim();
  return custom || getThemeWebIcon(ui?.theme_preset);
}

export interface ThemePresetDefinition {
  id: Exclude<ThemePresetId, 'custom'>;
  name: string;
  subtitle: string;
  swatches: [string, string, string];
  web_icon: string;
  config: Pick<
    UiConfig,
    | 'theme_preset'
    | 'default_theme'
    | 'accent_color'
    | 'bg_color'
    | 'surface_color'
    | 'bg_pattern'
    | 'icon_pack'
    | 'pill_style'
    | 'login_style'
  >;
}

export const THEME_PRESETS: ThemePresetDefinition[] = [
  {
    id: 'liquid_glass',
    name: '琉璃液态',
    subtitle: '深邃磨砂 · 蓝调通透胶囊 · 精致圆角卡片',
    swatches: ['#0a84ff', '#0b101a', '#171c26'],
    web_icon: THEME_WEB_ICONS.liquid_glass,
    config: {
      theme_preset: 'liquid_glass',
      default_theme: 'dark',
      accent_color: '#0a84ff',
      bg_color: '#090d16',
      surface_color: '#161b26',
      bg_pattern: 'liquid_mesh',
      icon_pack: 'folded',
      pill_style: 'glass',
      login_style: 'centered',
    },
  },
  {
    id: 'sky_bloom',
    name: '晴空流光',
    subtitle: '晴空微光 · 柔和流体渐变 · 温润浅色秩序',
    swatches: ['#0a59f7', '#eef3fb', '#ffffff'],
    web_icon: THEME_WEB_ICONS.sky_bloom,
    config: {
      theme_preset: 'sky_bloom',
      default_theme: 'light',
      accent_color: '#0a59f7',
      bg_color: '#edf2fa',
      surface_color: '#ffffff',
      bg_pattern: 'sky_bloom',
      icon_pack: 'vivid',
      pill_style: 'soft',
      login_style: 'floating',
    },
  },
  {
    id: 'obsidian_pulse',
    name: '曜石极简',
    subtitle: '纯净黑曜 · 鲜明橙蓝焦点 · 利落轻盈排版',
    swatches: ['#ff6900', '#0d0f12', '#181b20'],
    web_icon: THEME_WEB_ICONS.obsidian_pulse,
    config: {
      theme_preset: 'obsidian_pulse',
      default_theme: 'dark',
      accent_color: '#ff6900',
      bg_color: '#0d0f12',
      surface_color: '#171a20',
      bg_pattern: 'obsidian_silk',
      icon_pack: 'minimal',
      pill_style: 'solid',
      login_style: 'minimal',
    },
  },
  {
    id: 'mist_veil',
    name: '晨雾轻透',
    subtitle: '晨雾青蓝 · 纤细描边胶囊 · 舒展空间感',
    swatches: ['#14b8a6', '#f2f7f7', '#ffffff'],
    web_icon: THEME_WEB_ICONS.mist_veil,
    config: {
      theme_preset: 'mist_veil',
      default_theme: 'light',
      accent_color: '#0d9488',
      bg_color: '#eff6f6',
      surface_color: '#ffffff',
      bg_pattern: 'mist_veil',
      icon_pack: 'pastel',
      pill_style: 'outline',
      login_style: 'card',
    },
  },
];

export interface UiConfig {
  language: string;
  site_title: string;
  default_theme: 'dark' | 'light';
  theme_preset: string;
  accent_color: string;
  bg_color: string;
  surface_color: string;
  bg_pattern: string;
  bg_custom: string;
  icon_pack: string;
  pill_style: string;
  login_style: string;
  site_icon_url: string;
  login_badge: string;
  login_title: string;
  login_subtitle: string;
  login_notice: string;
  login_button_text: string;
}

export const DEFAULT_UI: UiConfig = {
  language: 'zh-cn',
  site_title: 'KoraFS',
  default_theme: 'dark',
  theme_preset: 'liquid_glass',
  accent_color: '#0a84ff',
  bg_color: '#090d16',
  surface_color: '#161b26',
  bg_pattern: 'liquid_mesh',
  bg_custom: '',
  icon_pack: 'folded',
  pill_style: 'glass',
  login_style: 'centered',
  site_icon_url: '',
  login_badge: 'K',
  login_title: 'KoraFS',
  login_subtitle: '私有文件与影音下载控制台',
  login_notice: '',
  login_button_text: '登录',
};

function parseHexRgb(hex: string): [number, number, number] | null {
  const clean = hex.trim().replace(/^#/, '');
  if (!/^[0-9a-fA-F]{3}$|^[0-9a-fA-F]{6}$/.test(clean)) return null;
  const full = clean.length === 3 ? clean.split('').map((c) => c + c).join('') : clean;
  const n = parseInt(full, 16);
  return [(n >> 16) & 255, (n >> 8) & 255, n & 255];
}

function shiftSurface(rgb: [number, number, number], delta: number): string {
  const clamp = (v: number) => Math.max(0, Math.min(255, Math.round(v + delta)));
  return `#${[clamp(rgb[0]), clamp(rgb[1]), clamp(rgb[2])]
    .map((x) => x.toString(16).padStart(2, '0'))
    .join('')}`;
}

class AppStore {
  user = $state<{ id: number; username: string; role: string; root_dir?: string; readonly?: boolean } | null>(null);
  activeTab = $state<'files' | 'downloads' | 'settings'>('files');
  settingsTargetSection = $state<string | null>(null);
  settingsSection = $state<string>('home');
  theme = $state<'dark' | 'light'>('dark');
  ui = $state<UiConfig>({ ...DEFAULT_UI });
  lang = $derived<Locale>(normalizeLocale(this.ui.language));
  welcomeNoticeOpen = $state(false);
  welcomeNoticeShownFor = $state('');

  t = (key: string, vars?: Record<string, string | number>): string => {
    return translate(this.lang, key, vars);
  };

  err = (raw?: string | null): string => {
    return translateError(this.lang, raw);
  };

  maybeShowWelcomeNotice(username?: string) {
    const notice = (this.ui.login_notice || '').trim();
    if (!notice || !username) return;
    const key = `${username}::${notice}`;
    if (this.welcomeNoticeShownFor === key) return;
    this.welcomeNoticeShownFor = key;
    this.welcomeNoticeOpen = true;
  }

  dismissWelcomeNotice() {
    this.welcomeNoticeOpen = false;
  }

  applyUi(patch: Partial<UiConfig>, options?: { saveCache?: boolean }) {
    const merged = { ...DEFAULT_UI, ...this.ui, ...patch };
    merged.theme_preset = (merged.theme_preset || 'liquid_glass').trim().toLowerCase();
    merged.bg_pattern = (merged.bg_pattern || '').trim().toLowerCase();
    merged.icon_pack = (merged.icon_pack || 'folded').trim().toLowerCase();
    this.ui = merged;
    if (typeof document !== 'undefined') {
      document.title = this.ui.site_title || 'KoraFS';
      const loc = normalizeLocale(this.ui.language);
      document.documentElement.lang = loc === 'zh-tw' ? 'zh-TW' : loc === 'en' ? 'en' : 'zh-CN';

      const preset = this.ui.theme_preset;
      const pillStyle = (this.ui.pill_style || 'glass').trim().toLowerCase();
      const loginStyle = (this.ui.login_style || 'centered').trim().toLowerCase();
      document.documentElement.setAttribute('data-theme-preset', preset);
      document.documentElement.setAttribute('data-pill-style', pillStyle);
      document.documentElement.setAttribute('data-login-style', loginStyle);

      const rootStyle = document.documentElement.style;
      const accentRgb = parseHexRgb(this.ui.accent_color) || [10, 132, 255];
      const accentHex = parseHexRgb(this.ui.accent_color) ? this.ui.accent_color.trim() : '#0a84ff';
      rootStyle.setProperty('--accent', accentHex);
      for (const pct of [10, 12, 14, 15, 25, 40, 60] as const) {
        rootStyle.setProperty(
          `--accent-${pct}`,
          `rgba(${accentRgb[0]}, ${accentRgb[1]}, ${accentRgb[2]}, ${pct / 100})`
        );
      }

      const bgRgb = parseHexRgb(this.ui.bg_color);
      const bgHex = bgRgb ? this.ui.bg_color.trim() : '';
      if (bgHex) rootStyle.setProperty('--bg-page', bgHex);
      else rootStyle.removeProperty('--bg-page');

      const surfRgb = parseHexRgb(this.ui.surface_color);
      let cardRgb: [number, number, number] = this.ui.default_theme === 'light' ? [255, 255, 255] : [22, 22, 24];
      if (surfRgb) {
        cardRgb = surfRgb;
        const surfHex = this.ui.surface_color.trim();
        const surfLuma = (0.299 * surfRgb[0] + 0.587 * surfRgb[1] + 0.114 * surfRgb[2]) / 255;
        rootStyle.setProperty('--surface-card', surfHex);
        rootStyle.setProperty('--surface-elevated', shiftSurface(surfRgb, surfLuma < 0.5 ? 14 : -6));
      } else if (bgRgb) {
        const bgLuma = (0.299 * bgRgb[0] + 0.587 * bgRgb[1] + 0.114 * bgRgb[2]) / 255;
        const derivedCard = bgLuma < 0.55 ? shiftSurface(bgRgb, 18) : '#ffffff';
        cardRgb = parseHexRgb(derivedCard) || [255, 255, 255];
        rootStyle.setProperty('--surface-card', derivedCard);
        rootStyle.setProperty('--surface-elevated', bgLuma < 0.55 ? shiftSurface(bgRgb, 28) : '#ffffff');
      } else {
        rootStyle.removeProperty('--surface-card');
        rootStyle.removeProperty('--surface-elevated');
      }

      const effectiveRgb = surfRgb || bgRgb;
      let isLightSurface = this.ui.default_theme === 'light';
      if (effectiveRgb) {
        const effLuma = (0.299 * effectiveRgb[0] + 0.587 * effectiveRgb[1] + 0.114 * effectiveRgb[2]) / 255;
        isLightSurface = effLuma >= 0.56;
      }
      this.theme = isLightSurface ? 'light' : 'dark';
      document.documentElement.classList.toggle('dark', !isLightSurface);
      if (effectiveRgb) {
        rootStyle.setProperty('--text-primary', isLightSurface ? '#111827' : '#f5f5f7');
        rootStyle.setProperty('--text-muted', isLightSurface ? '#6b7280' : '#8e8e93');
        rootStyle.setProperty('--hairline', isLightSurface ? 'rgba(15, 23, 42, 0.08)' : 'rgba(255, 255, 255, 0.09)');
        rootStyle.setProperty('--surface-subtle', isLightSurface ? 'rgba(15, 23, 42, 0.05)' : 'rgba(255, 255, 255, 0.08)');
      } else {
        rootStyle.removeProperty('--text-primary');
        rootStyle.removeProperty('--text-muted');
        rootStyle.removeProperty('--hairline');
        rootStyle.removeProperty('--surface-subtle');
      }

      const pat = (this.ui.bg_pattern || '').trim().toLowerCase();
      const customUrl = (this.ui.bg_custom || '').trim();
      const activePat = pat === 'custom' && !customUrl ? '' : pat;
      document.documentElement.setAttribute('data-bg-pattern', activePat);
      rootStyle.setProperty(
        '--surface-card-glass',
        `rgba(${cardRgb[0]}, ${cardRgb[1]}, ${cardRgb[2]}, ${isLightSurface ? 0.8 : 0.74})`
      );
      rootStyle.setProperty(
        '--surface-toast',
        `rgba(${cardRgb[0]}, ${cardRgb[1]}, ${cardRgb[2]}, ${isLightSurface ? 0.92 : 0.88})`
      );
      rootStyle.setProperty(
        '--bg-scrim',
        isLightSurface ? 'rgba(245, 247, 252, 0.66)' : 'rgba(8, 10, 14, 0.62)'
      );
      if (activePat === 'custom' && customUrl) {
        const safeCssUrl = customUrl.replace(/["\\]/g, '');
        rootStyle.setProperty('--bg-custom-image', `url("${safeCssUrl}")`);
      } else {
        rootStyle.removeProperty('--bg-custom-image');
      }

      document
        .getElementById('meta-theme-color')
        ?.setAttribute('content', bgHex || (isLightSurface ? '#f2f2f7' : '#000000'));

      const effectiveIcon = getEffectiveSiteIcon(this.ui);
      let fav = document.querySelector<HTMLLinkElement>('link[rel="icon"]');
      if (!fav) {
        fav = document.createElement('link');
        fav.rel = 'icon';
        document.head.appendChild(fav);
      }
      if (effectiveIcon.startsWith('data:image/svg+xml')) fav.type = 'image/svg+xml';
      else fav.removeAttribute('type');
      fav.href = effectiveIcon;

      let touch = document.querySelector<HTMLLinkElement>('link[rel="apple-touch-icon"]');
      if (!touch) {
        touch = document.createElement('link');
        touch.rel = 'apple-touch-icon';
        document.head.appendChild(touch);
      }
      touch.href = effectiveIcon;
    }

    if (options?.saveCache && typeof localStorage !== 'undefined') {
      try {
        localStorage.setItem('korafs_ui', JSON.stringify(this.ui));
      } catch {}
    }
  }

  currentMount = $state('root');
  currentPath = $state('');
  entries = $state<FileEntry[]>([]);
  backHandler: (() => boolean) | null = null;
  backPrompt = $state('');
  activeDocument = $state<{ mount: string; path: string } | null>(null);
  activeImage = $state<{ mount: string; path: string; name: string } | null>(null);
  activePopover = $state<'none' | 'add' | 'topmenu' | 'ctx' | 'blankctx' | 'more'>('none');
  dismissedJobIds = $state<Set<string>>(new Set());
  dismissJob(id: string) {
    if (!this.dismissedJobIds.has(id)) {
      this.dismissedJobIds = new Set([...this.dismissedJobIds, id]);
    }
  }
  // 目录列表与滚动位置内存缓存（LRU 64 条）：进入子目录再返回上级时零延迟秒开，后台静默校验变更
  private dirCache = new Map<string, { entries: FileEntry[]; ts: number }>();
  private dirScrollCache = new Map<string, number>();
  settingsCache: any = null;
  dlStatusesCache: Record<string, any> | null = null;
  dlTasksCache: any[] | null = null;
  dlEnginesCache: string[] | null = null;
  dlDefaultsCache: { qb: string; aria2: string; transmission: string; xunlei: string } | null = null;

  private dirKey(mount: string, path: string): string {
    return `${mount}::${path}`;
  }

  getDirCache(mount: string, path: string): FileEntry[] | null {
    const key = this.dirKey(mount, path);
    const hit = this.dirCache.get(key);
    if (!hit) return null;
    // LRU 刷新
    this.dirCache.delete(key);
    this.dirCache.set(key, hit);
    return hit.entries;
  }

  setDirCache(mount: string, path: string, entries: FileEntry[]) {
    const key = this.dirKey(mount, path);
    if (this.dirCache.has(key)) this.dirCache.delete(key);
    else if (this.dirCache.size >= 64) {
      const oldest = this.dirCache.keys().next().value;
      if (oldest !== undefined) this.dirCache.delete(oldest);
    }
    this.dirCache.set(key, { entries, ts: Date.now() });
  }

  invalidateDirCache(mount?: string, path?: string) {
    if (mount === undefined) {
      this.dirCache.clear();
      return;
    }
    if (path !== undefined) {
      this.dirCache.delete(this.dirKey(mount, path));
      return;
    }
    const prefix = `${mount}::`;
    for (const k of [...this.dirCache.keys()]) {
      if (k.startsWith(prefix)) this.dirCache.delete(k);
    }
  }

  saveDirScroll(mount: string, path: string, top: number) {
    this.dirScrollCache.set(this.dirKey(mount, path), Math.max(0, top));
  }

  getDirScroll(mount: string, path: string): number {
    return this.dirScrollCache.get(this.dirKey(mount, path)) ?? 0;
  }

  clearAllPageCaches() {
    this.dirCache.clear();
    this.dirScrollCache.clear();
    this.settingsCache = null;
    this.dlStatusesCache = null;
    this.dlTasksCache = null;
    this.dlEnginesCache = null;
    this.dlDefaultsCache = null;
  }

  buildRouteHash(): string {
    if (this.activeTab === 'downloads') return '#/downloads';
    if (this.activeTab === 'settings') {
      const sec = (this.settingsSection || '').trim();
      return sec && sec !== 'home' ? `#/settings/${encodeURIComponent(sec)}` : '#/settings';
    }
    const params = new URLSearchParams();
    if (this.currentMount && this.currentMount !== 'root') {
      params.set('mount', this.currentMount);
    }
    if (this.currentPath) {
      params.set('path', this.currentPath);
    }
    const qs = params.toString();
    return qs ? `#/files?${qs}` : '#/files';
  }

  restoreFromHash(rawHash: string): boolean {
    const clean = (rawHash || '').replace(/^#/, '').trim();
    if (!clean) return false;
    const [rawRoute, rawQuery = ''] = clean.split('?');
    const route = rawRoute.replace(/^\/+/, '');
    if (route === 'downloads') {
      this.activeTab = 'downloads';
      return true;
    }
    if (route === 'settings' || route.startsWith('settings/')) {
      this.activeTab = 'settings';
      const sec = route.includes('/') ? decodeURIComponent(route.slice('settings/'.length)) : 'home';
      this.settingsSection = sec || 'home';
      this.settingsTargetSection = sec && sec !== 'home' ? sec : null;
      return true;
    }
    if (route === 'files' || route === '') {
      const qs = new URLSearchParams(rawQuery);
      const mount = qs.get('mount');
      const path = qs.get('path');
      this.activeTab = 'files';
      if (mount) this.currentMount = mount;
      if (path) this.currentPath = path;
      return Boolean(mount || path);
    }
    return false;
  }

  private navLayerSeq = 0;

  /** 在用户真实点击/手势中压入一层浏览器历史，保证移动端与 PC 端严格逐级返回不被浏览器跳过 */
  pushNavLayer(tag = 'layer') {
    if (!this.user || typeof window === 'undefined') return;
    try {
      this.navLayerSeq += 1;
      window.history.pushState({ kfsLayer: true, tag, seq: this.navLayerSeq }, '');
    } catch {}
  }
}
export const appStore = new AppStore();
