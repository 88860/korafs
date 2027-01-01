import type { FileEntry } from '../api/client';
import { clearAllThumbCache } from '../actions/thumb';
import { normalizeLocale, translate, translateError, type Locale } from '../i18n/index.svelte';

import {
  getCloseWatcherCtor,
  isAndroidCloseWatcherSupported,
  type CloseWatcherInstance,
} from '../utils/platform';

type ThemePresetId = 'carbon_dark' | 'porcelain_light' | 'obsidian_ember' | 'slate_mist' | 'graphite_indigo' | 'warm_linen' | 'custom';

export type LoginStyleId = 'focused' | 'split' | 'elevated' | 'clock' | 'minimal';

export function normalizeLoginStyle(raw?: string | null): LoginStyleId {
  const v = (raw || '').trim().toLowerCase();
  if (v === 'focused' || v === 'card') return 'focused';
  if (v === 'split' || v === 'floating') return 'split';
  if (v === 'elevated' || v === 'centered' || v === 'glass') return 'elevated';
  if (v === 'clock') return 'clock';
  if (v === 'minimal') return 'minimal';
  return 'focused';
}

interface BuiltinWebIcon {
  id: string;
  label: string;
  labelTw: string;
  labelEn: string;
  url: string;
}

export const BUILTIN_WEB_ICONS: BuiltinWebIcon[] = [
  { id: 'prism', label: '冰蓝棱镜', labelTw: '冰藍稜鏡', labelEn: 'Ice Prism', url: '/icons/kora-prism.png' },
  { id: 'halo', label: '晴空云环', labelTw: '晴空雲環', labelEn: 'Sky Halo', url: '/icons/kora-halo.png' },
  { id: 'ember', label: '熔橙光刃', labelTw: '熔橙光刃', labelEn: 'Ember Blade', url: '/icons/kora-ember.png' },
  { id: 'jade', label: '青玉菱环', labelTw: '青玉菱環', labelEn: 'Jade Ring', url: '/icons/kora-jade.png' },
  { id: 'indigo', label: '星曜交环', labelTw: '星曜交環', labelEn: 'Indigo Orbit', url: '/icons/kora-indigo.png' },
  { id: 'clay', label: '暖陶印记', labelTw: '暖陶印記', labelEn: 'Warm Clay', url: '/icons/kora-clay.png' },
];

const THEME_WEB_ICONS: Record<Exclude<ThemePresetId, 'custom'>, string> = {
  carbon_dark: '/icons/kora-prism.png',
  porcelain_light: '/icons/kora-halo.png',
  obsidian_ember: '/icons/kora-ember.png',
  slate_mist: '/icons/kora-jade.png',
  graphite_indigo: '/icons/kora-indigo.png',
  warm_linen: '/icons/kora-clay.png',
};

function getThemeWebIcon(presetId?: string | null): string {
  const key = (presetId || 'carbon_dark').trim().toLowerCase() as Exclude<ThemePresetId, 'custom'>;
  return THEME_WEB_ICONS[key] || THEME_WEB_ICONS.carbon_dark;
}

export function getEffectiveSiteIcon(ui?: Partial<UiConfig> | null): string {
  const custom = (ui?.site_icon_url || '').trim();
  return custom || getThemeWebIcon(ui?.theme_preset);
}

interface ThemePresetDefinition {
  id: Exclude<ThemePresetId, 'custom'>;
  nameKey: string;
  subtitleKey: string;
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
    | 'glass_opacity'
    | 'icon_pack'
    | 'login_style'
  >;
}

export const THEME_PRESETS: ThemePresetDefinition[] = [
  {
    id: 'carbon_dark',
    nameKey: 'settings.presetCarbonName',
    subtitleKey: 'settings.presetCarbonSub',
    swatches: ['#3b82f6', '#09090b', '#131316'],
    web_icon: THEME_WEB_ICONS.carbon_dark,
    config: {
      theme_preset: 'carbon_dark',
      default_theme: 'dark',
      accent_color: '#3b82f6',
      bg_color: '#09090b',
      surface_color: '#131316',
      bg_pattern: '',
      glass_opacity: 68,
      icon_pack: 'minimal',
      login_style: 'focused',
    },
  },
  {
    id: 'porcelain_light',
    nameKey: 'settings.presetPorcelainName',
    subtitleKey: 'settings.presetPorcelainSub',
    swatches: ['#2563eb', '#f5f7fb', '#ffffff'],
    web_icon: THEME_WEB_ICONS.porcelain_light,
    config: {
      theme_preset: 'porcelain_light',
      default_theme: 'light',
      accent_color: '#2563eb',
      bg_color: '#f5f7fb',
      surface_color: '#ffffff',
      bg_pattern: '',
      glass_opacity: 72,
      icon_pack: 'minimal',
      login_style: 'split',
    },
  },
  {
    id: 'obsidian_ember',
    nameKey: 'settings.presetObsidianName',
    subtitleKey: 'settings.presetObsidianSub',
    swatches: ['#e56b24', '#0c0c0e', '#16161a'],
    web_icon: THEME_WEB_ICONS.obsidian_ember,
    config: {
      theme_preset: 'obsidian_ember',
      default_theme: 'dark',
      accent_color: '#e56b24',
      bg_color: '#0c0c0e',
      surface_color: '#16161a',
      bg_pattern: '',
      glass_opacity: 68,
      icon_pack: 'minimal',
      login_style: 'minimal',
    },
  },
  {
    id: 'slate_mist',
    nameKey: 'settings.presetMistName',
    subtitleKey: 'settings.presetMistSub',
    swatches: ['#0f766e', '#edf2f6', '#ffffff'],
    web_icon: THEME_WEB_ICONS.slate_mist,
    config: {
      theme_preset: 'slate_mist',
      default_theme: 'light',
      accent_color: '#0f766e',
      bg_color: '#edf2f6',
      surface_color: '#ffffff',
      bg_pattern: '',
      glass_opacity: 72,
      icon_pack: 'minimal',
      login_style: 'elevated',
    },
  },
  {
    id: 'graphite_indigo',
    nameKey: 'settings.presetGraphiteName',
    subtitleKey: 'settings.presetGraphiteSub',
    swatches: ['#5e6ad2', '#0b0d12', '#141821'],
    web_icon: THEME_WEB_ICONS.graphite_indigo,
    config: {
      theme_preset: 'graphite_indigo',
      default_theme: 'dark',
      accent_color: '#5e6ad2',
      bg_color: '#0b0d12',
      surface_color: '#141821',
      bg_pattern: '',
      glass_opacity: 68,
      icon_pack: 'minimal',
      login_style: 'focused',
    },
  },
  {
    id: 'warm_linen',
    nameKey: 'settings.presetWarmName',
    subtitleKey: 'settings.presetWarmSub',
    swatches: ['#b45309', '#f5f1e8', '#fdfcf9'],
    web_icon: THEME_WEB_ICONS.warm_linen,
    config: {
      theme_preset: 'warm_linen',
      default_theme: 'light',
      accent_color: '#b45309',
      bg_color: '#f5f1e8',
      surface_color: '#fdfcf9',
      bg_pattern: '',
      glass_opacity: 74,
      icon_pack: 'folded',
      login_style: 'split',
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
  glass_opacity: number;
  icon_pack: string;
  login_style: string;
  site_icon_url: string;
  login_title: string;
  login_subtitle: string;
  login_notice: string;
  login_button_text: string;
}

export const DEFAULT_UI: UiConfig = {
  language: 'zh-cn',
  site_title: 'KoraFS',
  default_theme: 'dark',
  theme_preset: 'carbon_dark',
  accent_color: '#0a84ff',
  bg_color: '#09090b',
  surface_color: '#131316',
  bg_pattern: '',
  bg_custom: '',
  glass_opacity: 68,
  icon_pack: 'folded',
  login_style: 'focused',
  site_icon_url: '',
  login_title: 'KoraFS',
  login_subtitle: '',
  login_notice: '',
  login_button_text: '',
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
  user = $state<{ id: number; username: string; role: string; root_dir?: string; readonly?: boolean; allow_hidden?: boolean } | null>(null);
  activeTab = $state<'files' | 'downloads' | 'settings'>('files');
  settingsTargetSection = $state<string | null>(null);
  settingsSection = $state<string>('home');
  theme = $state<'dark' | 'light'>('dark');
  ui = $state<UiConfig>({ ...DEFAULT_UI });
  lang = $derived<Locale>(normalizeLocale(this.ui.language));
  welcomeNoticeOpen = $state(false);
  private welcomeNoticeShownFor = '';

  t = (key: string, vars?: Record<string, string | number>): string => {
    return translate(this.lang, key, vars);
  };

  err = (raw?: unknown): string => {
    const msg =
      raw instanceof Error
        ? raw.message
        : typeof raw === 'string'
          ? raw
          : raw && typeof raw === 'object' && 'message' in raw
            ? String((raw as { message: unknown }).message ?? '')
            : null;
    return translateError(this.lang, msg);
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

  toggleQuickTheme(saveCache = true) {
    const nextId = this.theme === 'dark' ? 'porcelain_light' : 'carbon_dark';
    const preset = THEME_PRESETS.find((p) => p.id === nextId);
    if (preset) {
      // 仅切换亮/暗配色，保留用户配置的登录样式、壁纸图案与图标包
      this.applyUi(
        {
          theme_preset: preset.config.theme_preset,
          default_theme: preset.config.default_theme,
          accent_color: preset.config.accent_color,
          bg_color: preset.config.bg_color,
          surface_color: preset.config.surface_color,
          glass_opacity: preset.config.glass_opacity,
        },
        { saveCache }
      );
    }
  }

  applyUi(patch: Partial<UiConfig>, options?: { saveCache?: boolean }) {
    const merged = { ...DEFAULT_UI, ...this.ui, ...patch };
    merged.theme_preset = (merged.theme_preset || 'carbon_dark').trim().toLowerCase();
    merged.bg_pattern = (merged.bg_pattern || '').trim().toLowerCase();
    const rawOp = Number(merged.glass_opacity);
    merged.glass_opacity = Number.isFinite(rawOp) ? Math.min(100, Math.max(20, Math.round(rawOp))) : 68;
    merged.icon_pack = (merged.icon_pack || 'folded').trim().toLowerCase();
    merged.login_style = normalizeLoginStyle(merged.login_style);
    this.ui = merged;
    if (typeof document !== 'undefined') {
      document.title = this.ui.site_title || 'KoraFS';
      const loc = normalizeLocale(this.ui.language);
      document.documentElement.lang = loc === 'zh-tw' ? 'zh-TW' : loc === 'en' ? 'en' : 'zh-CN';

      const preset = this.ui.theme_preset;
      document.documentElement.setAttribute('data-theme-preset', preset);

      const rootStyle = document.documentElement.style;
      const setVar = (name: string, val: string) => {
        if (rootStyle.getPropertyValue(name) !== val) rootStyle.setProperty(name, val);
      };
      const accentRgb = parseHexRgb(this.ui.accent_color) || [10, 132, 255];
      const accentHex = parseHexRgb(this.ui.accent_color) ? this.ui.accent_color.trim() : '#0a84ff';
      setVar('--accent', accentHex);
      for (const pct of [10, 12, 14, 15, 25, 40, 60] as const) {
        setVar(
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
      if (bgRgb) {
        const bgLuma2 = (0.299 * bgRgb[0] + 0.587 * bgRgb[1] + 0.114 * bgRgb[2]) / 255;
        rootStyle.setProperty('--bg-sidebar', shiftSurface(bgRgb, bgLuma2 < 0.55 ? 6 : -6));
      } else {
        rootStyle.removeProperty('--bg-sidebar');
      }
      if (effectiveRgb) {
        const isWarmLinen = isLightSurface && preset === 'warm_linen';
        rootStyle.setProperty('--text-primary', isWarmLinen ? '#1c1917' : isLightSurface ? '#0f172a' : '#f3f4f6');
        rootStyle.setProperty('--text-secondary', isWarmLinen ? '#57534e' : isLightSurface ? '#475569' : '#a1a7b3');
        rootStyle.setProperty('--text-muted', isWarmLinen ? '#78716c' : isLightSurface ? '#64748b' : '#7c8391');
        rootStyle.setProperty('--border-subtle', isWarmLinen ? 'rgba(41, 37, 36, 0.09)' : isLightSurface ? 'rgba(15, 23, 42, 0.08)' : 'rgba(255, 255, 255, 0.085)');
        rootStyle.setProperty('--border-default', isWarmLinen ? 'rgba(41, 37, 36, 0.14)' : isLightSurface ? 'rgba(15, 23, 42, 0.125)' : 'rgba(255, 255, 255, 0.13)');
        rootStyle.setProperty('--border-strong', isWarmLinen ? 'rgba(41, 37, 36, 0.22)' : isLightSurface ? 'rgba(15, 23, 42, 0.20)' : 'rgba(255, 255, 255, 0.22)');
        rootStyle.setProperty('--surface-subtle', isWarmLinen ? 'rgba(41, 37, 36, 0.045)' : isLightSurface ? 'rgba(15, 23, 42, 0.04)' : 'rgba(255, 255, 255, 0.055)');
        rootStyle.setProperty('--surface-hover', isWarmLinen ? 'rgba(41, 37, 36, 0.045)' : isLightSurface ? 'rgba(15, 23, 42, 0.04)' : 'rgba(255, 255, 255, 0.05)');
        rootStyle.setProperty('--surface-active', isWarmLinen ? 'rgba(41, 37, 36, 0.08)' : isLightSurface ? 'rgba(15, 23, 42, 0.075)' : 'rgba(255, 255, 255, 0.09)');
      } else {
        for (const prop of ['--text-primary', '--text-secondary', '--text-muted', '--border-subtle', '--border-default', '--border-strong', '--surface-subtle', '--surface-hover', '--surface-active']) {
          rootStyle.removeProperty(prop);
        }
      }

      const pat = (this.ui.bg_pattern || '').trim().toLowerCase();
      const customUrl = (this.ui.bg_custom || '').trim();
      const activePat = pat === 'custom' && !customUrl ? '' : pat;
      document.documentElement.setAttribute('data-bg-pattern', activePat);
      const toolbarRgb = bgRgb || cardRgb;
      const baseAlpha = this.ui.glass_opacity / 100;
      const cardAlpha = baseAlpha.toFixed(2);
      const floatAlpha = Math.min(0.95, baseAlpha + 0.14).toFixed(2);
      const toolbarAlpha = Math.min(0.92, baseAlpha + 0.08).toFixed(2);
      rootStyle.setProperty(
        '--surface-card-glass',
        `rgba(${cardRgb[0]}, ${cardRgb[1]}, ${cardRgb[2]}, ${cardAlpha})`
      );
      rootStyle.setProperty(
        '--surface-float-glass',
        `rgba(${cardRgb[0]}, ${cardRgb[1]}, ${cardRgb[2]}, ${floatAlpha})`
      );
      rootStyle.setProperty(
        '--surface-toolbar-glass',
        `rgba(${toolbarRgb[0]}, ${toolbarRgb[1]}, ${toolbarRgb[2]}, ${toolbarAlpha})`
      );
      rootStyle.setProperty(
        '--glass-highlight',
        isLightSurface ? 'rgba(255, 255, 255, 0.72)' : 'rgba(255, 255, 255, 0.075)'
      );
      rootStyle.colorScheme = isLightSurface ? 'light' : 'dark';
      rootStyle.setProperty(
        '--bg-scrim',
        isLightSurface ? 'rgba(245, 247, 252, 0.66)' : 'rgba(8, 10, 14, 0.62)'
      );
      const bgImg = document.getElementById('korafs-bg-img') as HTMLImageElement | null;
      if (bgImg) {
        if (activePat === 'custom' && customUrl) {
          if (bgImg.getAttribute('src') !== customUrl) {
            bgImg.removeAttribute('data-bg-error');
            bgImg.setAttribute('src', customUrl);
          }
        } else {
          bgImg.removeAttribute('src');
          bgImg.removeAttribute('data-bg-error');
        }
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
  entries = $state.raw<FileEntry[]>([]);
  backHandler: (() => boolean) | null = null;
  backPrompt = $state('');
  exitConfirmActive = $state(false);
  private closeWatcher: CloseWatcherInstance | null = null;
  private closeRequestHandler: (() => void) | null = null;
  private exitPromptTimer: ReturnType<typeof setTimeout> | null = null;
  activeDocument = $state<{ mount: string; path: string } | null>(null);
  activeImage = $state<{ mount: string; path: string; name: string; list?: Array<{ mount: string; path: string; name: string }>; index?: number } | null>(null);
  activePopover = $state<'none' | 'add' | 'topmenu' | 'ctx' | 'blankctx' | 'more' | 'dl-engine'>('none');
  mediaPlaying = $state(false);
  bottomBarActive = $state(false);
  taskSheetOpen = $state(false);
  loginPreviewActive = $state(false);
  dismissedJobIds = $state<Set<string>>(new Set());
  dismissJob(id: string) {
    if (!this.dismissedJobIds.has(id)) {
      this.dismissedJobIds = new Set([...this.dismissedJobIds, id]);
    }
  }
  dismissJobs(ids: string[]) {
    if (ids.length === 0) return;
    let changed = false;
    const next = new Set(this.dismissedJobIds);
    for (const id of ids) {
      if (!next.has(id)) {
        next.add(id);
        changed = true;
      }
    }
    if (changed) this.dismissedJobIds = next;
  }
  // 目录列表与滚动位置内存缓存（LRU 64 条）：进入子目录再返回上级时零延迟秒开，后台静默校验变更
  private dirCache = new Map<string, { entries: FileEntry[]; ts: number }>();
  private dirScrollCache = new Map<string, number>();
  settingsCache: any = null;
  dlStatusesCache: Record<string, any> | null = null;
  xunleiAuthCache: any = null;
  private static readonly initialDlCache = AppStore.readDlEnginesCache();
  dlEnginesCache = $state<string[]>(AppStore.initialDlCache.engines);
  dlDefaultsCache = $state<Record<string, string>>(AppStore.initialDlCache.defaults);
  dlTasksCache: any[] | null = null;
  rootDirCache = $state<string>(AppStore.readRootDirCache());
  private sessionResetHooks = new Set<() => void>();

  private static readDlEnginesCache(): { engines: string[]; defaults: Record<string, string> } {
    if (typeof localStorage === 'undefined') return { engines: [], defaults: {} };
    try {
      const raw = localStorage.getItem('korafs_dl_engines_v1');
      if (!raw) return { engines: [], defaults: {} };
      const parsed = JSON.parse(raw);
      const engines = Array.isArray(parsed?.engines)
        ? parsed.engines.filter((x: unknown): x is string => typeof x === 'string')
        : [];
      const defaults =
        parsed?.defaults && typeof parsed.defaults === 'object' ? (parsed.defaults as Record<string, string>) : {};
      return { engines, defaults };
    } catch {
      return { engines: [], defaults: {} };
    }
  }

  private static readRootDirCache(): string {
    if (typeof localStorage === 'undefined') return '';
    try {
      return localStorage.getItem('korafs_root_dir_v1') || '';
    } catch {
      return '';
    }
  }

  setDlEnginesCache(engines: string[], defaults?: Record<string, string>) {
    this.dlEnginesCache = [...engines];
    if (defaults) {
      this.dlDefaultsCache = { ...defaults };
    }
    if (typeof localStorage !== 'undefined') {
      try {
        localStorage.setItem(
          'korafs_dl_engines_v1',
          JSON.stringify({ engines: this.dlEnginesCache, defaults: this.dlDefaultsCache })
        );
      } catch {}
    }
  }

  setRootDirCache(dir: string) {
    this.rootDirCache = dir || '';
    if (typeof localStorage !== 'undefined') {
      try {
        if (this.rootDirCache) localStorage.setItem('korafs_root_dir_v1', this.rootDirCache);
        else localStorage.removeItem('korafs_root_dir_v1');
      } catch {}
    }
  }

  registerSessionReset(fn: () => void) {
    this.sessionResetHooks.add(fn);
  }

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
    const key = this.dirKey(mount, path);
    if (this.dirScrollCache.has(key)) this.dirScrollCache.delete(key);
    else if (this.dirScrollCache.size >= 128) {
      const oldest = this.dirScrollCache.keys().next().value;
      if (oldest !== undefined) this.dirScrollCache.delete(oldest);
    }
    this.dirScrollCache.set(key, Math.max(0, top));
  }

  getDirScroll(mount: string, path: string): number {
    return this.dirScrollCache.get(this.dirKey(mount, path)) ?? 0;
  }

  clearAllPageCaches() {
    this.dirCache.clear();
    this.dirScrollCache.clear();
    this.settingsCache = null;
    this.dlStatusesCache = null;
    this.xunleiAuthCache = null;
    this.dlTasksCache = null;
    this.setDlEnginesCache([], {});
    this.setRootDirCache('');
  }

  /** 退出登录或会话失效时彻底清空用户视图状态、任务/上传队列与私有缩略图缓存，防止跨账号残留 */
  resetSession() {
    this.user = null;
    this.activeTab = 'files';
    this.settingsSection = 'home';
    this.settingsTargetSection = null;
    this.currentMount = 'root';
    this.currentPath = '';
    this.entries = [];
    this.activeDocument = null;
    this.activeImage = null;
    this.activePopover = 'none';
    this.mediaPlaying = false;
    this.bottomBarActive = false;
    this.taskSheetOpen = false;
    this.loginPreviewActive = false;
    this.welcomeNoticeOpen = false;
    this.welcomeNoticeShownFor = '';
    this.dismissedJobIds = new Set();
    this.backHandler = null;
    this.suppressNextNavAnimUntil = 0;
    this.clearExitConfirm();
    this.disarmCloseWatcher();
    for (const fn of this.sessionResetHooks) {
      try {
        fn();
      } catch {}
    }
    this.clearAllPageCaches();
    clearAllThumbCache();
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
      let sec = 'home';
      if (route.includes('/')) {
        try {
          sec = decodeURIComponent(route.slice('settings/'.length));
        } catch {
          sec = 'home';
        }
      }
      this.settingsSection = sec || 'home';
      this.settingsTargetSection = sec && sec !== 'home' ? sec : null;
      return true;
    }
    if (route === 'files' || route === '') {
      const qs = new URLSearchParams(rawQuery);
      const mount = qs.get('mount');
      const path = qs.get('path');
      this.activeTab = 'files';
      this.currentMount = mount || 'root';
      this.currentPath = path ? path.replace(/^\/+|\/+$/g, '') : '';
      return Boolean(mount || path);
    }
    return false;
  }

  private navLayerSeq = 0;
  suppressNextNavAnimUntil = 0;

  setCloseRequestHandler(fn: (() => void) | null) {
    this.closeRequestHandler = fn;
    if (!fn) this.disarmCloseWatcher();
  }

  ensureCloseWatcher() {
    if (!this.user || this.exitConfirmActive || !isAndroidCloseWatcherSupported() || this.closeWatcher) return;
    const Ctor = getCloseWatcherCtor();
    if (!Ctor) return;
    try {
      const watcher = new Ctor();
      this.closeWatcher = watcher;
      watcher.onclose = () => {
        if (this.closeWatcher === watcher) {
          this.closeWatcher = null;
        }
        this.closeRequestHandler?.();
      };
    } catch {
      this.closeWatcher = null;
    }
  }

  disarmCloseWatcher() {
    const w = this.closeWatcher;
    this.closeWatcher = null;
    if (w) {
      try {
        w.destroy();
      } catch {}
    }
  }

  openExitConfirm(promptText: string, rearmAfterExpire: boolean) {
    this.backPrompt = promptText;
    this.exitConfirmActive = true;
    if (this.exitPromptTimer) clearTimeout(this.exitPromptTimer);
    this.exitPromptTimer = setTimeout(() => {
      this.exitPromptTimer = null;
      this.backPrompt = '';
      this.exitConfirmActive = false;
      if (rearmAfterExpire) {
        this.ensureCloseWatcher();
      }
    }, 2200);
  }

  clearExitConfirm() {
    if (this.exitPromptTimer) {
      clearTimeout(this.exitPromptTimer);
      this.exitPromptTimer = null;
    }
    this.backPrompt = '';
    this.exitConfirmActive = false;
  }

  /** 安卓支持 CloseWatcher 时改用单哨兵拦截系统返回以避免整页翻页动画；iOS、PC 与旧版安卓继续使用历史栈 */
  pushNavLayer(tag = 'layer') {
    if (!this.user || typeof window === 'undefined') return;
    if (this.exitConfirmActive) {
      this.clearExitConfirm();
    }
    if (isAndroidCloseWatcherSupported()) {
      this.ensureCloseWatcher();
      return;
    }
    try {
      this.navLayerSeq += 1;
      window.history.pushState({ kfsLayer: true, tag, seq: this.navLayerSeq }, '');
    } catch {}
  }
}
export const appStore = new AppStore();
