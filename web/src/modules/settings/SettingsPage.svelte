<script lang="ts">
  import { onDestroy, onMount, untrack } from 'svelte';
  import { api, notifyUnauthorized } from '../../shared/api/client';
  import { appStore, BUILTIN_WEB_ICONS, DEFAULT_UI, THEME_PRESETS, getEffectiveSiteIcon, normalizeLoginStyle, type LoginStyleId, type UiConfig } from '../../shared/stores/app.svelte';
  import Login from '../auth/Login.svelte';
  import { copyText } from '../../shared/utils/clipboard';
  import { formatDateTimeMinute } from '../../shared/utils/format';
  import { backdropClose } from '../../shared/actions/backdrop';
  import { portal } from '../../shared/actions/portal';
  import { clearAllThumbCache } from '../../shared/actions/thumb';
  import FileIcon from '../../shared/components/FileIcon.svelte';
  import UserAvatar from '../../shared/components/UserAvatar.svelte';
  import ActivitySpinner from '../../shared/components/ActivitySpinner.svelte';

  type SubPage = 'directory' | 'webdav' | 'shares' | 'account' | 'downloaders' | 'ui' | 'about';

  const VALID_SUB_PAGES: SubPage[] = ['directory', 'webdav', 'shares', 'account', 'downloaders', 'ui', 'about'];
  const isAdmin = $derived(appStore.user?.role === 'admin');
  let activeSection = $state<SubPage>(
    appStore.settingsTargetSection && VALID_SUB_PAGES.includes(appStore.settingsTargetSection as SubPage)
      ? (appStore.settingsTargetSection as SubPage)
      : (appStore.user?.role === 'admin' ? 'directory' : 'shares')
  );
  let pendingScrollTarget = $state<SubPage | null>(
    appStore.settingsTargetSection && VALID_SUB_PAGES.includes(appStore.settingsTargetSection as SubPage)
      ? (appStore.settingsTargetSection as SubPage)
      : null
  );
  let loginPreviewOpen = $state(false);
  $effect(() => {
    appStore.loginPreviewActive = loginPreviewOpen;
  });
  type SubPanelState =
    | { kind: 'webdav_config' }
    | { kind: 'shares_manage' }
    | { kind: 'account_self' }
    | { kind: 'account_users' }
    | { kind: 'account_create' }
    | { kind: 'account_member'; userId: number }
    | { kind: 'downloader_detail'; engine: 'qb' | 'aria2' | 'transmission' | 'xunlei' }
    | { kind: 'ui_login' }
    | { kind: 'ui_colors' }
    | { kind: 'ui_icons' }
    | { kind: 'ui_brand' }
    | { kind: 'about_oss' }
    | { kind: 'about_disclaimer' }
    | null;
  let activeSubPanel = $state<SubPanelState>(null);
  let prevSubPanelKind: string | null = null;
  let subPanelSwitched = $state(false);
  $effect(() => {
    const nextKind = activeSubPanel?.kind ?? null;
    if (!prevSubPanelKind && nextKind) {
      appStore.pushNavLayer(`settings:${nextKind}`);
    }
    subPanelSwitched = Boolean(prevSubPanelKind && nextKind && prevSubPanelKind !== nextKind);
    prevSubPanelKind = nextKind;
  });
  let shareExpiryOpenToken = $state<string | null>(null);
  let shareSearchQuery = $state('');
  let mobileNavEl = $state<HTMLElement | null>(null);
  let scrollEl = $state<HTMLElement | null>(null);
  let isScrolled = $state(false);
  let scrollInnerEl = $state<HTMLElement | null>(null);
  let scrollSpyLockUntil = 0;

  $effect(() => {
    const target = appStore.settingsTargetSection;
    if (target && VALID_SUB_PAGES.includes(target as SubPage)) {
      activeSection = target as SubPage;
      pendingScrollTarget = target as SubPage;
      appStore.settingsTargetSection = null;
      if (!loading) {
        requestAnimationFrame(() => scrollToSection(target as SubPage));
      }
    }
  });
  $effect(() => {
    appStore.settingsSection = activeSection;
  });
  $effect(() => {
    // 移动端横向导航胶囊随滚动高亮自动居中对齐（使用容器内水平 scrollTo，绝不打断主页面纵向惯性滚动）
    const cur = activeSection;
    if (mobileNavEl && typeof document !== 'undefined') {
      const btn = mobileNavEl.querySelector<HTMLElement>(`[data-nav-key="${cur}"]`);
      if (btn) {
        const targetLeft = Math.max(0, btn.offsetLeft - (mobileNavEl.clientWidth - btn.offsetWidth) / 2);
        mobileNavEl.scrollTo({ left: targetLeft, behavior: 'smooth' });
      }
    }
  });

  let settingsDestroyed = false;
  let loading = $state(true);
  let banner = $state<{ text: string; kind: 'ok' | 'err' } | null>(null);
  let appVersion = $state(__KORAFS_VERSION__);

  // 界面语言、图案背景、自定义壁纸、图标主题与站点图标
  let uiDraft = $state<UiConfig>({ ...DEFAULT_UI });
  let savingUi = $state(false);
  let uploadingBg = $state(false);
  let bgUploadPct = $state(0);
  let bgUploadPhase = $state<'compressing' | 'uploading'>('uploading');
  let uploadingIcon = $state(false);
  let iconUploadPct = $state(0);
  let iconUploadPhase = $state<'compressing' | 'uploading'>('uploading');
  let bgFileInput = $state<HTMLInputElement>();
  let iconFileInput = $state<HTMLInputElement>();

  const LANG_OPTIONS = [
    { id: 'zh-cn', label: '简体中文' },
    { id: 'zh-tw', label: '繁體中文' },
    { id: 'en', label: 'English' },
  ];

  const PATTERN_PRESETS = $derived([
    { id: '', label: appStore.lang === 'en' ? 'Solid Canvas' : appStore.lang === 'zh-tw' ? '純色畫布' : '纯色画布' },
    { id: 'dots', label: appStore.lang === 'en' ? 'Micro Dots' : appStore.lang === 'zh-tw' ? '極細微點' : '极细微点' },
    { id: 'grid', label: appStore.lang === 'en' ? 'Fine Grid' : appStore.lang === 'zh-tw' ? '建築網格' : '建筑网格' },
    { id: 'custom', label: appStore.lang === 'en' ? 'Custom Wallpaper' : appStore.lang === 'zh-tw' ? '自訂桌布' : '自定义壁纸' },
  ]);

  const ICON_PACK_OPTIONS = $derived([
    { id: 'folded', label: appStore.lang === 'en' ? 'Folded Paper' : appStore.lang === 'zh-tw' ? '折角質感' : '折角质感' },
    { id: 'vivid', label: appStore.lang === 'en' ? 'Vivid Solid' : appStore.lang === 'zh-tw' ? '靈動實色' : '灵动实色' },
    { id: 'minimal', label: appStore.lang === 'en' ? 'Minimal Line' : appStore.lang === 'zh-tw' ? '極簡線性' : '极简线性' },
    { id: 'pastel', label: appStore.lang === 'en' ? 'Soft Pastel' : appStore.lang === 'zh-tw' ? '輕透柔彩' : '轻透柔彩' },
  ]);

  const LOGIN_STYLE_OPTIONS = $derived<Array<{ id: LoginStyleId; label: string; desc: string }>>([
    { id: 'focused', label: appStore.lang === 'en' ? 'Focused Card' : appStore.lang === 'zh-tw' ? '精密居中' : '精密居中', desc: appStore.lang === 'en' ? 'Clean 1px hairline card' : appStore.lang === 'zh-tw' ? '1px 精密描邊居中卡片' : '1px 精密描边居中卡片' },
    { id: 'split', label: appStore.lang === 'en' ? 'Split Workspace' : appStore.lang === 'zh-tw' ? '雙欄工作台' : '双栏工作台', desc: appStore.lang === 'en' ? 'Two-column brand & form' : appStore.lang === 'zh-tw' ? '左品牌右表單雙欄構圖' : '左品牌右表单双栏构图' },
    { id: 'elevated', label: appStore.lang === 'en' ? 'Elevated Sheet' : appStore.lang === 'zh-tw' ? '極簡卡片' : '极简卡片', desc: appStore.lang === 'en' ? 'Centered soft elevation' : appStore.lang === 'zh-tw' ? '居中輕浮雕留白卡片' : '居中轻浮雕留白卡片' },
    { id: 'clock', label: appStore.lang === 'en' ? 'Studio Clock' : appStore.lang === 'zh-tw' ? '極簡時鐘' : '极简时钟', desc: appStore.lang === 'en' ? 'Monospace clock & form' : appStore.lang === 'zh-tw' ? '等寬大時鐘雙欄佈局' : '等宽大时钟双栏布局' },
    { id: 'minimal', label: appStore.lang === 'en' ? 'Borderless' : appStore.lang === 'zh-tw' ? '無框留白' : '无框留白', desc: appStore.lang === 'en' ? 'Pure typography on canvas' : appStore.lang === 'zh-tw' ? '純畫布零卡片極簡構圖' : '纯画布零卡片极简构图' },
  ]);

  const THEME_BG_PREVIEWS: Record<string, string> = {
    carbon_dark: 'radial-gradient(circle at 20% 20%, rgba(59,130,246,0.45), transparent 65%), radial-gradient(circle at 85% 85%, rgba(99,102,241,0.35), transparent 65%), #09090b',
    porcelain_light: 'radial-gradient(circle at 20% 20%, rgba(59,130,246,0.32), transparent 65%), radial-gradient(circle at 85% 85%, rgba(139,92,246,0.22), transparent 65%), #f5f7fb',
    obsidian_ember: 'radial-gradient(circle at 20% 20%, rgba(229,107,36,0.48), transparent 65%), radial-gradient(circle at 85% 85%, rgba(194,65,12,0.35), transparent 65%), #0c0c0e',
    slate_mist: 'radial-gradient(circle at 20% 20%, rgba(15,118,110,0.34), transparent 65%), radial-gradient(circle at 85% 85%, rgba(45,212,191,0.26), transparent 65%), #edf2f6',
    graphite_indigo: 'radial-gradient(circle at 20% 20%, rgba(94,106,210,0.50), transparent 65%), radial-gradient(circle at 85% 85%, rgba(129,140,248,0.34), transparent 65%), #0b0d12',
    warm_linen: 'radial-gradient(circle at 20% 20%, rgba(180,83,9,0.28), transparent 65%), radial-gradient(circle at 85% 85%, rgba(245,158,11,0.24), transparent 65%), #f5f1e8',
  };

  const THEME_SURFACE_PREVIEWS: Record<string, string> = {
    carbon_dark: 'background: rgba(19,19,22,0.68); -webkit-backdrop-filter: blur(8px); backdrop-filter: blur(8px); border-radius: 7px; border: 1px solid rgba(255,255,255,0.14);',
    porcelain_light: 'background: rgba(255,255,255,0.72); -webkit-backdrop-filter: blur(8px); backdrop-filter: blur(8px); border-radius: 7px; border: 1px solid rgba(15,23,42,0.10);',
    obsidian_ember: 'background: rgba(22,22,26,0.68); -webkit-backdrop-filter: blur(8px); backdrop-filter: blur(8px); border-radius: 7px; border: 1px solid rgba(255,255,255,0.14);',
    slate_mist: 'background: rgba(255,255,255,0.72); -webkit-backdrop-filter: blur(8px); backdrop-filter: blur(8px); border-radius: 7px; border: 1px solid rgba(15,23,42,0.10);',
    graphite_indigo: 'background: rgba(20,24,33,0.68); -webkit-backdrop-filter: blur(8px); backdrop-filter: blur(8px); border-radius: 7px; border: 1px solid rgba(255,255,255,0.14);',
    warm_linen: 'background: rgba(253,252,249,0.74); -webkit-backdrop-filter: blur(8px); backdrop-filter: blur(8px); border-radius: 7px; border: 1px solid rgba(41,37,36,0.12);',
  };

  const ACCENT_PRESETS = $derived([
    { name: appStore.t('settings.accentSky'), hex: '#0a84ff' },
    { name: appStore.t('settings.accentIndigo'), hex: '#5e5ce6' },
    { name: appStore.t('settings.accentNebula'), hex: '#bf5af2' },
    { name: appStore.t('settings.accentRose'), hex: '#ff375f' },
    { name: appStore.t('settings.accentAmber'), hex: '#ff9f0a' },
    { name: appStore.t('settings.accentEmerald'), hex: '#30d158' },
    { name: appStore.t('settings.accentGlacier'), hex: '#32ade6' },
  ]);

  const BG_PRESETS = $derived([
    { label: appStore.lang === 'en' ? 'Default' : appStore.lang === 'zh-tw' ? '預設暗黑' : '默认暗黑', hex: '' },
    { label: appStore.lang === 'en' ? 'OLED Black' : appStore.lang === 'zh-tw' ? 'OLED 純黑' : 'OLED 纯黑', hex: '#000000' },
    { label: appStore.lang === 'en' ? 'Deep Navy' : appStore.lang === 'zh-tw' ? '深空夜藍' : '深空夜蓝', hex: '#09111e' },
    { label: appStore.lang === 'en' ? 'Graphite' : appStore.lang === 'zh-tw' ? '石墨深灰' : '石墨深灰', hex: '#111317' },
    { label: appStore.lang === 'en' ? 'Mist Gray' : appStore.lang === 'zh-tw' ? '柔霧淺灰' : '柔雾浅灰', hex: '#f2f2f7' },
    { label: appStore.lang === 'en' ? 'Warm Paper' : appStore.lang === 'zh-tw' ? '暖白宣紙' : '暖白宣纸', hex: '#f6f3ec' },
  ]);

  const SURFACE_PRESETS = $derived([
    { label: appStore.lang === 'en' ? 'Auto' : appStore.lang === 'zh-tw' ? '自動適配' : '自动适配', hex: '' },
    { label: appStore.lang === 'en' ? 'Charcoal' : appStore.lang === 'zh-tw' ? '深炭卡片' : '深炭卡片', hex: '#161618' },
    { label: appStore.lang === 'en' ? 'Night Blue' : appStore.lang === 'zh-tw' ? '夜藍卡片' : '夜蓝卡片', hex: '#121c2e' },
    { label: appStore.lang === 'en' ? 'Pure White' : appStore.lang === 'zh-tw' ? '純淨白卡' : '纯净白卡', hex: '#ffffff' },
    { label: appStore.lang === 'en' ? 'Warm Ivory' : appStore.lang === 'zh-tw' ? '象牙暖卡' : '象牙暖卡', hex: '#fffdf8' },
  ]);

  // 存储目录（彻底移除外链/投屏访问基址）
  let rootDir = $state(appStore.rootDirCache);

  // 可视化宿主机目录选择器（供存储目录、WebDAV 目录、子账号目录共用）
  let hostDirPicker = $state<{
    current: string;
    parent: string;
    dirs: Array<{ name: string; path: string }>;
    loading: boolean;
    onPick: (picked: string) => void;
  } | null>(null);

  let hostDirSeq = 0;

  async function openHostDirPicker(initialPath: string, onPick: (picked: string) => void) {
    appStore.pushNavLayer('host-dir-picker');
    hostDirPicker = { current: initialPath || rootDir || '/', parent: '', dirs: [], loading: true, onPick };
    await browseHostDir(initialPath || rootDir || '');
  }

  async function browseHostDir(targetPath: string) {
    if (!hostDirPicker) return;
    const seq = ++hostDirSeq;
    hostDirPicker.loading = true;
    try {
      const res = await api<{ current: string; parent: string; dirs: Array<{ name: string; path: string }> }>(
        `/settings/dirs?path=${encodeURIComponent(targetPath)}`
      );
      if (settingsDestroyed || seq !== hostDirSeq || !hostDirPicker) return;
      hostDirPicker.current = res.current;
      hostDirPicker.parent = res.parent;
      hostDirPicker.dirs = res.dirs || [];
    } catch (e: unknown) {
      if (!settingsDestroyed && seq === hostDirSeq) showBanner(appStore.err(e), 'err');
    } finally {
      if (!settingsDestroyed && seq === hostDirSeq && hostDirPicker) hostDirPicker.loading = false;
    }
  }

  // 内置 WebDAV 状态与显式连接信息
  let davEnabled = $state(false);
  let davPort = $state(4918);
  let davRootDir = $state('');
  let davReadonly = $state(false);
  let davUsername = $state('webdav');
  let davPassword = $state('');
  let davHasPassword = $state(false);
  let davUrl = $state('');
  let davStatus = $state<{ enabled: boolean; running: boolean; port: number; message: string }>({
    enabled: false,
    running: false,
    port: 4918,
    message: appStore.t('settings.disabled'),
  });
  let savingDav = $state(false);

  // 分享管理（所有账号均可见但严格隔离本人创建的分享）
  interface ManagedShare {
    created_by_username?: string;
    token: string;
    mount?: string;
    filename?: string;
    rel_path?: string;
    name?: string;
    path?: string;
    is_dir: boolean;
    expires_at: number | null;
    download_count?: number;
    downloads?: number;
    direct_url: string;
  }
  let myShares = $state<ManagedShare[]>([]);
  let selectedShareTokens = $state<Set<string>>(new Set());
  let batchCancellingShares = $state(false);

  let sharesLoading = $state(false);
  let customShareDaysMap = $state<Record<string, number>>({});

  // 当前账号设置
  let currentPassword = $state('');
  let newUsername = $state('');
  let newPassword = $state('');
  let confirmPassword = $state('');
  let savingAccount = $state(false);

  // 管理员多账号权限管理
  interface ManagedUser {
    id: number;
    username: string;
    role: string;
    root_dir: string;
    readonly: boolean;
    allow_hidden: boolean;
    editRootDir: string;
    editReadonly: boolean;
    editAllowHidden: boolean;
    editPassword: string;
    saving: boolean;
  }
  let managedUsers = $state<ManagedUser[]>([]);
  let createUsername = $state('');
  let createPassword = $state('');
  let createRole = $state<'user' | 'admin'>('user');
  let createRootDir = $state('');
  let createReadonly = $state(true);
  let createAllowHidden = $state(false);
  let creatingUser = $state(false);

  // 下载器设置（四引擎：qBittorrent / aria2 / Transmission / 迅雷）
  interface DownloaderRuntimeStatus {
    engine: string;
    enabled: boolean;
    installed: boolean;
    install_method?: string;
    binary_path?: string | null;
    running: boolean;
    connected: boolean;
    version?: string | null;
    installed_version?: string | null;
    latest_version?: string | null;
    has_update?: boolean;
    save_path: string;
    auto_trackers: boolean;
    loopback_only: boolean;
    dual_stack: boolean;
    note: string;
  }
  interface XunleiAuthStatus {
    reachable: boolean;
    logged_in: boolean;
    account?: string | null;
    avatar?: string | null;
    vip_label?: string | null;
    daily_limit?: string | null;
    message: string;
    ui_proxy_path: string;
  }

  let qbEnabled = $state(false);
  let qbUrl = $state('http://127.0.0.1:8080');
  let qbUsername = $state('admin');
  let qbPassword = $state('');
  let qbHasPassword = $state(false);
  let qbSavePath = $state('');

  let aria2Enabled = $state(false);
  let aria2RpcUrl = $state('http://127.0.0.1:6060/jsonrpc');
  let aria2Secret = $state('');
  let aria2HasSecret = $state(false);
  let aria2SavePath = $state('');

  let trEnabled = $state(false);
  let trRpcUrl = $state('http://127.0.0.1:9090/transmission/rpc');
  let trUsername = $state('');
  let trPassword = $state('');
  let trHasPassword = $state(false);
  let trSavePath = $state('');

  let xlEnabled = $state(false);
  let xlUrl = $state('http://127.0.0.1:7070');
  let xlSavePath = $state('');

  // 版本检查、直接更新与勾选安装三态（idle -> installing -> installed(2s) -> idle(已启用)）
  interface DownloaderVersionInfo {
    engine: string;
    installed_version?: string | null;
    latest_version?: string | null;
    has_update: boolean;
    release_url: string;
  }
  let dlVersions = $state<Record<string, DownloaderVersionInfo>>({});
  const dlUpdatableCount = $derived(
    (['qb', 'aria2', 'transmission', 'xunlei'] as const).filter((k) => Boolean(dlStatuses[k]?.installed && dlVersions[k]?.has_update)).length
  );
  let checkingDlVersions = $state(false);
  let updatingDlEngine = $state<string | null>(null);
  let uninstallingDlEngine = $state<string | null>(null);
  interface DownloaderActionConfirm {
    kind: 'install' | 'update' | 'uninstall' | 'save-install' | 'xunlei-logout';
    engine?: string;
    title: string;
    desc: string;
    confirmText: string;
    danger?: boolean;
  }
  let dlActionConfirm = $state<DownloaderActionConfirm | null>(null);
  let dlInstallStage = $state<Record<string, 'idle' | 'installing' | 'installed' | 'starting' | 'started' | 'updating' | 'updated'>>({});
  const dlStageTimers: Record<string, any> = {};

  let dlStatuses = $state<Record<string, DownloaderRuntimeStatus>>(appStore.dlStatusesCache ?? {});
  const qbSt = $derived(dlStatuses['qb']);
  const a2St = $derived(dlStatuses['aria2']);
  const trSt = $derived(dlStatuses['transmission']);
  const xlSt = $derived(dlStatuses['xunlei']);
  let dlEngineLoading = $state<Record<string, boolean>>({ qb: false, aria2: false, transmission: false, xunlei: false });
  const loadingDlStatuses = $derived(Object.values(dlEngineLoading).some(Boolean));
  let xunleiAuth = $state<XunleiAuthStatus | null>(appStore.xunleiAuthCache ?? null);
  let xunleiAuthLoaded = $state(Boolean(appStore.xunleiAuthCache));
  let loadingXunleiAuth = $state(false);
  let loggingOutXunlei = $state(false);
  let showXunleiLoginModal = $state(false);
  let xunleiIframeKey = $state(0);
  let dlStatusesLoaded = false;
  let xunleiAuthSynced = false;
  let webdavLoaded = false;
  let usersLoaded = false;
  let sharesLoaded = false;

  $effect(() => {
    const sec = activeSection;
    if (sec !== 'downloaders') {
      xunleiAuthSynced = false;
    } else if (isAdmin && (xlEnabled || dlStatuses.xunlei?.enabled) && !xunleiAuthSynced) {
      xunleiAuthSynced = true;
      untrack(() => {
        if (!loadingXunleiAuth) void loadXunleiAuthStatus();
      });
    }
    if (sec === 'downloaders' && isAdmin && !dlStatusesLoaded) {
      dlStatusesLoaded = true;
      untrack(() => {
        if (!loadingDlStatuses) void loadDownloaderStatuses();
      });
    } else if (sec === 'webdav' && !webdavLoaded) {
      webdavLoaded = true;
      untrack(() => { void loadWebDav(); });
    } else if (sec === 'account' && isAdmin && !usersLoaded) {
      usersLoaded = true;
      untrack(() => { void loadManagedUsers(); });
    } else if (sec === 'shares' && !sharesLoaded) {
      sharesLoaded = true;
      untrack(() => { void loadMyShares(); });
    }
  });

  // 仅在扫码登录弹窗打开期间监听扫码成功事件并每 3 秒探测登录态，登录成功即自动关闭并拉取头像与用户名；关闭弹窗即彻底停止轮询
  $effect(() => {
    if (!showXunleiLoginModal || !isAdmin) return;
    const onMsg = (ev: MessageEvent) => {
      if (ev.origin !== window.location.origin) return;
      if (ev.data && ev.data.type === 'korafs-xunlei-logged-in') {
        void loadXunleiAuthStatus(true);
      }
    };
    window.addEventListener('message', onMsg);
    const iv = setInterval(() => {
      if (!document.hidden && !loadingXunleiAuth) {
        void loadXunleiAuthStatus(true);
      }
    }, 3000);
    return () => {
      window.removeEventListener('message', onMsg);
      clearInterval(iv);
    };
  });

  let savingDl = $state(false);
  let testingDl = $state(false);
  let testResult = $state<{
    qbittorrent?: { ok: boolean; message: string } | null;
    aria2?: { ok: boolean; message: string } | null;
    transmission?: { ok: boolean; message: string } | null;
    xunlei?: { ok: boolean; message: string } | null;
  } | null>(null);

  // 关于页面检查更新与致谢列表
  let checkingUpdate = $state(false);
  let updatingApp = $state(false);
  let updateStatusText = $state('');
  let updateError = $state('');
  let updateInfo = $state<{
    current_version: string;
    latest_version: string;
    has_update: boolean;
    can_self_update?: boolean;
    release_url: string;
    notes: string;
    published_at: string;
  } | null>(null);

  const ossProjects = $derived([
    { name: 'Rust / Tokio / Axum / Socket2', license: 'MIT / Apache-2.0', role: appStore.lang === 'en' ? 'Backend server & routing' : appStore.lang === 'zh-tw' ? '後端服務與路由' : '后端服务与路由' },
    { name: 'SQLx / SQLite WAL + FTS5', license: 'MIT', role: appStore.lang === 'en' ? 'Concurrent metadata store & full-text search' : appStore.lang === 'zh-tw' ? '高並行本地中繼資料儲存與全文索引' : '高并发本地元数据存储与毫秒级全文索引' },
    { name: 'Svelte 5 / Vite / Tailwind CSS', license: 'MIT', role: appStore.lang === 'en' ? 'Responsive cross-device UI framework' : appStore.lang === 'zh-tw' ? '響應式跨終端介面框架' : '响应式跨终端界面框架' },
    { name: 'hls.js', license: 'Apache-2.0', role: appStore.lang === 'en' ? 'Adaptive streaming & real-time playback stats' : appStore.lang === 'zh-tw' ? '全格式串流媒體與即時統計面板' : '全格式流媒体与实时统计面板' },
    { name: 'read-excel-file / JSZip', license: 'MIT', role: appStore.lang === 'en' ? 'In-browser Word / Excel / PPT preview & editing' : appStore.lang === 'zh-tw' ? '瀏覽器端安全零依賴 Word / Excel / PPT 預覽與編輯' : '浏览器端安全零依赖 Word / Excel / PPT 预览与编辑' },
    { name: 'FFmpeg (NVENC/QSV/VAAPI/RKMPP)', license: 'LGPL / GPL', role: appStore.lang === 'en' ? 'Hardware-accelerated transcoding & thumbnails' : appStore.lang === 'zh-tw' ? '宿主持硬體加速轉碼、抽軌與縮圖' : '宿主机硬件加速转码、抽轨与缩略图' },
    { name: '7-Zip', license: 'LGPL', role: appStore.lang === 'en' ? 'Multi-core streaming archives & preview' : appStore.lang === 'zh-tw' ? '多核串流壓縮、加密校驗與零落盤預覽' : '多核流式压缩、加密校验与零落盘预览' },
    { name: appStore.lang === 'en' ? 'qBittorrent / aria2 / Transmission / Xunlei' : 'qBittorrent / aria2 / Transmission / 迅雷', license: 'GPL-2.0 / MIT', role: appStore.lang === 'en' ? 'Offline download engines' : appStore.lang === 'zh-tw' ? '離線下載引擎' : '离线下载引擎' },
  ]);

  // 关于标题严格仅显示“关于” / “About”，不附带站点名或其他文字
  const aboutLabel = $derived(appStore.lang === 'en' ? 'About' : appStore.lang === 'zh-tw' ? '關於' : '关于');
  const pageTitle = $derived(appStore.t('nav.settings'));



  let bannerTimer: any = null;

  function showBanner(text: string, kind: 'ok' | 'err' = 'ok') {
    banner = { text, kind };
    clearTimeout(bannerTimer);
    if (kind === 'ok') {
      bannerTimer = setTimeout(() => (banner = null), 3500);
    }
  }

  async function copyAndToast(val: string) {
    const ok = await copyText(val);
    showBanner(ok ? appStore.t('common.copied') : appStore.t('common.copyFailed'), ok ? 'ok' : 'err');
  }

  function handleBack() {
    banner = null;
    if (testResult) {
      testResult = null;
      return;
    }
    if (loginPreviewOpen) {
      loginPreviewOpen = false;
      return;
    }
    if (dlActionConfirm) {
      dlActionConfirm = null;
      return;
    }
    if (showXunleiLoginModal) {
      showXunleiLoginModal = false;
      return;
    }
    if (hostDirPicker) {
      hostDirPicker = null;
      return;
    }
    if (activeSubPanel) {
      activeSubPanel = null;
      return;
    }
    appStore.activeTab = 'files';
  }

  function previewUi() {
    appStore.applyUi(uiDraft);
  }

  function resetUiColors() {
    uiDraft.accent_color = DEFAULT_UI.accent_color;
    uiDraft.bg_color = '';
    uiDraft.surface_color = '';
    uiDraft.bg_pattern = '';
    uiDraft.glass_opacity = DEFAULT_UI.glass_opacity;
    previewUi();
  }

  function applyThemePreset(presetId: string) {
    const found = THEME_PRESETS.find((t) => t.id === presetId);
    if (!found) return;

    uiDraft = { ...uiDraft, ...found.config, bg_custom: '' };
    previewUi();
  }

  async function saveUiSettings() {
    savingUi = true;
    try {
      await api('/settings', {
        method: 'PUT',
        body: JSON.stringify({ ui: uiDraft }),
      });
      appStore.applyUi(uiDraft, { saveCache: true });
      appStore.settingsCache = null;
      savedUi = { ...uiDraft };
      savedUiJson = JSON.stringify(uiDraft);
      showBanner(appStore.t('settings.uiSaved'));
    } catch (err: unknown) {
      showBanner(appStore.err(err), 'err');
    } finally {
      savingUi = false;
    }
  }

  async function decodeImageToCanvas(file: File, maxEdge: number): Promise<HTMLCanvasElement | null> {
    let source: CanvasImageSource | null = null;
    let srcW = 0;
    let srcH = 0;
    let cleanup = () => {};
    try {
      if (typeof createImageBitmap === 'function') {
        try {
          const bmp = await createImageBitmap(file);
          source = bmp;
          srcW = bmp.width;
          srcH = bmp.height;
          cleanup = () => bmp.close();
        } catch {}
      }
      if (!source) {
        const objUrl = URL.createObjectURL(file);
        try {
          const img = await new Promise<HTMLImageElement>((resolve, reject) => {
            const el = new Image();
            el.onload = () => resolve(el);
            el.onerror = () => reject(new Error('decode failed'));
            el.src = objUrl;
          });
          source = img;
          srcW = img.naturalWidth || img.width;
          srcH = img.naturalHeight || img.height;
          cleanup = () => URL.revokeObjectURL(objUrl);
        } catch {
          URL.revokeObjectURL(objUrl);
          return null;
        }
      }
      if (!source || srcW <= 0 || srcH <= 0) {
        cleanup();
        return null;
      }
      const scale = Math.min(1, maxEdge / Math.max(srcW, srcH));
      const w = Math.max(1, Math.round(srcW * scale));
      const h = Math.max(1, Math.round(srcH * scale));
      const canvas = document.createElement('canvas');
      canvas.width = w;
      canvas.height = h;
      const ctx = canvas.getContext('2d');
      if (!ctx) {
        cleanup();
        return null;
      }
      ctx.drawImage(source, 0, 0, w, h);
      cleanup();
      return canvas;
    } catch {
      cleanup();
      return null;
    }
  }

  function canvasToBlob(canvas: HTMLCanvasElement, type: string, quality?: number): Promise<Blob | null> {
    return new Promise((resolve) => {
      try {
        canvas.toBlob((b) => resolve(b && b.size > 0 ? b : null), type, quality);
      } catch {
        resolve(null);
      }
    });
  }

  async function optimizeBgImage(file: File): Promise<{ blob: Blob; contentType: string }> {
    const mime = (file.type || '').toLowerCase();
    const nameLower = (file.name || '').toLowerCase();
    const isSvg = mime === 'image/svg+xml' || nameLower.endsWith('.svg');
    const isDirectSafe =
      !isSvg &&
      (mime === 'image/gif' ||
        ((mime === 'image/png' || mime === 'image/jpeg' || mime === 'image/webp') && file.size <= 450 * 1024));
    if (isDirectSafe) {
      return { blob: file, contentType: file.type || 'application/octet-stream' };
    }
    const canvas = await decodeImageToCanvas(file, 2560);
    if (canvas) {
      let out = await canvasToBlob(canvas, 'image/webp', 0.86);
      if (out && out.size > 2.4 * 1024 * 1024) {
        const smaller = await canvasToBlob(canvas, 'image/webp', 0.76);
        if (smaller) out = smaller;
      }
      if (out && out.type === 'image/webp') {
        return { blob: out, contentType: 'image/webp' };
      }
      const jpg = await canvasToBlob(canvas, 'image/jpeg', 0.86);
      if (jpg) {
        return { blob: jpg, contentType: 'image/jpeg' };
      }
    }
    if (isSvg) {
      throw new Error(appStore.lang === 'en' ? 'SVG conversion failed; please upload PNG/WebP/JPG.' : appStore.lang === 'zh-tw' ? 'SVG 圖片轉換失敗，請改用 PNG/WebP/JPG' : 'SVG 图片转换失败，请改用 PNG/WebP/JPG');
    }
    return { blob: file, contentType: file.type || 'application/octet-stream' };
  }

  async function optimizeIconImage(file: File): Promise<{ blob: Blob; contentType: string }> {
    const mime = (file.type || '').toLowerCase();
    const nameLower = (file.name || '').toLowerCase();
    const isSvg = mime === 'image/svg+xml' || nameLower.endsWith('.svg');
    const isDirectSafe =
      !isSvg &&
      (mime === 'image/x-icon' ||
        mime === 'image/vnd.microsoft.icon' ||
        mime === 'image/gif' ||
        nameLower.endsWith('.ico') ||
        ((mime === 'image/png' || mime === 'image/webp' || mime === 'image/jpeg') && file.size <= 350 * 1024));
    if (isDirectSafe) {
      return { blob: file, contentType: file.type || 'application/octet-stream' };
    }
    const canvas = await decodeImageToCanvas(file, 512);
    if (canvas) {
      const webp = await canvasToBlob(canvas, 'image/webp', 0.9);
      if (webp && webp.type === 'image/webp' && webp.size <= 1024 * 1024) {
        return { blob: webp, contentType: 'image/webp' };
      }
      const png = await canvasToBlob(canvas, 'image/png');
      if (png) {
        return { blob: png, contentType: 'image/png' };
      }
    }
    if (isSvg) {
      throw new Error(appStore.lang === 'en' ? 'SVG conversion failed; please upload PNG/WebP/ICO.' : appStore.lang === 'zh-tw' ? 'SVG 圖片轉換失敗，請改用 PNG/WebP/ICO' : 'SVG 图片转换失败，请改用 PNG/WebP/ICO');
    }
    return { blob: file, contentType: file.type || 'application/octet-stream' };
  }

  function uploadBinaryOnce(
    url: string,
    body: ArrayBuffer,
    contentType: string,
    onProgress: (pct: number) => void
  ): Promise<any> {
    return new Promise((resolve, reject) => {
      const xhr = new XMLHttpRequest();
      xhr.open('POST', url, true);
      xhr.withCredentials = true;
      xhr.timeout = 45_000;
      xhr.setRequestHeader('Content-Type', contentType);
      xhr.upload.onprogress = (ev) => {
        if (ev.lengthComputable && ev.total > 0) {
          onProgress(Math.min(99, Math.round((ev.loaded / ev.total) * 100)));
        }
      };
      xhr.onload = () => {
        let data: any = {};
        try {
          data = JSON.parse(xhr.responseText || '{}');
        } catch {}
        if (xhr.status >= 200 && xhr.status < 300) {
          onProgress(100);
          resolve(data);
        } else if (xhr.status === 401) {
          notifyUnauthorized();
          reject(new Error(data.error || data.message || 'Unauthorized'));
        } else if (xhr.status === 413) {
          reject(new Error(appStore.lang === 'en' ? 'Image is too large for the server or proxy limit' : appStore.lang === 'zh-tw' ? '圖片體積超出伺服器或反向代理上傳限制' : '图片体积超出服务器或反向代理上传限制'));
        } else {
          reject(new Error(data.error || data.message || xhr.statusText || `HTTP ${xhr.status}`));
        }
      };
      xhr.onerror = () => reject(Object.assign(new Error(appStore.t('settings.uploadNetErr')), { retryable: true }));
      xhr.ontimeout = () => reject(Object.assign(new Error(appStore.t('settings.uploadNetErr')), { retryable: true }));
      xhr.onabort = () => reject(new Error(appStore.t('settings.uploadAborted')));
      xhr.send(body);
    });
  }

  async function uploadBinaryFetch(
    url: string,
    body: ArrayBuffer,
    contentType: string,
    onProgress: (pct: number) => void
  ): Promise<any> {
    onProgress(50);
    let res: Response;
    try {
      res = await fetch(url, {
        method: 'POST',
        credentials: 'include',
        cache: 'no-store',
        headers: { 'Content-Type': contentType },
        body,
      });
    } catch {
      throw new Error(appStore.t('settings.uploadNetErr'));
    }
    const data = await res.json().catch(() => ({}));
    if (res.ok) {
      onProgress(100);
      return data;
    }
    if (res.status === 401) {
      notifyUnauthorized();
    }
    if (res.status === 413) {
      throw new Error(appStore.lang === 'en' ? 'Image is too large for the server or proxy limit' : appStore.lang === 'zh-tw' ? '圖片體積超出伺服器或反向代理上傳限制' : '图片体积超出服务器或反向代理上传限制');
    }
    throw new Error(data.error || data.message || res.statusText || `HTTP ${res.status}`);
  }

  async function uploadBinaryWithProgress(
    url: string,
    body: Blob,
    contentType: string,
    onProgress: (pct: number) => void
  ): Promise<any> {
    const payload = await body.arrayBuffer();
    const backoffs = [350, 800];
    let lastErr: any;
    for (let attempt = 0; attempt <= backoffs.length; attempt++) {
      try {
        if (attempt < backoffs.length) {
          return await uploadBinaryOnce(url, payload, contentType, onProgress);
        }
        return await uploadBinaryFetch(url, payload, contentType, onProgress);
      } catch (err: unknown) {
        lastErr = err;
        if (!(err as { retryable?: boolean } | null)?.retryable || attempt >= backoffs.length) {
          throw err;
        }
        onProgress(0);
        await new Promise((r) => setTimeout(r, backoffs[attempt]));
      }
    }
    throw lastErr;
  }

  async function onUploadCustomBg(e: Event) {
    const input = e.currentTarget as HTMLInputElement;
    const file = input.files?.[0];
    if (!file || uploadingBg) {
      input.value = '';
      return;
    }

    const prevPattern = uiDraft.bg_pattern;
    const prevCustom = uiDraft.bg_custom;
    const localPreview = URL.createObjectURL(file);
    uiDraft.bg_pattern = 'custom';
    uiDraft.bg_custom = localPreview;
    previewUi();

    uploadingBg = true;
    bgUploadPct = 0;
    bgUploadPhase = file.size > 450 * 1024 ? 'compressing' : 'uploading';
    try {
      const { blob, contentType } = await optimizeBgImage(file);
      bgUploadPhase = 'uploading';
      const data = await uploadBinaryWithProgress('/api/v1/settings/bg', blob, contentType, (pct) => {
        if (!settingsDestroyed) bgUploadPct = pct;
      });
      if (settingsDestroyed) return;
      uiDraft.bg_pattern = 'custom';
      uiDraft.bg_custom = data.url;
      savedUi = { ...savedUi, bg_pattern: 'custom', bg_custom: data.url };
      savedUiJson = JSON.stringify(savedUi);
      appStore.applyUi(uiDraft, { saveCache: true });
      showBanner(appStore.t('settings.uiSaved'));
    } catch (err: unknown) {
      if (settingsDestroyed) return;
      uiDraft.bg_pattern = prevPattern;
      uiDraft.bg_custom = prevCustom;
      previewUi();
      showBanner(appStore.err(err), 'err');
    } finally {
      input.value = '';
      URL.revokeObjectURL(localPreview);
      if (!settingsDestroyed) {
        setTimeout(() => {
          if (!settingsDestroyed) {
            uploadingBg = false;
            bgUploadPct = 0;
          }
        }, 360);
      }
    }
  }

  async function onUploadSiteIcon(e: Event) {
    const input = e.currentTarget as HTMLInputElement;
    const file = input.files?.[0];
    if (!file || uploadingIcon) {
      input.value = '';
      return;
    }

    const prevIcon = uiDraft.site_icon_url;
    const localPreview = URL.createObjectURL(file);
    uiDraft.site_icon_url = localPreview;
    previewUi();

    uploadingIcon = true;
    iconUploadPct = 0;
    iconUploadPhase = file.size > 350 * 1024 ? 'compressing' : 'uploading';
    try {
      const { blob, contentType } = await optimizeIconImage(file);
      iconUploadPhase = 'uploading';
      const data = await uploadBinaryWithProgress('/api/v1/settings/icon', blob, contentType, (pct) => {
        if (!settingsDestroyed) iconUploadPct = pct;
      });
      if (settingsDestroyed) return;
      uiDraft.site_icon_url = data.url;
      savedUi = { ...savedUi, site_icon_url: data.url };
      savedUiJson = JSON.stringify(savedUi);
      appStore.applyUi(uiDraft, { saveCache: true });
      showBanner(appStore.t('settings.uiSaved'));
    } catch (err: unknown) {
      if (settingsDestroyed) return;
      uiDraft.site_icon_url = prevIcon;
      previewUi();
      showBanner(appStore.err(err), 'err');
    } finally {
      input.value = '';
      URL.revokeObjectURL(localPreview);
      if (!settingsDestroyed) {
        setTimeout(() => {
          if (!settingsDestroyed) {
            uploadingIcon = false;
            iconUploadPct = 0;
          }
        }, 360);
      }
    }
  }

  async function loadWebDav() {
    if (!isAdmin) return;
    try {
      const res = await api<any>('/settings/webdav');
      davEnabled = Boolean(res.enabled);
      davPort = Number(res.port || 4918);
      davRootDir = res.root_dir || rootDir;
      davReadonly = Boolean(res.readonly);
      davUsername = res.username || 'webdav';
      davHasPassword = Boolean(res.has_password);
      davPassword = '';
      davUrl = res.url || '';
      if (res.status) davStatus = res.status;
      syncDavSnapshot();
    } catch {}
  }

  async function saveWebDav() {
    savingDav = true;
    try {
      const res = await api<any>('/settings/webdav', {
        method: 'PUT',
        body: JSON.stringify({
          enabled: davEnabled,
          port: Number(davPort) || 4918,
          root_dir: davRootDir.trim(),
          readonly: davReadonly,
          username: davUsername.trim(),
          password: davPassword,
        }),
      });
      davUrl = res.url || davUrl;
      davHasPassword = Boolean(res.has_password);
      davPassword = '';
      if (res.status) davStatus = res.status;
      syncDavSnapshot();
      if (res.enabled && !res.status?.running) {
        showBanner(res.status?.message || appStore.t('settings.webdavStartErr'), 'err');
      } else {
        showBanner(res.enabled ? appStore.t('settings.webdavStarted') : appStore.t('settings.webdavStopped'));
      }
    } catch (err: unknown) {
      showBanner(appStore.err(err), 'err');
    } finally {
      savingDav = false;
    }
  }

  async function loadMyShares() {
    sharesLoading = true;
    try {
      myShares = await api<ManagedShare[]>('/shares');
      if (selectedShareTokens.size > 0) {
        const live = new Set(myShares.map((s) => s.token));
        const next = new Set([...selectedShareTokens].filter((t) => live.has(t)));
        if (next.size !== selectedShareTokens.size) selectedShareTokens = next;
      }
    } catch (err: unknown) {
      showBanner(appStore.err(err), 'err');
    } finally {
      sharesLoading = false;
    }
  }

  async function updateShareExpiry(s: ManagedShare, ttlDays: number) {
    try {
      const updated = await api<ManagedShare>(`/shares/${encodeURIComponent(s.token)}`, {
        method: 'PUT',
        body: JSON.stringify({ ttl_hours: ttlDays > 0 ? ttlDays * 24 : 0 }),
      });
      myShares = myShares.map((it) => (it.token === s.token ? updated : it));
      showBanner(appStore.t('settings.shareExpiryUpdated'));
    } catch (err: unknown) {
      showBanner(appStore.err(err), 'err');
    }
  }

  async function deleteShareItem(s: ManagedShare) {
    try {
      await api(`/shares/${encodeURIComponent(s.token)}`, { method: 'DELETE' });
      myShares = myShares.filter((it) => it.token !== s.token);
      if (selectedShareTokens.has(s.token)) {
        const next = new Set(selectedShareTokens);
        next.delete(s.token);
        selectedShareTokens = next;
      }
      showBanner(appStore.t('share.cancelled'));
    } catch (err: unknown) {
      showBanner(appStore.err(err), 'err');
    }
  }

  function toggleShareToken(token: string) {
    const next = new Set(selectedShareTokens);
    if (next.has(token)) next.delete(token);
    else next.add(token);
    selectedShareTokens = next;
  }

  const visibleShares = $derived.by(() => {
    const q = shareSearchQuery.trim().toLowerCase();
    return q
      ? myShares.filter(
          (s) =>
            (s.filename || s.name || s.rel_path || s.path || '').toLowerCase().includes(q) ||
            (s.created_by_username || '').toLowerCase().includes(q)
        )
      : myShares;
  });

  const visibleSelectedShareTokens = $derived(
    visibleShares.filter((s) => selectedShareTokens.has(s.token)).map((s) => s.token)
  );

  function toggleSelectAllShares() {
    const visTokens = visibleShares.map((s) => s.token);
    const allChecked = visTokens.length > 0 && visTokens.every((t) => selectedShareTokens.has(t));
    const next = new Set(selectedShareTokens);
    if (allChecked) {
      for (const t of visTokens) next.delete(t);
    } else {
      for (const t of visTokens) next.add(t);
    }
    selectedShareTokens = next;
  }

  async function batchCancelShares() {
    const tokens = visibleSelectedShareTokens;
    if (tokens.length === 0 || batchCancellingShares) return;
    batchCancellingShares = true;
    try {
      await api('/shares/batch-delete', {
        method: 'POST',
        body: JSON.stringify({ tokens }),
      });
      const removed = new Set(tokens);
      myShares = myShares.filter((x) => !removed.has(x.token));
      const nextSel = new Set(selectedShareTokens);
      for (const t of tokens) nextSel.delete(t);
      selectedShareTokens = nextSel;
      showBanner(appStore.t('share.cancelledBatch', { n: tokens.length }));
    } catch (err: unknown) {
      showBanner(appStore.err(err), 'err');
    } finally {
      batchCancellingShares = false;
    }
  }

  function fmtExpiry(ts: number): string {
    if (!ts || ts <= 0) return appStore.t('share.permanentTag');
    return appStore.t('share.expiresAt', { time: formatDateTimeMinute(ts) });
  }

  async function loadManagedUsers() {
    if (!isAdmin) return;
    try {
      const list = await api<Array<{ id: number; username: string; role: string; root_dir: string; readonly: boolean; allow_hidden?: boolean }>>('/admin/users');
      managedUsers = list.map((u) => ({
        ...u,
        allow_hidden: Boolean(u.allow_hidden) && !u.readonly,
        editRootDir: u.root_dir || '',
        editReadonly: Boolean(u.readonly),
        editAllowHidden: Boolean(u.allow_hidden) && !u.readonly,
        editPassword: '',
        saving: false,
      }));
    } catch {}
  }

  async function createNewUser(): Promise<boolean> {
    if (!createUsername.trim() || createPassword.length < 6) {
      showBanner(appStore.t('settings.pwMinErr'), 'err');
      return false;
    }
    creatingUser = true;
    try {
      await api('/admin/users', {
        method: 'POST',
        body: JSON.stringify({
          username: createUsername.trim(),
          password: createPassword,
          role: createRole,
          root_dir: createRole === 'admin' ? '' : createRootDir.trim(),
          readonly: createRole === 'admin' ? false : createReadonly,
          allow_hidden: createRole === 'admin' ? true : (!createReadonly && createAllowHidden),
        }),
      });
      createUsername = '';
      createPassword = '';
      createRootDir = '';
      createRole = 'user';
      createReadonly = true;
      createAllowHidden = false;
      await loadManagedUsers();
      showBanner(appStore.t('settings.userCreated'));
      return true;
    } catch (err: unknown) {
      showBanner(appStore.err(err), 'err');
      return false;
    } finally {
      creatingUser = false;
    }
  }

  async function saveManagedUser(u: ManagedUser) {
    if (u.editPassword && u.editPassword.length < 6) {
      showBanner(appStore.t('settings.pwMinErr'), 'err');
      return;
    }
    u.saving = true;
    try {
      await api(`/admin/users/${u.id}`, {
        method: 'PUT',
        body: JSON.stringify({
          root_dir: u.role === 'admin' ? '' : u.editRootDir.trim(),
          readonly: u.role === 'admin' ? false : u.editReadonly,
          allow_hidden: u.role === 'admin' ? true : (!u.editReadonly && u.editAllowHidden),
          new_password: u.editPassword || undefined,
        }),
      });
      u.editPassword = '';
      await loadManagedUsers();
      showBanner(appStore.t('settings.userUpdated', { user: u.username }));
    } catch (err: unknown) {
      showBanner(appStore.err(err), 'err');
    } finally {
      u.saving = false;
    }
  }

  async function removeManagedUser(u: ManagedUser): Promise<boolean> {
    try {
      await api(`/admin/users/${u.id}`, { method: 'DELETE' });
      await loadManagedUsers();
      showBanner(appStore.t('settings.userDeleted', { user: u.username }));
      return true;
    } catch (err: unknown) {
      showBanner(appStore.err(err), 'err');
      return false;
    }
  }

  function hydrateSettingsPayload(res: any) {
    if (!res) return;
    rootDir = res.root_dir || '';
    newUsername = res.username || appStore.user?.username || '';
    if (res.ui) {
      uiDraft = { ...DEFAULT_UI, ...res.ui };
    }
    const qb = res.downloaders?.qbittorrent;
    if (qb) {
      qbEnabled = Boolean(qb.enabled);
      qbUrl = qb.url || 'http://127.0.0.1:8080';
      qbUsername = qb.username || 'admin';
      qbHasPassword = Boolean(qb.has_password);
      qbSavePath = qb.save_path || '';
    }
    const a2 = res.downloaders?.aria2;
    if (a2) {
      aria2Enabled = Boolean(a2.enabled);
      aria2RpcUrl = a2.rpc_url || 'http://127.0.0.1:6060/jsonrpc';
      aria2HasSecret = Boolean(a2.has_secret);
      aria2SavePath = a2.save_path || '';
    }
    const tr = res.downloaders?.transmission;
    if (tr) {
      trEnabled = Boolean(tr.enabled);
      trRpcUrl = tr.rpc_url || 'http://127.0.0.1:9090/transmission/rpc';
      trUsername = tr.username || '';
      trHasPassword = Boolean(tr.has_password);
      trSavePath = tr.save_path || '';
    }
    const xl = res.downloaders?.xunlei;
    if (xl) {
      xlEnabled = Boolean(xl.enabled);
      xlUrl = xl.url || 'http://127.0.0.1:7070';
      xlSavePath = xl.save_path || '';
    }
    syncCoreSnapshots();
  }

  async function loadAll() {
    if (!isAdmin) {
      newUsername = appStore.user?.username || '';
      savedUsername = newUsername.trim();
      snapReady = true;
      loading = false;
      void api<{ version?: string }>('/health').then((h) => { if (h?.version) appVersion = h.version; }).catch(() => {});
      sharesLoaded = true;
      void loadMyShares();
      return;
    }
    if (appStore.settingsCache) {
      hydrateSettingsPayload(appStore.settingsCache);
      loading = false;
    } else {
      loading = true;
    }
    try {
      const [res, health] = await Promise.all([
        api<any>('/settings'),
        api<{ version?: string }>('/health').catch(() => ({ version: __KORAFS_VERSION__ })),
      ]);
      if (health.version) appVersion = health.version;
      appStore.settingsCache = res;
      hydrateSettingsPayload(res);
      // 全量滚动设置页：后台并行预加载 WebDAV / 分享 / 账号列表，首屏零阻塞且滚动即见
      webdavLoaded = true;
      sharesLoaded = true;
      usersLoaded = true;
      void Promise.allSettled([loadWebDav(), loadMyShares(), loadManagedUsers()]);
    } catch (err: unknown) {
      showBanner(appStore.err(err), 'err');
    } finally {
      loading = false;
    }
  }

  async function saveDirectorySettings() {
    if (!rootDir.trim()) {
      showBanner(appStore.t('settings.rootDirEmpty'), 'err');
      return;
    }
    try {
      await api('/settings', {
        method: 'PUT',
        body: JSON.stringify({ root_dir: rootDir.trim() }),
      });
      appStore.currentMount = 'root';
      appStore.currentPath = '';
      appStore.settingsCache = null;
      appStore.invalidateDirCache();
      clearAllThumbCache();
      savedRootDir = rootDir.trim();
      showBanner(appStore.t('settings.rootDirSaved'));
    } catch (err: unknown) {
      showBanner(appStore.err(err), 'err');
    }
  }

  async function saveAccountSettings() {
    if (!currentPassword) {
      showBanner(appStore.t('settings.curPwRequired'), 'err');
      return;
    }
    if (!isAdmin && !newPassword) {
      showBanner(appStore.t('settings.pwMinErr'), 'err');
      return;
    }
    if (newPassword && newPassword.length < 6) {
      showBanner(appStore.t('settings.pwMinErr'), 'err');
      return;
    }
    if (newPassword && newPassword !== confirmPassword) {
      showBanner(appStore.t('settings.pwMismatch'), 'err');
      return;
    }
    savingAccount = true;
    try {
      const updated = await api<{
        id: number;
        username: string;
        role: string;
        root_dir?: string;
        readonly?: boolean;
      }>('/auth/account', {
        method: 'POST',
        body: JSON.stringify({
          current_password: currentPassword,
          new_username: isAdmin ? newUsername.trim() || undefined : undefined,
          new_password: newPassword || undefined,
        }),
      });
      appStore.user = updated;
      currentPassword = '';
      newPassword = '';
      confirmPassword = '';
      savedUsername = (updated.username || newUsername).trim();
      showBanner(isAdmin ? appStore.t('settings.accountUpdated', { user: updated.username }) : appStore.t('settings.pwUpdated'));
    } catch (err: unknown) {
      showBanner(appStore.err(err), 'err');
    } finally {
      savingAccount = false;
    }
  }

  async function loadSingleDownloaderStatus(engine: 'qb' | 'aria2' | 'transmission' | 'xunlei') {
    if (!isAdmin) return;
    dlEngineLoading = { ...dlEngineLoading, [engine]: true };
    try {
      const res = await api<{ root_dir: string; status?: DownloaderRuntimeStatus; statuses?: DownloaderRuntimeStatus[] }>(
        `/settings/downloaders/status?engine=${encodeURIComponent(engine)}`
      );
      const st = res.status || res.statuses?.[0];
      if (st) {
        const nextMap = { ...dlStatuses, [st.engine]: st };
        dlStatuses = nextMap;
        appStore.dlStatusesCache = nextMap;
        if (st.engine === 'xunlei' && st.enabled && !xunleiAuthSynced && !loadingXunleiAuth) {
          xunleiAuthSynced = true;
          void loadXunleiAuthStatus();
        }
      }
    } catch {
      // 忽略单引擎静默探测失败，不阻塞其余引擎
    } finally {
      dlEngineLoading = { ...dlEngineLoading, [engine]: false };
    }
  }

  async function loadDownloaderStatuses() {
    if (!isAdmin) return;
    const engines: Array<'qb' | 'aria2' | 'transmission' | 'xunlei'> = ['qb', 'aria2', 'transmission', 'xunlei'];
    const tasks: Array<Promise<void>> = engines.map((eng) => loadSingleDownloaderStatus(eng));
    if (xlEnabled || dlStatuses.xunlei?.enabled) {
      xunleiAuthSynced = true;
      tasks.push(loadXunleiAuthStatus());
    }
    await Promise.allSettled(tasks);
  }

  const dlNameMap = $derived<Record<string, string>>({
    qb: 'qBittorrent',
    aria2: 'aria2',
    transmission: 'Transmission',
    xunlei: appStore.t('dl.engineXunlei'),
  });

  async function loadXunleiAuthStatus(autoCloseOnLogin = false) {
    if (!isAdmin || loadingXunleiAuth) return;
    loadingXunleiAuth = true;
    try {
      const res = await api<XunleiAuthStatus>('/downloads/xunlei/auth');
      xunleiAuth = res;
      appStore.xunleiAuthCache = res;
      xunleiAuthLoaded = true;
      if (autoCloseOnLogin && res.logged_in && showXunleiLoginModal) {
        showXunleiLoginModal = false;
        showBanner(res.account ? appStore.t('settings.xunleiLoggedIn', { account: res.account }) : appStore.t('settings.xunleiLoginOk'));
      }
    } catch {
      if (!xunleiAuth) xunleiAuth = null;
      xunleiAuthLoaded = true;
    } finally {
      loadingXunleiAuth = false;
    }
  }

  function openXunleiLoginModal() {
    appStore.pushNavLayer('xunlei-login');
    xunleiIframeKey += 1;
    showXunleiLoginModal = true;
    void loadXunleiAuthStatus(true);
  }

  function askXunleiLogout() {
    appStore.pushNavLayer('dl-action-confirm');
    dlActionConfirm = {
      kind: 'xunlei-logout',
      engine: 'xunlei',
      title: appStore.t('settings.xunleiLogoutTitle'),
      desc: appStore.t('settings.xunleiLogoutDesc'),
      confirmText: appStore.t('settings.xunleiLogoutBtn'),
      danger: true,
    };
  }

  async function executeXunleiLogout() {
    loggingOutXunlei = true;
    try {
      const res = await api<XunleiAuthStatus>('/downloads/xunlei/logout', { method: 'POST' });
      xunleiAuth = res;
      appStore.xunleiAuthCache = res;
      xunleiAuthLoaded = true;
      showXunleiLoginModal = false;
      showBanner(appStore.t('settings.xunleiLoggedOut'));
    } catch (err: unknown) {
      showBanner(appStore.err(err), 'err');
    } finally {
      loggingOutXunlei = false;
    }
  }

  function dlStageLabel(engine: string): { text: string; cls: string; spinning?: boolean } | null {
    const stage = dlInstallStage[engine] || 'idle';
    if (stage === 'installing') {
      return { text: appStore.t('settings.stInstalling'), cls: 'bg-[var(--accent)]/15 text-[var(--accent)]', spinning: true };
    }
    if (stage === 'installed') {
      return { text: appStore.t('settings.stInstalled'), cls: 'bg-emerald-500/18 text-emerald-600 dark:text-emerald-400' };
    }
    if (stage === 'starting') {
      return { text: appStore.t('settings.stStarting'), cls: 'bg-[var(--accent)]/15 text-[var(--accent)]', spinning: true };
    }
    if (stage === 'started') {
      return { text: appStore.t('settings.stStarted'), cls: 'bg-emerald-500/18 text-emerald-600 dark:text-emerald-400' };
    }
    if (stage === 'updating') {
      return { text: appStore.t('settings.stUpdating'), cls: 'bg-[var(--accent)]/15 text-[var(--accent)]', spinning: true };
    }
    if (stage === 'updated') {
      return { text: appStore.t('settings.stUpdated'), cls: 'bg-emerald-500/18 text-emerald-600 dark:text-emerald-400' };
    }
    return null;
  }

  function setEngineEnabledFlag(engine: string, val: boolean) {
    if (engine === 'qb') qbEnabled = val;
    else if (engine === 'aria2') aria2Enabled = val;
    else if (engine === 'transmission') trEnabled = val;
    else if (engine === 'xunlei') xlEnabled = val;
  }

  function onToggleDownloader(engine: string, checked: boolean) {
    clearTimeout(dlStageTimers[engine]);
    setEngineEnabledFlag(engine, checked);
    dlInstallStage = { ...dlInstallStage, [engine]: 'idle' };
  }

  async function checkDownloaderVersions(silent = false) {
    if (!isAdmin) return;
    const installedEngines = ['qb', 'aria2', 'transmission', 'xunlei'].filter((k) => Boolean(dlStatuses[k]?.installed));
    if (installedEngines.length === 0) {
      if (!silent) showBanner(appStore.t('settings.dlNoneInstalled'), 'err');
      return;
    }
    checkingDlVersions = true;
    try {
      const res = await api<{ versions: DownloaderVersionInfo[] }>('/settings/downloaders/versions');
      const list = res.versions || [];
      const map: Record<string, DownloaderVersionInfo> = {};
      for (const v of list) map[v.engine] = v;
      dlVersions = map;
      if (!silent) {
        const installedList = list.filter((v) => Boolean(dlStatuses[v.engine]?.installed));
        const updatesCount = installedList.filter((v) => v.has_update).length;
        const checkedCount = installedList.filter((v) => Boolean(v.latest_version)).length;
        if (updatesCount > 0) {
          showBanner(appStore.t('settings.dlUpdatesFound', { n: updatesCount }));
        } else if (checkedCount > 0) {
          showBanner(appStore.t('settings.dlAllLatest'));
        } else {
          showBanner(appStore.t('settings.dlCheckFailed'), 'err');
        }
      }
    } catch (err: unknown) {
      if (!silent) showBanner(appStore.err(err), 'err');
    } finally {
      checkingDlVersions = false;
    }
  }

  function askInstallOrUpdateDownloader(engine: string, isInstalled: boolean) {
    const label = dlNameMap[engine] || engine;
    const latest = dlVersions[engine]?.latest_version;
    if (isInstalled) {
      appStore.pushNavLayer('dl-action-confirm');
      dlActionConfirm = {
        kind: 'update',
        engine,
        title: appStore.t('settings.dlUpdateTitle', { label }),
        desc: latest ? appStore.t('settings.dlUpdateDescVer', { ver: latest }) : appStore.t('settings.dlUpdateDescLatest', { label }),
        confirmText: appStore.t('settings.dlConfirmUpdate'),
      };
    } else {
      appStore.pushNavLayer('dl-action-confirm');
      dlActionConfirm = {
        kind: 'install',
        engine,
        title: appStore.t('settings.dlInstallTitle', { label }),
        desc: appStore.t('settings.dlInstallDesc', { label }),
        confirmText: appStore.t('settings.dlConfirmInstall'),
      };
    }
  }

  async function executeUpdateDownloader(engine: string) {
    const wasInstalled = Boolean(dlStatuses[engine]?.installed);
    updatingDlEngine = engine;
    clearTimeout(dlStageTimers[engine]);
    dlInstallStage = { ...dlInstallStage, [engine]: wasInstalled ? 'updating' : 'installing' };
    try {
      const res = await api<{
        ok: boolean;
        result: { engine: string; ok: boolean; old_version?: string | null; new_version?: string | null; message: string };
        statuses: DownloaderRuntimeStatus[];
      }>(`/settings/downloaders/${engine}/update`, { method: 'POST' });
      const map: Record<string, DownloaderRuntimeStatus> = {};
      for (const st of res.statuses || []) map[st.engine] = st;
      dlStatuses = map;
      appStore.dlStatusesCache = map;
      if (res.ok) {
        dlInstallStage = { ...dlInstallStage, [engine]: wasInstalled ? 'updated' : 'installed' };
        clearTimeout(dlStageTimers[engine]);
        dlStageTimers[engine] = setTimeout(() => {
          dlInstallStage = { ...dlInstallStage, [engine]: 'idle' };
        }, 2000);
      } else {
        dlInstallStage = { ...dlInstallStage, [engine]: 'idle' };
      }
      showBanner(res.result?.message || (res.ok ? appStore.t('common.actionOk') : appStore.t('common.actionFailed')), res.ok ? 'ok' : 'err');
      if (res.ok) {
        await loadAll();
      }
      void checkDownloaderVersions(true);
    } catch (err: unknown) {
      dlInstallStage = { ...dlInstallStage, [engine]: 'idle' };
      showBanner(appStore.err(err), 'err');
    } finally {
      updatingDlEngine = null;
    }
  }

  function askUninstallDownloader(engine: string) {
    const label = dlNameMap[engine] || engine;
    appStore.pushNavLayer('dl-action-confirm');
    dlActionConfirm = {
      kind: 'uninstall',
      engine,
      title: appStore.t('settings.dlUninstallTitle', { label }),
      desc: appStore.t('settings.dlUninstallDesc'),
      confirmText: appStore.t('settings.dlConfirmUninstall'),
      danger: true,
    };
  }

  async function executeUninstallDownloader(engine: string) {
    if (uninstallingDlEngine) return;
    uninstallingDlEngine = engine;
    try {
      const res = await api<{
        ok: boolean;
        result: { engine: string; ok: boolean; message: string; removed_items?: string[] };
        statuses: DownloaderRuntimeStatus[];
      }>(`/settings/downloaders/${engine}/uninstall`, { method: 'POST' });
      const map: Record<string, DownloaderRuntimeStatus> = {};
      for (const st of res.statuses || []) map[st.engine] = st;
      dlStatuses = map;
      appStore.dlStatusesCache = map;
      appStore.settingsCache = null;
      dlInstallStage = { ...dlInstallStage, [engine]: 'idle' };
      if (engine === 'qb') { qbEnabled = false; qbUrl = ''; qbUsername = ''; qbPassword = ''; qbHasPassword = false; }
      else if (engine === 'aria2') { aria2Enabled = false; aria2RpcUrl = ''; aria2Secret = ''; aria2HasSecret = false; }
      else if (engine === 'transmission') { trEnabled = false; trRpcUrl = ''; trUsername = ''; trPassword = ''; trHasPassword = false; }
      else if (engine === 'xunlei') { xlEnabled = false; xlUrl = 'http://127.0.0.1:7070'; xlSavePath = ''; xunleiAuth = null; appStore.xunleiAuthCache = null; xunleiAuthLoaded = false; showXunleiLoginModal = false; }
      syncDlSnapshot();
      showBanner(res.result?.message || (res.ok ? appStore.t('settings.dlUninstalled') : appStore.t('settings.dlUninstallPartial')), res.ok ? 'ok' : 'err');
      void checkDownloaderVersions(true);
    } catch (err: unknown) {
      showBanner(appStore.err(err), 'err');
    } finally {
      uninstallingDlEngine = null;
    }
  }

  async function runConfirmedDlAction() {
    const act = dlActionConfirm;
    if (!act) return;
    dlActionConfirm = null;
    if ((act.kind === 'install' || act.kind === 'update') && act.engine) {
      await executeUpdateDownloader(act.engine);
    } else if (act.kind === 'uninstall' && act.engine) {
      await executeUninstallDownloader(act.engine);
    } else if (act.kind === 'save-install') {
      await executeApplyDownloaderSettings();
    } else if (act.kind === 'xunlei-logout') {
      await executeXunleiLogout();
    }
  }

  async function testDownloaderConnections() {
    if (!qbEnabled && !aria2Enabled && !trEnabled && !xlEnabled) {
      showBanner(appStore.t('settings.testConnNeedEnabled'), 'err');
      return;
    }
    testingDl = true;
    testResult = null;
    try {
      testResult = await api('/settings/downloaders/test', {
        method: 'POST',
        body: JSON.stringify({
          qbittorrent: qbEnabled
            ? { enabled: true, url: qbUrl.trim(), username: qbUsername.trim(), password: qbPassword || undefined }
            : null,
          aria2: aria2Enabled
            ? { enabled: true, rpc_url: aria2RpcUrl.trim(), secret: aria2Secret || undefined }
            : null,
          transmission: trEnabled
            ? { enabled: true, rpc_url: trRpcUrl.trim(), username: trUsername.trim(), password: trPassword || undefined }
            : null,
          xunlei: xlEnabled
            ? { enabled: true, url: xlUrl.trim() }
            : null,
        }),
      });
    } catch (err: unknown) {
      showBanner(appStore.err(err), 'err');
    } finally {
      testingDl = false;
    }
  }

  async function applyDownloaderSettings() {
    const toInstall: string[] = [];
    if (qbEnabled && !dlStatuses['qb']?.installed) toInstall.push(dlNameMap.qb);
    if (aria2Enabled && !dlStatuses['aria2']?.installed) toInstall.push(dlNameMap.aria2);
    if (trEnabled && !dlStatuses['transmission']?.installed) toInstall.push(dlNameMap.transmission);
    if (xlEnabled && !dlStatuses['xunlei']?.installed) toInstall.push(dlNameMap.xunlei);
    if (toInstall.length > 0) {
      appStore.pushNavLayer('dl-action-confirm');
      dlActionConfirm = {
        kind: 'save-install',
        title: appStore.t('settings.dlInstallSaveTitle'),
        desc: appStore.t('settings.dlInstallSaveDesc', { list: toInstall.join(', ') }),
        confirmText: appStore.t('settings.dlInstallSaveBtn'),
      };
      return;
    }
    await executeApplyDownloaderSettings();
  }

  async function executeApplyDownloaderSettings() {
    savingDl = true;
    const pendingAction: Record<string, 'installing' | 'starting'> = {};
    if (qbEnabled && (!dlStatuses['qb']?.installed || !dlStatuses['qb']?.running)) {
      pendingAction['qb'] = dlStatuses['qb']?.installed ? 'starting' : 'installing';
    }
    if (aria2Enabled && (!dlStatuses['aria2']?.installed || !dlStatuses['aria2']?.running)) {
      pendingAction['aria2'] = dlStatuses['aria2']?.installed ? 'starting' : 'installing';
    }
    if (trEnabled && (!dlStatuses['transmission']?.installed || !dlStatuses['transmission']?.running)) {
      pendingAction['transmission'] = dlStatuses['transmission']?.installed ? 'starting' : 'installing';
    }
    if (xlEnabled && (!dlStatuses['xunlei']?.installed || !dlStatuses['xunlei']?.running)) {
      pendingAction['xunlei'] = dlStatuses['xunlei']?.installed ? 'starting' : 'installing';
    }
    const pendingInstall = Object.keys(pendingAction);
    if (pendingInstall.length > 0) {
      const nextStage = { ...dlInstallStage };
      for (const eng of pendingInstall) {
        clearTimeout(dlStageTimers[eng]);
        nextStage[eng] = pendingAction[eng];
      }
      dlInstallStage = nextStage;
    }
    try {
      const res = await api<{
        ok: boolean;
        root_dir: string;
        provision?: Array<{ engine: string; ok: boolean; started: boolean; message: string }>;
        statuses: DownloaderRuntimeStatus[];
      }>('/settings/downloaders/apply', {
        method: 'POST',
        body: JSON.stringify({
          qbittorrent: {
            enabled: qbEnabled,
            url: qbUrl.trim(),
            username: qbUsername.trim(),
            password: qbPassword || undefined,
            save_path: qbSavePath.trim(),
            auto_trackers: true,
          },
          aria2: {
            enabled: aria2Enabled,
            rpc_url: aria2RpcUrl.trim(),
            secret: aria2Secret || undefined,
            save_path: aria2SavePath.trim(),
            auto_trackers: true,
          },
          transmission: {
            enabled: trEnabled,
            rpc_url: trRpcUrl.trim(),
            username: trUsername.trim(),
            password: trPassword || undefined,
            save_path: trSavePath.trim(),
            auto_trackers: true,
          },
          xunlei: {
            enabled: xlEnabled,
            url: xlUrl.trim(),
            save_path: xlSavePath.trim(),
          },
        }),
      });
      if (qbPassword) { qbHasPassword = true; qbPassword = ''; }
      if (aria2Secret) { aria2HasSecret = true; aria2Secret = ''; }
      if (trPassword) { trHasPassword = true; trPassword = ''; }

      const map: Record<string, DownloaderRuntimeStatus> = {};
      for (const st of res.statuses || []) {
        map[st.engine] = st;
      }
      dlStatuses = map;
      appStore.dlStatusesCache = map;
      appStore.settingsCache = null;

      // 严格以后端实际状态回写勾选框：安装或启动失败的下载器自动取消勾选
      if (map.qb) qbEnabled = Boolean(map.qb.enabled);
      if (map.aria2) aria2Enabled = Boolean(map.aria2.enabled);
      if (map.transmission) trEnabled = Boolean(map.transmission.enabled);
      if (map.xunlei) xlEnabled = Boolean(map.xunlei.enabled);

      if (map.qb?.save_path && !qbSavePath) qbSavePath = map.qb.save_path;
      if (map.aria2?.save_path && !aria2SavePath) aria2SavePath = map.aria2.save_path;
      if (map.transmission?.save_path && !trSavePath) trSavePath = map.transmission.save_path;
      if (map.xunlei?.save_path && !xlSavePath) xlSavePath = map.xunlei.save_path;

      const failedMsgs: string[] = [];
      const nextStage = { ...dlInstallStage };
      for (const eng of pendingInstall) nextStage[eng] = 'idle';
      for (const p of res.provision || []) {
        if (p.ok && pendingAction[p.engine]) {
          nextStage[p.engine] = pendingAction[p.engine] === 'starting' ? 'started' : 'installed';
          clearTimeout(dlStageTimers[p.engine]);
          dlStageTimers[p.engine] = setTimeout(() => {
            dlInstallStage = { ...dlInstallStage, [p.engine]: 'idle' };
          }, 2000);
        } else if (!p.ok) {
          nextStage[p.engine] = 'idle';
          setEngineEnabledFlag(p.engine, false);
          if (p.message) failedMsgs.push(p.message);
        }
      }
      dlInstallStage = nextStage;

      if (xlEnabled) {
        xunleiIframeKey += 1;
        void loadXunleiAuthStatus();
      } else {
        xunleiAuth = null;
        appStore.xunleiAuthCache = null;
        xunleiAuthLoaded = false;
      }

      syncDlSnapshot();
      if (failedMsgs.length > 0) {
        showBanner(failedMsgs.join('；'), 'err');
      } else {
        showBanner(appStore.t('settings.dlConfigSaved'));
      }
    } catch (err: unknown) {
      const nextStage = { ...dlInstallStage };
      for (const eng of pendingInstall) {
        nextStage[eng] = 'idle';
        setEngineEnabledFlag(eng, false);
      }
      dlInstallStage = nextStage;
      showBanner(appStore.err(err), 'err');
    } finally {
      savingDl = false;
    }
  }

  async function checkUpdate() {
    if (updatingApp) return;
    checkingUpdate = true;
    updateError = '';
    updateStatusText = '';
    try {
      updateInfo = await api('/system/update');
    } catch (err: unknown) {
      updateError = appStore.err(err);
    } finally {
      checkingUpdate = false;
    }
  }

  async function applySystemUpdate() {
    if (updatingApp || !updateInfo?.has_update) return;
    const targetVer = updateInfo.latest_version;
    updatingApp = true;
    updateError = '';
    updateStatusText = appStore.t('settings.updatingApp', { ver: targetVer });
    try {
      const res = await api<{
        ok: boolean;
        updated: boolean;
        latest_version: string;
        restarting: boolean;
      }>('/system/update/apply', { method: 'POST' });
      if (!res.restarting) {
        updatingApp = false;
        updateStatusText = '';
        await checkUpdate();
        return;
      }
      updateStatusText = appStore.t('settings.restartingApp', { ver: targetVer });
      await new Promise((r) => setTimeout(r, 2500));
      for (let i = 0; i < 40; i += 1) {
        if (settingsDestroyed) return;
        try {
          const resp = await fetch('/api/v1/public/ui', { cache: 'no-store' });
          if (resp.ok) {
            const data = await resp.json();
            if (data?.app_version && (data.app_version === targetVer || data.app_version !== appVersion)) {
              window.location.reload();
              return;
            }
          }
        } catch {
          // 服务重启窗口期内连接断开属正常现象，继续轮询
        }
        await new Promise((r) => setTimeout(r, 1500));
      }
      if (settingsDestroyed) return;
      updatingApp = false;
      updateStatusText = '';
      updateError = appStore.t('settings.updateRestartManual');
    } catch (err: unknown) {
      updatingApp = false;
      updateStatusText = '';
      updateError = appStore.err(err);
    }
  }


  // 统一脏状态追踪：修改任意分区后自动弹出底部悬浮保存栏，无需再翻找保存按钮
  let snapReady = $state(false);
  let savedRootDir = $state('');
  let savedDav = $state({ enabled: false, port: 4918, root_dir: '', readonly: false, username: 'webdav' });
  let savedDl = $state({
    qbEnabled: false, qbUrl: 'http://127.0.0.1:8080', qbUsername: 'admin', qbSavePath: '',
    aria2Enabled: false, aria2RpcUrl: 'http://127.0.0.1:6060/jsonrpc', aria2SavePath: '',
    trEnabled: false, trRpcUrl: 'http://127.0.0.1:9090/transmission/rpc', trUsername: '', trSavePath: '',
    xlEnabled: false, xlUrl: 'http://127.0.0.1:7070', xlSavePath: '',
  });
  let savedUi = $state<UiConfig>({ ...DEFAULT_UI });
  let savedUiJson = $state(JSON.stringify(DEFAULT_UI));
  let savedUsername = $state('');
  let davSnapReady = $state(false);
  let savingAllDirty = $state(false);

  function syncDlSnapshot() {
    savedDl = {
      qbEnabled, qbUrl: qbUrl.trim(), qbUsername: qbUsername.trim(), qbSavePath: qbSavePath.trim(),
      aria2Enabled, aria2RpcUrl: aria2RpcUrl.trim(), aria2SavePath: aria2SavePath.trim(),
      trEnabled, trRpcUrl: trRpcUrl.trim(), trUsername: trUsername.trim(), trSavePath: trSavePath.trim(),
      xlEnabled, xlUrl: xlUrl.trim(), xlSavePath: xlSavePath.trim(),
    };
    const enabledEngines: string[] = [];
    if (qbEnabled) enabledEngines.push('qb');
    if (aria2Enabled) enabledEngines.push('aria2');
    if (trEnabled) enabledEngines.push('transmission');
    if (xlEnabled) enabledEngines.push('xunlei');
    appStore.setDlEnginesCache(enabledEngines);
  }

  function syncCoreSnapshots() {
    savedRootDir = rootDir.trim();
    appStore.setRootDirCache(savedRootDir);
    savedUsername = newUsername.trim();
    savedUi = { ...uiDraft };
    savedUiJson = JSON.stringify(uiDraft);
    syncDlSnapshot();
    snapReady = true;
  }

  function syncDavSnapshot() {
    savedDav = {
      enabled: Boolean(davEnabled),
      port: Number(davPort) || 4918,
      root_dir: davRootDir.trim(),
      readonly: Boolean(davReadonly),
      username: davUsername.trim(),
    };
    davSnapReady = true;
  }

  const dirDirty = $derived(isAdmin && snapReady && rootDir.trim() !== savedRootDir);
  const davDirty = $derived(
    isAdmin && davSnapReady && (
      Boolean(davEnabled) !== savedDav.enabled ||
      (Number(davPort) || 4918) !== savedDav.port ||
      davRootDir.trim() !== savedDav.root_dir ||
      Boolean(davReadonly) !== savedDav.readonly ||
      davUsername.trim() !== savedDav.username ||
      Boolean(davPassword)
    )
  );
  const dlDirty = $derived(
    isAdmin && snapReady && (
      qbEnabled !== savedDl.qbEnabled || qbUrl.trim() !== savedDl.qbUrl || qbUsername.trim() !== savedDl.qbUsername || qbSavePath.trim() !== savedDl.qbSavePath || Boolean(qbPassword) ||
      aria2Enabled !== savedDl.aria2Enabled || aria2RpcUrl.trim() !== savedDl.aria2RpcUrl || aria2SavePath.trim() !== savedDl.aria2SavePath || Boolean(aria2Secret) ||
      trEnabled !== savedDl.trEnabled || trRpcUrl.trim() !== savedDl.trRpcUrl || trUsername.trim() !== savedDl.trUsername || trSavePath.trim() !== savedDl.trSavePath || Boolean(trPassword) ||
      xlEnabled !== savedDl.xlEnabled || xlUrl.trim() !== savedDl.xlUrl || xlSavePath.trim() !== savedDl.xlSavePath
    )
  );
  const uiDirty = $derived(
    isAdmin && snapReady && (
      JSON.stringify(uiDraft) !== savedUiJson
    )
  );
  const accountDirty = $derived(
    snapReady && (
      (isAdmin && newUsername.trim() !== savedUsername) || Boolean(newPassword)
    )
  );

  const dirtySectionKeys = $derived<Set<SubPage>>(
    new Set([
      ...(dirDirty ? (['directory'] as SubPage[]) : []),
      ...(davDirty ? (['webdav'] as SubPage[]) : []),
      ...(accountDirty ? (['account'] as SubPage[]) : []),
      ...(dlDirty ? (['downloaders'] as SubPage[]) : []),
      ...(uiDirty ? (['ui'] as SubPage[]) : []),
    ])
  );
  const hasAnyDirty = $derived(dirtySectionKeys.size > 0);

  $effect(() => {
    if (appStore.activeTab !== 'settings') return;
    appStore.bottomBarActive = Boolean(hasAnyDirty && !activeSubPanel);
  });

  function discardAllDirty() {
    if (dirDirty) rootDir = savedRootDir;
    if (davDirty) {
      davEnabled = savedDav.enabled;
      davPort = savedDav.port;
      davRootDir = savedDav.root_dir;
      davReadonly = savedDav.readonly;
      davUsername = savedDav.username;
      davPassword = '';
    }
    if (dlDirty) {
      qbEnabled = savedDl.qbEnabled; qbUrl = savedDl.qbUrl; qbUsername = savedDl.qbUsername; qbSavePath = savedDl.qbSavePath; qbPassword = '';
      aria2Enabled = savedDl.aria2Enabled; aria2RpcUrl = savedDl.aria2RpcUrl; aria2SavePath = savedDl.aria2SavePath; aria2Secret = '';
      trEnabled = savedDl.trEnabled; trRpcUrl = savedDl.trRpcUrl; trUsername = savedDl.trUsername; trSavePath = savedDl.trSavePath; trPassword = '';
      xlEnabled = savedDl.xlEnabled; xlUrl = savedDl.xlUrl; xlSavePath = savedDl.xlSavePath;
    }
    if (uiDirty) {

      uiDraft = { ...savedUi };
      appStore.applyUi(savedUi);
    }
    if (accountDirty) {
      newUsername = savedUsername;
      newPassword = '';
      confirmPassword = '';
    }
  }

  async function saveAllDirty() {
    if (savingAllDirty || !hasAnyDirty) return;
    savingAllDirty = true;
    const errors: string[] = [];
    const runStep = async (fn: () => Promise<void>) => {
      banner = null;
      await fn();
      if (banner?.kind === 'err') errors.push(banner.text);
    };
    try {
      if (dirDirty) await runStep(saveDirectorySettings);
      if (davDirty) await runStep(saveWebDav);
      if (accountDirty) await runStep(saveAccountSettings);
      if (uiDirty) await runStep(saveUiSettings);
      if (dlDirty) await runStep(applyDownloaderSettings);
      if (errors.length > 0) {
        showBanner(errors.join('；'), 'err');
      }
    } finally {
      savingAllDirty = false;
    }
  }

  const navItems = $derived<Array<{ key: SubPage; label: string; badge?: string }>>(
    isAdmin
      ? [
          { key: 'directory', label: appStore.lang === 'en' ? 'Storage Directory' : appStore.lang === 'zh-tw' ? '儲存目錄' : '存储目录', badge: rootDir || '' },
          { key: 'webdav', label: 'WebDAV', badge: davStatus.running ? appStore.t('webdav.running') : appStore.t('webdav.stopped') },
          { key: 'shares', label: appStore.t('share.navTitle'), badge: `${myShares.length}` },
          { key: 'account', label: appStore.lang === 'en' ? 'Accounts' : appStore.lang === 'zh-tw' ? '帳號管理' : '账号管理', badge: `${managedUsers.length || 1}` },
          { key: 'downloaders', label: appStore.lang === 'en' ? 'Downloaders' : appStore.lang === 'zh-tw' ? '下載器設定' : '下载器调用设置' },
          { key: 'ui', label: appStore.lang === 'en' ? 'Interface' : appStore.lang === 'zh-tw' ? '介面' : '界面' },
          { key: 'about', label: aboutLabel, badge: appVersion },
        ]
      : [
          { key: 'shares', label: appStore.t('share.navTitle'), badge: `${myShares.length}` },
          { key: 'account', label: appStore.lang === 'en' ? 'Account Settings' : appStore.lang === 'zh-tw' ? '帳號設定' : '账号设置', badge: appStore.user?.username || '' },
          { key: 'about', label: aboutLabel, badge: appVersion },
        ]
  );
  const dirtySectionLabels = $derived(
    navItems.filter((it) => dirtySectionKeys.has(it.key)).map((it) => it.label)
  );
  const activeNavLabel = $derived(navItems.find((it) => it.key === activeSection)?.label || '');

  function getSectionOffsetTop(el: HTMLElement, scroller: HTMLElement): number {
    const sRect = scroller.getBoundingClientRect();
    const eRect = el.getBoundingClientRect();
    return eRect.top - sRect.top + scroller.scrollTop;
  }

  function scrollToSection(key: SubPage, smooth = true) {
    if (typeof document === 'undefined' || !scrollEl) return;
    const el = document.getElementById(`sec-${key}`);
    if (!el) return;
    scrollSpyLockUntil = Date.now() + 550;
    activeSection = key;
    const targetTop = Math.max(0, getSectionOffsetTop(el, scrollEl) - 16);
    scrollEl.scrollTo({ top: targetTop, behavior: smooth ? 'smooth' : 'auto' });
  }

  function selectNav(key: SubPage) {
    banner = null;
    scrollToSection(key, true);
    if (key === 'shares') void loadMyShares();
    else if (key === 'webdav') void loadWebDav();
    else if (key === 'account' && isAdmin) void loadManagedUsers();
  }

  const sectionKeys = $derived<SubPage[]>(
    isAdmin
      ? ['directory', 'webdav', 'shares', 'account', 'downloaders', 'ui', 'about']
      : ['shares', 'account', 'about']
  );

  // 直接绑定右侧独立滚动容器 scrollEl，零抖动 rAF + ResizeObserver 缓存偏移量，滚动时左侧目录/移动端胶囊实时丝滑跟随高亮
  $effect(() => {
    const scroller = scrollEl;
    const inner = scrollInnerEl;
    const keys = sectionKeys;
    if (loading || !scroller || !inner) return;

    let rafId = 0;
    let cachedOffsets: Array<{ key: SubPage; top: number }> = [];
    let cacheDirty = true;

    const rebuildOffsets = () => {
      const sTop = scroller.getBoundingClientRect().top - scroller.scrollTop;
      const next: Array<{ key: SubPage; top: number }> = [];
      for (const key of keys) {
        const el = document.getElementById(`sec-${key}`);
        if (el) {
          next.push({ key, top: el.getBoundingClientRect().top - sTop });
        }
      }
      cachedOffsets = next;
      cacheDirty = false;
    };

    const ro = typeof ResizeObserver !== 'undefined'
      ? new ResizeObserver(() => { cacheDirty = true; })
      : null;
    ro?.observe(inner);

    const updateActive = () => {
      rafId = 0;
      if (Date.now() < scrollSpyLockUntil) return;
      if (cacheDirty || cachedOffsets.length !== keys.length) {
        rebuildOffsets();
      }
      if (cachedOffsets.length === 0) return;

      const scrollTop = scroller.scrollTop;
      if (scrollTop + scroller.clientHeight >= scroller.scrollHeight - 36) {
        const lastKey = cachedOffsets[cachedOffsets.length - 1].key;
        if (activeSection !== lastKey) activeSection = lastKey;
        return;
      }

      const threshold = scrollTop + Math.min(140, scroller.clientHeight * 0.24);
      let current = cachedOffsets[0].key;
      for (let i = 0; i < cachedOffsets.length; i++) {
        if (cachedOffsets[i].top <= threshold) {
          current = cachedOffsets[i].key;
        } else {
          break;
        }
      }
      if (activeSection !== current) {
        activeSection = current;
      }
    };

    const onScroll = () => {
      if (!rafId) rafId = requestAnimationFrame(updateActive);
    };
    const onResize = () => { cacheDirty = true; };

    scroller.addEventListener('scroll', onScroll, { passive: true });
    window.addEventListener('resize', onResize, { passive: true });
    // 初始化时对齐一次当前视口位置
    rafId = requestAnimationFrame(updateActive);

    return () => {
      scroller.removeEventListener('scroll', onScroll);
      window.removeEventListener('resize', onResize);
      ro?.disconnect();
      if (rafId) cancelAnimationFrame(rafId);
    };
  });

  $effect(() => {
    if (!loading && pendingScrollTarget && scrollEl) {
      const t = pendingScrollTarget;
      pendingScrollTarget = null;
      requestAnimationFrame(() => scrollToSection(t, true));
    }
  });

  const settingsBackHandler = () => {
    handleBack();
    return true;
  };

  $effect(() => {
    if (appStore.activeTab === 'settings') {
      appStore.backHandler = settingsBackHandler;
    }
  });

  let dlPollInFlight = false;
  const shouldPollDownloaders = $derived(
    isAdmin &&
      !loading &&
      appStore.activeTab === 'settings' &&
      (activeSection === 'downloaders' || activeSubPanel?.kind === 'downloader_detail')
  );

  async function pollDownloaderStatusesSilent() {
    if (!shouldPollDownloaders || dlPollInFlight || savingDl || Boolean(updatingDlEngine) || Boolean(uninstallingDlEngine) || typeof document === 'undefined' || document.hidden) return;
    dlPollInFlight = true;
    try {
      await loadDownloaderStatuses();
    } finally {
      dlPollInFlight = false;
    }
  }

  function onSettingsVisChange() {
    if (!document.hidden && shouldPollDownloaders) void pollDownloaderStatusesSilent();
  }

  $effect(() => {
    if (!shouldPollDownloaders) return;
    const timer = setInterval(() => {
      void pollDownloaderStatusesSilent();
    }, 5000);
    return () => clearInterval(timer);
  });

  onMount(() => {
    appStore.backHandler = settingsBackHandler;
    loadAll();
    document.addEventListener('visibilitychange', onSettingsVisChange);
  });

  onDestroy(() => {
    settingsDestroyed = true;
    if (uiDirty && snapReady) {
      appStore.applyUi(savedUi);
    }
    appStore.loginPreviewActive = false;
    if (appStore.activeTab !== 'files') appStore.bottomBarActive = false;
    if (appStore.backHandler === settingsBackHandler) appStore.backHandler = null;
    clearTimeout(bannerTimer);
    for (const t of Object.values(dlStageTimers)) clearTimeout(t);
    document.removeEventListener('visibilitychange', onSettingsVisChange);
  });
</script>

<svelte:window
  onkeydown={(e) => {
    if (e.defaultPrevented) return;
    if (e.key === 'Escape' && appStore.activeTab === 'settings') {
      if (testResult || loginPreviewOpen || dlActionConfirm || showXunleiLoginModal || hostDirPicker || activeSubPanel) {
        e.preventDefault();
        handleBack();
      }
    }
  }}
/>

<div class="relative flex h-full min-h-0 w-full flex-col overflow-hidden {loginPreviewOpen ? 'invisible pointer-events-none' : ''}">
  <!-- 统一顶部固定栏（PC 与移动端一致，支持返回文件列表） -->
  <header class="glass-toolbar k-view-enter shrink-0 pt-[env(safe-area-inset-top,0px)] {isScrolled ? 'is-scrolled' : ''}">
    <div class="mx-auto flex h-13 w-full max-w-[1920px] items-center justify-between gap-2 px-3 sm:px-6 lg:px-10 2xl:px-12">
      <div class="flex min-w-0 items-center gap-2">
        <button
          type="button"
          onclick={() => (appStore.activeTab = 'files')}
          class="k-tap -ml-1 flex h-9 w-9 shrink-0 items-center justify-center rounded-full hover:bg-black/8 dark:hover:bg-white/10"
          title={appStore.t('common.back')}
          aria-label={appStore.t('common.back')}
        >
          <svg viewBox="0 0 24 24" width="20" height="20" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M19 12H5M12 19l-7-7 7-7" /></svg>
        </button>
        <h1 class="shrink-0 text-[16.5px] font-semibold leading-tight tracking-tight">{pageTitle}</h1>
        {#if activeNavLabel}
          <span class="hidden text-xs opacity-30 sm:inline">/</span>
          <span class="hidden truncate rounded-full bg-black/[0.045] px-2.5 py-0.5 text-[12px] font-medium opacity-80 sm:inline-block dark:bg-white/[0.07]">{activeNavLabel}</span>
        {/if}
      </div>
    </div>

    <!-- 移动端固定横向分区胶囊导航（与右侧滚动双向联动，不随滚动消失） -->
    <div
      bind:this={mobileNavEl}
      class="no-scrollbar flex items-center gap-1.5 overflow-x-auto px-3 pb-2.5 pt-1 sm:px-6 lg:hidden"
    >
      {#each navItems as item (item.key)}
        <button
          type="button"
          data-nav-key={item.key}
          onclick={() => selectNav(item.key)}
          class="k-tap relative flex h-8 shrink-0 items-center gap-1.5 whitespace-nowrap rounded-lg px-3 text-[12px] transition {activeSection === item.key
            ? 'bg-[var(--accent)] font-semibold text-white shadow-sm'
            : 'bg-black/[0.045] opacity-75 hover:bg-black/[0.07] hover:opacity-100 dark:bg-white/[0.065] dark:hover:bg-white/[0.10]'}"
        >
          <span>{item.label}</span>
          {#if dirtySectionKeys.has(item.key)}
            <span class="h-1.5 w-1.5 rounded-full {activeSection === item.key ? 'bg-white' : 'bg-[var(--accent)]'}"></span>
          {/if}
        </button>
      {/each}
    </div>
  </header>

  {#if banner}
    <div
      use:portal
      class="k-toast k-anim-rise pointer-events-none fixed left-1/2 z-[125] max-w-[calc(100vw-2rem)] -translate-x-1/2 {banner.kind === 'err' ? 'k-toast-err' : 'k-toast-ok'}"
      style="top: calc(0.85rem + env(safe-area-inset-top, 0px));"
    >{banner.text}</div>
  {/if}

  {#if loading}
    <div class="pointer-events-none fixed inset-0 z-10 flex items-center justify-center">
      <ActivitySpinner class="h-7 w-7 opacity-75" label={appStore.t('app.loading')} />
    </div>
  {:else}
    <!-- 主体双栏：桌面端左侧目录固定不动，右侧内容独立丝滑滚动 -->
    <div class="mx-auto flex min-h-0 w-full max-w-[1280px] flex-1 overflow-hidden px-3 sm:px-6 lg:gap-7 lg:px-8">
      <!-- 桌面端左侧固定导航（无框悬浮玻璃轨道，滚动高亮实时跟随） -->
      <aside class="k-view-enter hidden min-h-0 w-[212px] shrink-0 flex-col border-r border-[var(--border-subtle)] py-4 pr-3 lg:flex">
        <div class="flex max-h-full flex-col gap-0.5 overflow-y-auto">
          {#each navItems as item (item.key)}
            <button
              type="button"
              onclick={() => selectNav(item.key)}
              class="k-tap relative flex items-center justify-between gap-2 rounded-lg px-2.5 py-2 text-left text-[13px] transition {activeSection === item.key
                ? 'bg-[var(--surface-active)] font-semibold text-[var(--text-primary)]'
                : 'text-[var(--text-secondary)] hover:bg-[var(--surface-hover)] hover:text-[var(--text-primary)]'}"
            >
              <span
                class="absolute top-2.5 bottom-2.5 left-1 w-[3px] rounded-full bg-[var(--accent)] transition-[transform,opacity] duration-200 {activeSection === item.key ? 'scale-y-100 opacity-100' : 'scale-y-0 opacity-0'}"
              ></span>
              <span class="flex min-w-0 items-center gap-2.5 pl-1.5">
                <svg viewBox="0 0 24 24" width="15" height="15" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round" class="shrink-0 opacity-85" aria-hidden="true">
                  {#if item.key === 'directory'}
                    <path d="M3 7a2 2 0 0 1 2-2h4l2 2h8a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2Z" />
                  {:else if item.key === 'webdav'}
                    <circle cx="12" cy="12" r="9" /><path d="M3.6 9h16.8M3.6 15h16.8M12 3a14 14 0 0 1 0 18M12 3a14 14 0 0 0 0 18" />
                  {:else if item.key === 'shares'}
                    <circle cx="18" cy="5" r="2.5" /><circle cx="6" cy="12" r="2.5" /><circle cx="18" cy="19" r="2.5" /><path d="m8.3 13.3 7.4 4.4M15.7 6.3l-7.4 4.4" />
                  {:else if item.key === 'account'}
                    <circle cx="12" cy="8" r="4" /><path d="M5 20a7 7 0 0 1 14 0" />
                  {:else if item.key === 'downloaders'}
                    <path d="M12 4v11m0 0-4-4m4 4 4-4M4 19h16" />
                  {:else if item.key === 'ui'}
                    <circle cx="12" cy="12" r="9" /><circle cx="9.5" cy="9.5" r="1" fill="currentColor" /><circle cx="14.5" cy="9.5" r="1" fill="currentColor" /><circle cx="15" cy="14" r="1" fill="currentColor" /><path d="M9 14.5a3 3 0 0 0 3 2.5" />
                  {:else}
                    <circle cx="12" cy="12" r="9" /><path d="M12 16v-4m0-4h.01" />
                  {/if}
                </svg>
                <span class="truncate">{item.label}</span>
                {#if dirtySectionKeys.has(item.key)}
                  <span class="h-1.5 w-1.5 shrink-0 rounded-full bg-[var(--accent)]" title={appStore.lang === 'en' ? 'Unsaved changes' : appStore.lang === 'zh-tw' ? '有未儲存的變更' : '有未保存更改'}></span>
                {/if}
              </span>
              {#if item.badge}
                <span class="max-w-20 shrink-0 truncate rounded-full bg-black/[0.045] px-2 py-0.5 text-[10.5px] font-normal tabular-nums opacity-70 dark:bg-white/[0.08]">{item.badge}</span>
              {/if}
            </button>
          {/each}
        </div>
      </aside>

      <!-- 右侧独立丝滑滚动内容区 -->
      <div
        bind:this={scrollEl}
        onscroll={(e) => { isScrolled = e.currentTarget.scrollTop > 4; }}
        class="k-settings-scroll min-h-0 min-w-0 flex-1 overflow-x-hidden overflow-y-auto py-4 pr-0.5 pb-28 sm:pr-1"
      >
        <div bind:this={scrollInnerEl} class="min-w-0 space-y-5">
        {#if isAdmin}
          <!-- 1. 存储目录 -->
          <div id="sec-directory" class="scroll-mt-16 lg:scroll-mt-5">
            <section class="glass-panel k-settings-card space-y-3.5 rounded-2xl p-5 sm:p-6">
              <div class="flex items-center justify-between gap-2">
                <h2 class="text-sm font-semibold">{appStore.lang === 'en' ? 'Storage Directory' : appStore.lang === 'zh-tw' ? '儲存目錄' : '存储目录'}</h2>
              </div>
              <div class="space-y-1.5 text-xs">
                <span class="opacity-65">{appStore.t('settings.serverRootDir')}</span>
                <div class="flex gap-2">
                  <input
                    bind:value={rootDir}
                    placeholder="/mnt/data"
                    class="k-input min-w-0 flex-1 rounded-2xl px-3.5 py-2.5"
                  />
                  <button
                    type="button"
                    onclick={() => openHostDirPicker(rootDir, (picked) => (rootDir = picked))}
                    class="k-pill k-tap h-10 shrink-0 rounded-2xl bg-black/[0.05] px-3.5 font-medium hover:bg-black/[0.08] dark:bg-white/[0.08] dark:hover:bg-white/[0.12]"
                  >{appStore.t('settings.browseChoose')}</button>
                </div>
              </div>
            </section>
          </div>

          <!-- 2. WebDAV（精简摘要卡 + 二级参数抽屉） -->
          <div id="sec-webdav" class="scroll-mt-16 lg:scroll-mt-5">
            <section class="glass-panel k-settings-card min-w-0 space-y-3.5 overflow-hidden rounded-2xl p-5 sm:p-6">
              <div class="flex flex-nowrap items-center justify-between gap-2">
                <div class="flex min-w-0 flex-1 flex-nowrap items-center gap-2">
                  <h2 class="shrink-0 text-sm font-semibold">{appStore.t('settings.webdavTitle')}</h2>
                  <span
                    class="k-pill max-w-[55%] truncate h-5 rounded-full px-2.5 text-[11px] font-medium {davStatus.running
                      ? 'bg-emerald-500/15 text-emerald-500 dark:text-emerald-400'
                      : davStatus.enabled
                        ? 'bg-red-500/15 text-red-400'
                        : 'bg-black/[0.05] opacity-70 dark:bg-white/[0.08]'}"
                  >
                    {davStatus.running ? appStore.t('webdav.running') : davStatus.message || appStore.t('webdav.stopped')}
                  </span>
                </div>
                <label class="flex shrink-0 cursor-pointer items-center gap-2.5 text-xs font-medium">
                  <span class="opacity-75">{appStore.t('settings.webdavEnable')}</span>
                  <span class="relative inline-flex items-center">
                    <input type="checkbox" bind:checked={davEnabled} class="peer sr-only" />
                    <span class="h-5 w-9 rounded-full bg-black/15 transition-colors duration-200 peer-checked:bg-[var(--accent)] dark:bg-white/20"></span>
                    <span class="pointer-events-none absolute left-0.5 top-0.5 h-4 w-4 rounded-full bg-white shadow-xs transition-transform duration-200 peer-checked:translate-x-4"></span>
                  </span>
                </label>
              </div>

              <!-- 固定高度摘要入口（融合连接地址与一键复制，异步加载零跳动） -->
              <div class="flex items-center gap-2">
                <button
                  type="button"
                  onclick={() => (activeSubPanel = { kind: 'webdav_config' })}
                  class="k-tap flex h-[60px] min-w-0 flex-1 items-center justify-between gap-3 rounded-2xl bg-black/[0.03] px-4 text-left text-xs transition-colors hover:bg-black/[0.055] dark:bg-white/[0.04] dark:hover:bg-white/[0.07]"
                >
                  <div class="min-w-0 flex-1">
                    <div class="truncate font-medium">{appStore.lang === 'en' ? 'Connection, Port & Credentials' : appStore.lang === 'zh-tw' ? '掛載目錄、連接埠與帳號憑證' : '挂载目录、端口与账号凭据'}</div>
                    <div class="mt-0.5 truncate font-mono text-[11px] {davEnabled && davUrl ? 'text-[var(--accent)] opacity-90' : 'opacity-55'}">
                      {davEnabled && davUrl
                        ? davUrl
                        : `:${davPort} · ${davReadonly ? appStore.t('settings.permReadonly') : appStore.t('settings.permRw')} · ${davUsername || 'webdav'}`}
                    </div>
                  </div>
                  <svg viewBox="0 0 24 24" width="16" height="16" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" class="shrink-0 opacity-45"><path d="m9 18 6-6-6-6" /></svg>
                </button>
                <button
                  type="button"
                  disabled={!davEnabled || !davUrl}
                  onclick={() => copyAndToast(davUrl)}
                  class="k-pill k-tap flex h-[60px] shrink-0 items-center justify-center rounded-2xl bg-[var(--accent-15)] px-3.5 text-xs font-medium text-[var(--accent)] transition-opacity hover:bg-[var(--accent-25)] disabled:pointer-events-none disabled:opacity-35"
                >{appStore.t('common.copy')}</button>
              </div>
            </section>
          </div>
        {/if}

        <!-- 3. 分享管理（固定高度摘要卡片，避免列表撑高与刷新跳动；点击进入二级独立管理抽屉） -->
        <div id="sec-shares" class="scroll-mt-16 lg:scroll-mt-5">
          <section class="glass-panel k-settings-card space-y-3.5 rounded-2xl p-5 sm:p-6">
            <div class="flex items-center justify-between gap-2">
              <div class="flex items-center gap-2">
                <h2 class="text-sm font-semibold">{appStore.t('share.navTitle')}</h2>
                <span class="k-pill h-5 rounded-full bg-black/[0.05] px-2 text-[10.5px] tabular-nums opacity-70 dark:bg-white/[0.08]">
                  {sharesLoading && myShares.length === 0 ? '…' : myShares.length}
                </span>
              </div>
              <button
                type="button"
                onclick={() => { shareSearchQuery = ''; activeSubPanel = { kind: 'shares_manage' }; }}
                class="k-pill k-tap h-7 rounded-full bg-black/[0.05] px-3 text-xs font-medium hover:bg-black/[0.08] dark:bg-white/[0.08] dark:hover:bg-white/[0.12]"
              >{appStore.lang === 'en' ? 'Manage' : appStore.lang === 'zh-tw' ? '管理全部' : '管理全部'}</button>
            </div>

            <button
              type="button"
              onclick={() => { shareSearchQuery = ''; activeSubPanel = { kind: 'shares_manage' }; }}
              class="k-tap flex h-[62px] w-full items-center justify-between gap-3 rounded-2xl bg-black/[0.03] px-3.5 text-left text-xs transition hover:bg-black/[0.055] dark:bg-white/[0.04] dark:hover:bg-white/[0.07]"
            >
              <div class="min-w-0 flex-1">
                {#if sharesLoading && myShares.length === 0}
                  <div class="flex items-center gap-2 font-medium opacity-75">
                    <ActivitySpinner class="h-3.5 w-3.5 shrink-0" />
                    <span class="truncate">{appStore.t('app.loading')}</span>
                  </div>
                  <div class="mt-0.5 truncate text-[11px] opacity-50">
                    {appStore.lang === 'en' ? 'View, copy, update expiry or revoke links' : appStore.lang === 'zh-tw' ? '檢視、複製、改期或批次取消外鏈分享' : '查看、复制、改期或批量取消外链分享'}
                  </div>
                {:else if myShares.length === 0}
                  <div class="truncate font-medium opacity-75">{appStore.t('share.empty')}</div>
                  <div class="mt-0.5 truncate text-[11px] opacity-50">
                    {appStore.lang === 'en' ? 'Created share links will appear here' : appStore.lang === 'zh-tw' ? '在檔案管理建立分享連結後會顯示於此' : '在文件管理创建分享链接后会显示在这里'}
                  </div>
                {:else}
                  {@const totalShareDownloads = myShares.reduce((acc, s) => acc + Number(s.download_count ?? s.downloads ?? 0), 0)}
                  {@const permanentSharesCount = myShares.filter((s) => !s.expires_at || s.expires_at <= 0).length}
                  {@const latestName = myShares[0].filename || myShares[0].name || myShares[0].rel_path || myShares[0].path || appStore.t('settings.unknownFile')}
                  <div class="truncate font-medium">
                    {#if myShares.length === 1}
                      {latestName}
                    {:else if appStore.lang === 'en'}
                      {latestName} & {myShares.length - 1} more
                    {:else if appStore.lang === 'zh-tw'}
                      {latestName} 等 {myShares.length} 個分享
                    {:else}
                      {latestName} 等 {myShares.length} 个分享
                    {/if}
                  </div>
                  <div class="mt-0.5 truncate text-[11px] opacity-55 tabular-nums">
                    {#if appStore.lang === 'en'}
                      {permanentSharesCount} permanent · {myShares.length - permanentSharesCount} timed · {totalShareDownloads} downloads
                    {:else if appStore.lang === 'zh-tw'}
                      永久 {permanentSharesCount} · 限時 {myShares.length - permanentSharesCount} · 累計下載 {totalShareDownloads} 次
                    {:else}
                      永久 {permanentSharesCount} · 限时 {myShares.length - permanentSharesCount} · 累计下载 {totalShareDownloads} 次
                    {/if}
                  </div>
                {/if}
              </div>
              <svg viewBox="0 0 24 24" width="16" height="16" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" class="shrink-0 opacity-45"><path d="m9 18 6-6-6-6" /></svg>
            </button>
          </section>
        </div>

        <!-- 4. 账号管理（单卡汇总 + 二级修改密码/新建成员/成员权限面板） -->
        <div id="sec-account" class="scroll-mt-16 lg:scroll-mt-5">
          <section class="glass-panel k-settings-card space-y-4 rounded-2xl p-5 sm:p-6">
            <div class="flex flex-wrap items-center justify-between gap-3">
              <div class="flex min-w-0 items-center gap-3">
                <UserAvatar role={appStore.user?.role} size="lg" />
                <div class="min-w-0">
                  <div class="flex items-center gap-2">
                    <h2 class="truncate text-sm font-semibold">{appStore.user?.username || (isAdmin ? appStore.t('settings.curAdmin') : appStore.t('settings.curMember'))}</h2>
                    <span class="k-pill h-5 rounded-full px-2 text-[10px] font-medium {isAdmin ? 'bg-amber-500/15 text-amber-500' : 'bg-sky-500/15 text-sky-500'}">
                      {isAdmin ? appStore.t('common.admin') : appStore.t('common.member')}
                    </span>
                  </div>
                  <p class="mt-0.5 text-[11px] opacity-60">
                    {isAdmin ? appStore.t('settings.permFullAdmin') : appStore.user?.readonly ? appStore.t('settings.permReadonly') : appStore.t('settings.permRw')}
                  </p>
                </div>
              </div>
              <div class="flex shrink-0 items-center gap-2">
                <button
                  type="button"
                  onclick={() => (activeSubPanel = { kind: 'account_self' })}
                  class="k-pill k-tap flex h-8 shrink-0 items-center gap-1 rounded-full bg-black/[0.05] px-3.5 text-xs font-medium hover:bg-black/[0.08] dark:bg-white/[0.08] dark:hover:bg-white/[0.12]"
                >
                  <span>{appStore.t('settings.changePwBtn')}</span>
                  <svg viewBox="0 0 24 24" width="14" height="14" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" class="opacity-55"><path d="m9 18 6-6-6-6" /></svg>
                </button>
              </div>
            </div>

            {#if isAdmin}
              <div class="flex items-center gap-2 pt-1">
                <button
                  type="button"
                  onclick={() => (activeSubPanel = { kind: 'account_users' })}
                  class="k-tap flex h-[60px] min-w-0 flex-1 items-center justify-between gap-3 rounded-2xl bg-black/[0.03] px-3.5 text-left transition-colors hover:bg-black/[0.055] dark:bg-white/[0.04] dark:hover:bg-white/[0.07]"
                >
                  <div class="flex min-w-0 items-center gap-2.5">
                    <span class="flex h-9 w-9 shrink-0 items-center justify-center rounded-xl bg-[var(--accent-15)] text-[var(--accent)]">
                      <svg viewBox="0 0 24 24" width="18" height="18" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round">
                        <path d="M16 21v-2a4 4 0 0 0-4-4H6a4 4 0 0 0-4 4v2" />
                        <circle cx="9" cy="7" r="4" />
                        <path d="M22 21v-2a4 4 0 0 0-3-3.87" />
                        <path d="M16 3.13a4 4 0 0 1 0 7.75" />
                      </svg>
                    </span>
                    <div class="min-w-0">
                      <div class="flex items-center gap-1.5">
                        <span class="truncate text-[13px] font-semibold">{appStore.t('settings.userListTitle')}</span>
                        <span class="k-pill h-4.5 rounded-full bg-black/[0.06] px-2 text-[10px] font-medium tabular-nums dark:bg-white/10">{managedUsers.length}</span>
                      </div>
                      <p class="truncate text-[11px] opacity-55">
                        {managedUsers.length > 0
                          ? managedUsers.slice(0, 3).map((u) => u.username).join(' · ') + (managedUsers.length > 3 ? ` +${managedUsers.length - 3}` : '')
                          : appStore.t('app.loading')}
                      </p>
                    </div>
                  </div>
                  <svg viewBox="0 0 24 24" width="16" height="16" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" class="shrink-0 opacity-45"><path d="m9 18 6-6-6-6" /></svg>
                </button>
                <button
                  type="button"
                  onclick={() => (activeSubPanel = { kind: 'account_create' })}
                  class="k-pill k-tap flex h-[60px] shrink-0 items-center justify-center rounded-2xl bg-[var(--accent-15)] px-3.5 text-xs font-medium text-[var(--accent)] hover:bg-[var(--accent-25)]"
                >+ {appStore.t('settings.createUserTitle')}</button>
              </div>
            {/if}
          </section>
        </div>

        {#if isAdmin}
          <!-- 5. 下载器调用设置（2×2 精简概览卡 + 二级参数与安装抽屉） -->
          <div id="sec-downloaders" class="scroll-mt-16 lg:scroll-mt-5">
            <section class="glass-panel k-settings-card min-w-0 space-y-4 overflow-hidden rounded-2xl p-5 sm:p-6">
              <div class="flex flex-nowrap items-center justify-between gap-2">
                <div class="flex min-w-0 flex-1 flex-nowrap items-center gap-2">
                  <h2 class="shrink-0 text-sm font-semibold">{appStore.t('settings.dlManageTitle')}</h2>
                  {#if rootDir}
                    <code class="min-w-0 truncate rounded-lg bg-black/[0.05] px-2 py-0.5 font-mono text-[11px] opacity-65 dark:bg-white/[0.08]">{rootDir}</code>
                  {/if}
                </div>
                <div class="flex shrink-0 flex-nowrap items-center gap-1.5">
                  {#if dlUpdatableCount > 0}
                    <span
                      data-dl-updates-banner="true"
                      class="inline-flex h-7.5 shrink-0 items-center gap-1 whitespace-nowrap rounded-full bg-amber-500/15 px-2.5 text-[11px] font-semibold text-amber-600 ring-1 ring-amber-500/35 dark:bg-amber-400/15 dark:text-amber-300 dark:ring-amber-400/35"
                    >
                      <span class="h-1.5 w-1.5 animate-pulse rounded-full bg-amber-500 dark:bg-amber-300"></span>
                      <span>{appStore.t('settings.dlUpdatesFound', { n: dlUpdatableCount })}</span>
                    </span>
                  {/if}
                  <button
                    type="button"
                    onclick={() => void checkDownloaderVersions()}
                    disabled={checkingDlVersions}
                    class="k-pill k-tap h-7.5 shrink-0 whitespace-nowrap rounded-full bg-black/[0.05] px-3 text-[11px] font-medium hover:bg-black/[0.09] disabled:opacity-50 dark:bg-white/[0.08] dark:hover:bg-white/[0.12]"
                  >{checkingDlVersions ? appStore.t('settings.checkingUpdate') : appStore.t('settings.checkUpdate')}</button>
                </div>
              </div>

              <div class="grid min-w-0 gap-2.5 sm:grid-cols-2">
                {#each [
                  { id: 'qb' as const, name: 'qBittorrent', tag: appStore.t('dl.protoBt'), enabled: qbEnabled, st: qbSt },
                  { id: 'aria2' as const, name: 'aria2', tag: appStore.t('settings.a2Tag'), enabled: aria2Enabled, st: a2St },
                  { id: 'transmission' as const, name: 'Transmission', tag: 'BT / PT', enabled: trEnabled, st: trSt },
                  { id: 'xunlei' as const, name: appStore.t('dl.engineXunlei'), tag: appStore.t('settings.xunleiTag'), enabled: xlEnabled, st: xlSt },
                ] as card (card.id)}
                  {@const stg = dlStageLabel(card.id)}
                  {@const hasUpd = Boolean(card.st?.installed && dlVersions[card.id]?.has_update)}
                  <div class="flex min-w-0 flex-col justify-between gap-3 rounded-2xl p-4 text-xs transition-[background-color,box-shadow] duration-200 {hasUpd ? 'ring-1.5 ring-amber-500/50 dark:ring-amber-400/45' : ''} {card.enabled ? 'bg-[var(--accent-10)]' : 'bg-black/[0.03] hover:bg-black/[0.045] dark:bg-white/[0.04] dark:hover:bg-white/[0.06]'}">
                    <div class="flex flex-nowrap items-center justify-between gap-2">
                      <div class="flex min-w-0 flex-nowrap items-center gap-1.5 overflow-hidden">
                        <span class="shrink-0 text-[13.5px] font-semibold">{card.name}</span>
                        <span class="shrink-0 rounded-full bg-black/[0.06] px-2 py-0.5 text-[10px] opacity-65 dark:bg-white/[0.10]">{card.tag}</span>
                        {#if stg}
                          <span class="inline-flex max-w-[52%] shrink-0 items-center gap-1 truncate rounded-full px-2 py-0.5 text-[10px] font-medium {stg.cls}">
                            {#if stg.spinning}
                              <ActivitySpinner class="h-3 w-3 shrink-0" />
                            {/if}
                            <span class="truncate">{stg.text}</span>
                          </span>
                        {:else if hasUpd}
                          <span class="inline-flex max-w-[52%] shrink-0 items-center gap-1 truncate rounded-full bg-amber-500/15 px-2 py-0.5 text-[10px] font-semibold text-amber-600 ring-1 ring-amber-500/35 dark:bg-amber-400/15 dark:text-amber-300 dark:ring-amber-400/35">
                            <span class="h-1.5 w-1.5 shrink-0 animate-pulse rounded-full bg-amber-500 dark:bg-amber-300"></span>
                            <span class="truncate">{appStore.t('settings.dlNewVerBadge', { ver: dlVersions[card.id]?.latest_version || '' })}</span>
                          </span>
                        {/if}
                      </div>
                      <label class="relative inline-flex shrink-0 cursor-pointer items-center">
                        <input
                          type="checkbox"
                          checked={card.enabled}
                          disabled={dlInstallStage[card.id] === 'installing' || dlInstallStage[card.id] === 'starting' || dlInstallStage[card.id] === 'updating'}
                          onchange={(e) => onToggleDownloader(card.id, (e.currentTarget as HTMLInputElement).checked)}
                          class="peer sr-only"
                        />
                        <span class="h-5 w-9 rounded-full bg-black/15 transition-colors peer-checked:bg-[var(--accent)] peer-disabled:opacity-45 dark:bg-white/20"></span>
                        <span class="pointer-events-none absolute left-0.5 top-0.5 h-4 w-4 rounded-full bg-white shadow-xs transition-transform peer-checked:translate-x-4"></span>
                      </label>
                    </div>

                    <div class="space-y-2">
                      {#if card.id === 'xunlei'}
                        <div class="flex h-10 min-w-0 items-center justify-between gap-2 rounded-xl bg-black/[0.035] px-3 dark:bg-white/[0.05]">
                          {#if xlEnabled && xunleiAuth?.logged_in}
                            <div class="flex min-w-0 flex-1 items-center gap-2">
                              {#if xunleiAuth.avatar}
                                <img src={xunleiAuth.avatar} referrerpolicy="no-referrer" alt={xunleiAuth.account || appStore.t('dl.engineXunlei')} class="h-6 w-6 shrink-0 rounded-full object-cover" />
                              {:else}
                                <div class="flex h-6 w-6 shrink-0 items-center justify-center rounded-full bg-[var(--accent)]/15 text-[10.5px] font-semibold text-[var(--accent)]">{(xunleiAuth.account || 'X').slice(0, 1)}</div>
                              {/if}
                              <div class="flex min-w-0 flex-1 items-center gap-1.5">
                                <span class="truncate text-[11.5px] font-medium">{xunleiAuth.account || appStore.t('settings.xunleiUser')}</span>
                                {#if xunleiAuth.vip_label}
                                  <span class="shrink-0 rounded bg-amber-500/15 px-1.5 py-0.5 text-[9.5px] font-medium text-amber-600 dark:text-amber-400">{xunleiAuth.vip_label}</span>
                                {/if}
                              </div>
                            </div>
                            <button
                              type="button"
                              onclick={askXunleiLogout}
                              disabled={loggingOutXunlei}
                              class="k-pill k-tap h-6 shrink-0 rounded-full bg-red-500/12 px-2.5 text-[10.5px] font-medium text-red-600 transition hover:bg-red-500/20 disabled:opacity-45 dark:text-red-400"
                            >{loggingOutXunlei ? appStore.t('settings.loggingOut') : appStore.t('settings.logoutShort')}</button>
                          {:else if xlEnabled && (loadingXunleiAuth || (!xunleiAuthLoaded && (dlEngineLoading['xunlei'] || !xlSt || xlSt?.running)))}
                            <span class="inline-flex items-center gap-1.5 text-[11px] opacity-60">
                              <ActivitySpinner class="h-3 w-3" />
                              {appStore.t('settings.checkingAccount')}
                            </span>
                          {:else if xlEnabled && xlSt?.running}
                            <span class="truncate text-[11px] opacity-65">{appStore.t('settings.notLoggedIn')}</span>
                            <button
                              type="button"
                              onclick={openXunleiLoginModal}
                              class="k-pill k-tap h-6 shrink-0 rounded-full bg-[var(--accent)] px-3 text-[10.5px] font-medium text-white shadow-xs transition hover:brightness-110"
                            >{appStore.t('auth.login')}</button>
                          {:else}
                            <span class="truncate text-[11px] opacity-55">{appStore.t('settings.notLoggedIn')}</span>
                            <span class="shrink-0 text-[10.5px] opacity-45">{appStore.t('auth.login')}</span>
                          {/if}
                        </div>
                      {/if}

                      <div class="flex h-9 w-full items-center gap-1.5 rounded-xl {hasUpd ? 'bg-amber-500/[0.08] ring-1 ring-amber-500/30 dark:bg-amber-400/[0.08] dark:ring-amber-400/30' : 'bg-black/[0.035] dark:bg-white/[0.05]'} px-2.5">
                        <button
                          type="button"
                          onclick={() => (activeSubPanel = { kind: 'downloader_detail', engine: card.id })}
                          class="k-tap flex min-w-0 flex-1 items-center justify-between gap-2 rounded-lg px-0.5 py-0.5 text-left transition-colors hover:opacity-100"
                        >
                          <div class="min-w-0 truncate text-[11px]">
                            {#if !card.st && dlEngineLoading[card.id]}
                              <span class="opacity-70">{appStore.t('settings.checkingStatus')}</span>
                            {:else}
                              <span class="font-mono opacity-75">{card.st?.installed_version ? `v${card.st.installed_version}` : card.st?.installed ? appStore.t('settings.installedTag') : appStore.t('settings.notInstalledTag')}</span>
                              {#if hasUpd}
                                <span class="mx-1 opacity-45">→</span><span class="font-mono font-semibold text-amber-600 dark:text-amber-300">v{dlVersions[card.id]?.latest_version}</span>
                              {:else if dlVersions[card.id]?.latest_version && card.st?.installed_version}
                                <span class="mx-1 opacity-45">·</span><span class="text-emerald-600 dark:text-emerald-400">{appStore.t('settings.dlLatestBadge')}</span>
                              {/if}
                            {/if}
                          </div>
                          {#if !hasUpd}
                            <span class="flex shrink-0 items-center gap-0.5 text-[11px] font-medium text-[var(--accent)]">
                              <span>{appStore.t('settings.paramsBtn')}</span>
                              <svg viewBox="0 0 24 24" width="13" height="13" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round"><path d="m9 18 6-6-6-6" /></svg>
                            </span>
                          {/if}
                        </button>
                        {#if hasUpd}
                          <button
                            type="button"
                            disabled={updatingDlEngine === card.id || uninstallingDlEngine === card.id}
                            onclick={() => askInstallOrUpdateDownloader(card.id, true)}
                            class="k-pill k-tap h-6.5 shrink-0 rounded-full bg-[var(--accent)] px-2.5 text-[10.5px] font-semibold text-white shadow-xs transition hover:brightness-110 disabled:opacity-45"
                          >{updatingDlEngine === card.id ? appStore.t('settings.stUpdating') : appStore.t('settings.dlUpdateNow')}</button>
                          <button
                            type="button"
                            onclick={() => (activeSubPanel = { kind: 'downloader_detail', engine: card.id })}
                            class="k-tap flex h-6.5 shrink-0 items-center gap-0.5 rounded-full px-1.5 text-[11px] font-medium text-[var(--accent)] hover:bg-black/5 dark:hover:bg-white/10"
                            title={appStore.t('settings.paramsBtn')}
                          >
                            <svg viewBox="0 0 24 24" width="13" height="13" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round"><path d="m9 18 6-6-6-6" /></svg>
                          </button>
                        {/if}
                      </div>
                    </div>
                  </div>
                {/each}
              </div>

              {#if testResult}
                <div
                  use:portal
                  use:backdropClose={() => (testResult = null)}
                  role="dialog"
                  aria-modal="true"
                  tabindex="-1"
                  class="fixed inset-0 z-[92] flex items-center justify-center bg-black/50 p-4"
                >
                  <div
                    role="presentation"
                    class="glass-float k-anim-modal w-full max-w-[400px] overflow-hidden rounded-2xl shadow-lg"
                  >
                    <div class="flex items-center justify-between gap-3 px-4 py-3">
                      <h3 class="text-sm font-semibold">{appStore.t('settings.testConn')}</h3>
                      <button
                        type="button"
                        onclick={() => (testResult = null)}
                        aria-label={appStore.t('common.close')}
                        class="k-tap flex h-7 w-7 items-center justify-center rounded-full bg-black/[0.06] text-xs opacity-75 hover:opacity-100 dark:bg-white/10"
                      >✕</button>
                    </div>
                    <div class="space-y-2 px-4 pb-4 text-xs">
                      {#if testResult.qbittorrent}
                        <div class="flex items-start gap-2 rounded-xl bg-black/[0.04] px-3 py-2 dark:bg-white/[0.05]">
                          <span class="mt-1 h-2 w-2 shrink-0 rounded-full {testResult.qbittorrent.ok ? 'bg-emerald-500' : 'bg-red-500'}"></span>
                          <div class={testResult.qbittorrent.ok ? 'text-emerald-600 dark:text-emerald-400' : 'text-red-500 dark:text-red-400'}>
                            <span class="font-medium">qBittorrent:</span> {testResult.qbittorrent.ok ? appStore.t('settings.connOk', { msg: testResult.qbittorrent.message }) : appStore.t('settings.connFail', { msg: appStore.err(testResult.qbittorrent.message) })}
                          </div>
                        </div>
                      {/if}
                      {#if testResult.aria2}
                        <div class="flex items-start gap-2 rounded-xl bg-black/[0.04] px-3 py-2 dark:bg-white/[0.05]">
                          <span class="mt-1 h-2 w-2 shrink-0 rounded-full {testResult.aria2.ok ? 'bg-emerald-500' : 'bg-red-500'}"></span>
                          <div class={testResult.aria2.ok ? 'text-emerald-600 dark:text-emerald-400' : 'text-red-500 dark:text-red-400'}>
                            <span class="font-medium">aria2:</span> {testResult.aria2.ok ? appStore.t('settings.connOk', { msg: testResult.aria2.message }) : appStore.t('settings.connFail', { msg: appStore.err(testResult.aria2.message) })}
                          </div>
                        </div>
                      {/if}
                      {#if testResult.transmission}
                        <div class="flex items-start gap-2 rounded-xl bg-black/[0.04] px-3 py-2 dark:bg-white/[0.05]">
                          <span class="mt-1 h-2 w-2 shrink-0 rounded-full {testResult.transmission.ok ? 'bg-emerald-500' : 'bg-red-500'}"></span>
                          <div class={testResult.transmission.ok ? 'text-emerald-600 dark:text-emerald-400' : 'text-red-500 dark:text-red-400'}>
                            <span class="font-medium">Transmission:</span> {testResult.transmission.ok ? appStore.t('settings.connOk', { msg: testResult.transmission.message }) : appStore.t('settings.connFail', { msg: appStore.err(testResult.transmission.message) })}
                          </div>
                        </div>
                      {/if}
                      {#if testResult.xunlei}
                        <div class="flex items-start gap-2 rounded-xl bg-black/[0.04] px-3 py-2 dark:bg-white/[0.05]">
                          <span class="mt-1 h-2 w-2 shrink-0 rounded-full {testResult.xunlei.ok ? 'bg-emerald-500' : 'bg-red-500'}"></span>
                          <div class={testResult.xunlei.ok ? 'text-emerald-600 dark:text-emerald-400' : 'text-red-500 dark:text-red-400'}>
                            <span class="font-medium">{appStore.t('dl.engineXunlei')}:</span> {testResult.xunlei.ok ? appStore.t('settings.connOk', { msg: testResult.xunlei.message }) : appStore.t('settings.connFail', { msg: appStore.err(testResult.xunlei.message) })}
                          </div>
                        </div>
                      {/if}
                    </div>
                  </div>
                </div>
              {/if}

              <div class="flex flex-wrap items-center justify-end gap-2">
                <button
                  type="button"
                  onclick={testDownloaderConnections}
                  disabled={testingDl}
                  class="k-pill k-tap h-8.5 rounded-full bg-black/[0.05] px-4 text-xs font-medium hover:bg-black/[0.09] disabled:opacity-50 dark:bg-white/[0.08] dark:hover:bg-white/[0.12]"
                >{testingDl ? appStore.t('settings.testingConn') : appStore.t('settings.testConn')}</button>

              </div>
            </section>

            <!-- 迅雷居中扫码登录弹窗 -->
            {#if showXunleiLoginModal}
              <div
                use:portal
                use:backdropClose={() => (showXunleiLoginModal = false)}
                role="dialog"
                aria-modal="true"
                tabindex="-1"
                class="fixed inset-0 z-[92] flex items-center justify-center bg-black/60 p-4"
              >
                <div
                  role="presentation"
                  class="glass-float k-anim-modal flex w-full max-w-[420px] flex-col overflow-hidden rounded-xl shadow-lg"
                >
                  <div class="flex items-center justify-between gap-3 px-5 py-3.5">
                    <h3 class="text-sm font-semibold">{appStore.t('settings.xunleiQrTitle')}</h3>
                    <div class="flex items-center gap-1.5">
                      <button
                        type="button"
                        onclick={() => { xunleiIframeKey += 1; void loadXunleiAuthStatus(true); }}
                        class="k-pill k-tap h-7 rounded-full bg-black/[0.06] px-2.5 text-[11px] font-medium hover:bg-black/10 dark:bg-white/10"
                      >{appStore.t('common.refresh')}</button>
                      <button
                        type="button"
                        onclick={() => (showXunleiLoginModal = false)}
                        aria-label={appStore.t('common.close')}
                        class="flex h-7 w-7 items-center justify-center rounded-full bg-black/[0.06] text-xs hover:bg-black/12 dark:bg-white/10 dark:hover:bg-white/20"
                      >✕</button>
                    </div>
                  </div>
                  <div class="flex flex-col items-center justify-center bg-white p-4">
                    <div class="flex h-[min(460px,62dvh)] w-full max-w-[440px] items-center justify-center overflow-hidden rounded-2xl bg-white">
                      {#key xunleiIframeKey}
                        <iframe
                          src="/api/v1/downloads/xunlei/ui/?korafs_qr=1"
                          title={appStore.t('settings.xunleiQrTitle')}
                          class="h-full w-full border-0 bg-white"
                        ></iframe>
                      {/key}
                    </div>
                    <p class="mt-3 text-center text-[11px] text-neutral-500">
                      {appStore.t('settings.xunleiQrHint')}
                    </p>
                  </div>
                </div>
              </div>
            {/if}
          </div>

          <!-- 6. 界面与外观（主卡保留高频主题/语言/透明度 + 四个二级定制菜单） -->
          <div id="sec-ui" class="scroll-mt-16 lg:scroll-mt-5">
            <section class="glass-panel k-settings-card space-y-5 rounded-2xl p-5 sm:p-6">
              <div class="flex items-center justify-between gap-3">
                <h2 class="text-sm font-semibold">{appStore.t('settings.uiSectionTitle')}</h2>
                <div class="flex items-center gap-1.5">
                  <button
                    type="button"
                    onclick={resetUiColors}
                    class="k-pill k-tap h-7.5 shrink-0 rounded-full bg-black/[0.05] px-3 text-[11px] opacity-80 hover:opacity-100 dark:bg-white/[0.08]"
                  >{appStore.t('settings.resetTheme')}</button>

                </div>
              </div>

              <!-- 六大无框主题直选 -->
              <div class="space-y-2.5 text-xs">
                <span class="block font-medium opacity-70">{appStore.t('settings.themePresets')}</span>
                <div class="grid grid-cols-1 gap-2.5 sm:grid-cols-2">
                  {#each THEME_PRESETS as preset (preset.id)}
                    {@const active = (uiDraft.theme_preset || 'carbon_dark') === preset.id}
                    <button
                      type="button"
                      onclick={() => applyThemePreset(preset.id)}
                      class="k-tap group flex items-center gap-3 rounded-2xl p-3 text-left transition-[background-color,box-shadow] duration-200 {active
                        ? 'bg-[var(--accent-14)] shadow-xs'
                        : 'bg-black/[0.03] hover:bg-black/[0.055] dark:bg-white/[0.04] dark:hover:bg-white/[0.07]'}"
                    >
                      <div
                        class="relative flex h-11 w-14 shrink-0 items-center justify-center overflow-hidden p-1.5 transition-transform duration-200 group-hover:scale-[1.03]"
                        style="background: {THEME_BG_PREVIEWS[preset.id] || preset.swatches[1]}; border-radius: 12px;"
                      >
                        <div
                          class="flex h-full w-full items-center justify-center"
                          style="{THEME_SURFACE_PREVIEWS[preset.id] || ''}"
                        >
                          <img src={preset.web_icon} alt={appStore.t(preset.nameKey)} class="h-5 w-5 rounded-md object-cover shadow-xs" />
                        </div>
                      </div>
                      <div class="min-w-0 flex-1 space-y-0.5">
                        <div class="flex items-center gap-1.5">
                          <span class="truncate text-[12.5px] font-semibold">{appStore.t(preset.nameKey)}</span>
                          {#if active}
                            <span class="h-1.5 w-1.5 shrink-0 rounded-full bg-[var(--accent)]"></span>
                          {/if}
                        </div>
                        <div class="truncate text-[10.5px] opacity-60">{appStore.t(preset.subtitleKey)}</div>
                      </div>
                      <div class="flex shrink-0 items-center -space-x-1">
                        {#each preset.swatches as sw}
                          <span class="h-3.5 w-3.5 rounded-full shadow-xs ring-1 ring-black/15 dark:ring-white/20" style="background: {sw};"></span>
                        {/each}
                      </div>
                    </button>
                  {/each}
                </div>
              </div>

              <!-- 语言 & 玻璃透明度并排 -->
              <div class="grid gap-4 text-xs sm:grid-cols-2">
                <div class="space-y-2">
                  <span class="block opacity-70">{appStore.t('settings.langLabel')}</span>
                  <div class="flex flex-wrap gap-1.5">
                    {#each LANG_OPTIONS as langOpt}
                      <button
                        type="button"
                        onclick={() => { uiDraft.language = langOpt.id; previewUi(); }}
                        class="k-pill k-tap h-8 rounded-full px-3.5 font-medium transition-colors {uiDraft.language === langOpt.id
                          ? 'bg-[var(--accent)] text-white shadow-xs'
                          : 'bg-black/[0.045] hover:bg-black/[0.08] dark:bg-white/[0.07]'}"
                      >{langOpt.label}</button>
                    {/each}
                  </div>
                </div>
                <div class="space-y-2">
                  <div class="flex items-center justify-between">
                    <span class="opacity-70">{appStore.t('settings.glassOpacityLabel')}</span>
                    <span class="font-medium tabular-nums opacity-85">{uiDraft.glass_opacity ?? 68}%</span>
                  </div>
                  <input
                    type="range"
                    min="20"
                    max="100"
                    step="2"
                    bind:value={uiDraft.glass_opacity}
                    oninput={() => previewUi()}
                    class="mt-1.5 h-1.5 w-full cursor-pointer accent-[var(--accent)]"
                  />
                </div>
              </div>

              <!-- 四个二级定制菜单项（分组列表风格） -->
              <div class="divide-y divide-black/[0.05] overflow-hidden rounded-2xl bg-black/[0.025] text-xs dark:divide-white/[0.06] dark:bg-white/[0.035]">
                <button
                  type="button"
                  onclick={() => (activeSubPanel = { kind: 'ui_login' })}
                  class="flex w-full items-center justify-between gap-3 px-4 py-3 text-left transition-colors hover:bg-black/[0.04] dark:hover:bg-white/[0.05]"
                >
                  <span class="font-medium">{appStore.t('settings.loginStyle')}</span>
                  <span class="flex items-center gap-1.5 opacity-65">
                    <span>{LOGIN_STYLE_OPTIONS.find((x) => x.id === normalizeLoginStyle(uiDraft.login_style))?.label || LOGIN_STYLE_OPTIONS[0].label}</span>
                    <svg viewBox="0 0 24 24" width="15" height="15" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="m9 18 6-6-6-6" /></svg>
                  </span>
                </button>

                <button
                  type="button"
                  onclick={() => (activeSubPanel = { kind: 'ui_colors' })}
                  class="flex w-full items-center justify-between gap-3 px-4 py-3 text-left transition-colors hover:bg-black/[0.04] dark:hover:bg-white/[0.05]"
                >
                  <span class="font-medium">{appStore.lang === 'en' ? 'Background & Colors' : appStore.lang === 'zh-tw' ? '背景與配色' : '背景与配色'}</span>
                  <span class="flex items-center gap-2 opacity-65">
                    <span class="h-3 w-3 rounded-full shadow-xs" style="background: {uiDraft.accent_color || '#0a84ff'};"></span>
                    <span>{PATTERN_PRESETS.find((x) => x.id === uiDraft.bg_pattern)?.label || PATTERN_PRESETS[0].label}</span>
                    <svg viewBox="0 0 24 24" width="15" height="15" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="m9 18 6-6-6-6" /></svg>
                  </span>
                </button>

                <button
                  type="button"
                  onclick={() => (activeSubPanel = { kind: 'ui_icons' })}
                  class="flex w-full items-center justify-between gap-3 px-4 py-3 text-left transition-colors hover:bg-black/[0.04] dark:hover:bg-white/[0.05]"
                >
                  <span class="font-medium">{appStore.t('settings.iconStyleLabel')}</span>
                  <span class="flex items-center gap-1.5 opacity-65">
                    <span>{ICON_PACK_OPTIONS.find((x) => x.id === uiDraft.icon_pack)?.label || ICON_PACK_OPTIONS[0].label}</span>
                    <svg viewBox="0 0 24 24" width="15" height="15" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="m9 18 6-6-6-6" /></svg>
                  </span>
                </button>

                <button
                  type="button"
                  onclick={() => (activeSubPanel = { kind: 'ui_brand' })}
                  class="flex w-full items-center justify-between gap-3 px-4 py-3 text-left transition-colors hover:bg-black/[0.04] dark:hover:bg-white/[0.05]"
                >
                  <div class="flex items-center gap-2.5">
                    <img src={getEffectiveSiteIcon(uiDraft)} alt="site-icon" class="h-5 w-5 rounded-md object-contain" />
                    <span class="font-medium">{appStore.t('settings.brandSectionTitle')}</span>
                  </div>
                  <span class="flex items-center gap-1.5 opacity-65">
                    <span class="max-w-28 truncate">{uiDraft.site_title || 'KoraFS'}</span>
                    <svg viewBox="0 0 24 24" width="15" height="15" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="m9 18 6-6-6-6" /></svg>
                  </span>
                </button>
              </div>
            </section>
          </div>
        {/if}

        <!-- 7. 关于（单卡汇总 + 开源致谢/免责声明二级面板） -->
        <div id="sec-about" class="scroll-mt-16 lg:scroll-mt-5">
          <section class="glass-panel k-settings-card space-y-4 rounded-2xl p-5 sm:p-6">
            <div class="flex flex-wrap items-center justify-between gap-3">
              <div class="flex min-w-0 items-center gap-3">
                <img src={getEffectiveSiteIcon(appStore.ui)} alt="logo" class="h-11 w-11 shrink-0 object-contain drop-shadow-[0_3px_10px_rgba(0,0,0,0.22)]" />
                <div class="min-w-0">
                  <div class="flex items-center gap-2 text-base font-semibold">
                    <span>KoraFS</span>
                    <span class="k-pill h-5 rounded-full bg-black/[0.05] px-2.5 text-[11px] font-normal opacity-80 dark:bg-white/[0.09]">{appVersion}</span>
                    <a
                      href="https://github.com/88860/korafs"
                      target="_blank"
                      rel="noopener noreferrer"
                      title="GitHub · KoraFS"
                      aria-label="GitHub"
                      class="k-tap inline-flex h-6 w-6 shrink-0 items-center justify-center rounded-full bg-black/[0.05] opacity-75 transition hover:bg-black/12 hover:opacity-100 dark:bg-white/[0.09] dark:hover:bg-white/15"
                    >
                      <svg viewBox="0 0 24 24" width="14" height="14" fill="currentColor" aria-hidden="true">
                        <path d="M12 2C6.477 2 2 6.484 2 12.017c0 4.425 2.865 8.18 6.839 9.504.5.092.682-.217.682-.483 0-.237-.008-.868-.013-1.703-2.782.605-3.369-1.343-3.369-1.343-.454-1.158-1.11-1.466-1.11-1.466-.908-.62.069-.608.069-.608 1.003.07 1.53 1.032 1.53 1.032.892 1.53 2.341 1.088 2.91.832.092-.647.35-1.088.636-1.338-2.22-.253-4.555-1.113-4.555-4.951 0-1.093.39-1.988 1.029-2.688-.103-.253-.446-1.272.098-2.65 0 0 .84-.27 2.75 1.026A9.564 9.564 0 0 1 12 6.844a9.59 9.59 0 0 1 2.504.337c1.909-1.296 2.747-1.027 2.747-1.027.546 1.379.202 2.398.1 2.651.64.7 1.028 1.595 1.028 2.688 0 3.848-2.339 4.695-4.566 4.943.359.309.678.92.678 1.855 0 1.338-.012 2.419-.012 2.747 0 .268.18.58.688.482A10.02 10.02 0 0 0 22 12.017C22 6.484 17.522 2 12 2Z" />
                      </svg>
                    </a>
                  </div>
                  <p class="mt-0.5 truncate text-[11px] opacity-60">{appStore.t('settings.curVersion')} {appVersion}</p>
                </div>
              </div>
              {#if isAdmin}
                <button
                  onclick={checkUpdate}
                  disabled={checkingUpdate || updatingApp}
                  class="k-pill k-tap h-8 shrink-0 rounded-full bg-[var(--accent)] px-4 text-xs font-medium whitespace-nowrap text-white shadow hover:brightness-110 disabled:opacity-50"
                >{checkingUpdate ? appStore.t('settings.checkingUpdate') : appStore.t('settings.checkUpdate')}</button>
              {/if}
            </div>

            {#if updateError}
              <div class="k-anim-rise rounded-2xl bg-red-500/10 p-3 text-xs text-red-500 dark:text-red-400">{updateError}</div>
            {:else if updateInfo}
              {@const safeReleaseUrl = /^https?:\/\//i.test(updateInfo.release_url || '') ? updateInfo.release_url : 'https://github.com/88860/korafs/releases'}
              <div class="k-anim-rise space-y-2 rounded-2xl bg-black/[0.04] p-3 text-xs dark:bg-white/[0.05]">
                <div class="flex flex-wrap items-center justify-between gap-2">
                  <span class="min-w-0 font-medium {updateInfo.has_update ? 'text-[var(--accent)]' : 'text-emerald-600 dark:text-emerald-400'}">
                    {updateInfo.has_update ? appStore.t('settings.hasUpdate', { ver: updateInfo.latest_version }) : appStore.t('settings.isLatest', { ver: updateInfo.current_version })}
                  </span>
                  <div class="flex shrink-0 items-center gap-2.5">
                    <a href={safeReleaseUrl} target="_blank" rel="noopener noreferrer" class="shrink-0 text-[11px] whitespace-nowrap text-[var(--accent)] hover:underline">{appStore.t('settings.viewRelease')}</a>
                    {#if isAdmin && updateInfo.has_update && updateInfo.can_self_update !== false}
                      <button
                        type="button"
                        onclick={applySystemUpdate}
                        disabled={updatingApp}
                        class="k-pill k-tap inline-flex h-7 shrink-0 items-center gap-1.5 rounded-full bg-[var(--accent)] px-3.5 text-[11px] font-medium whitespace-nowrap text-white shadow hover:brightness-110 disabled:opacity-60"
                      >
                        {#if updatingApp}
                          <span class="inline-block h-3 w-3 animate-spin rounded-full border-2 border-white/40 border-t-white"></span>
                        {/if}
                        <span>{appStore.t('settings.updateNow')}</span>
                      </button>
                    {/if}
                  </div>
                </div>
                {#if updateStatusText}
                  <div class="flex items-center gap-2 text-[11px] text-[var(--accent)]">
                    <span class="inline-block h-3 w-3 shrink-0 animate-spin rounded-full border-2 border-current/30 border-t-current"></span>
                    <span class="min-w-0 break-words">{updateStatusText}</span>
                  </div>
                {/if}
                {#if updateInfo.notes}
                  <div class="max-h-28 overflow-y-auto whitespace-pre-wrap text-[11px] opacity-70">{updateInfo.notes}</div>
                {/if}
              </div>
            {/if}

            <div class="divide-y divide-black/[0.05] overflow-hidden rounded-2xl bg-black/[0.025] text-xs dark:divide-white/[0.06] dark:bg-white/[0.035]">
              <button
                type="button"
                onclick={() => (activeSubPanel = { kind: 'about_oss' })}
                class="flex w-full items-center justify-between gap-3 px-4 py-3 text-left transition-colors hover:bg-black/[0.04] dark:hover:bg-white/[0.05]"
              >
                <span class="font-medium">{appStore.t('settings.ossTitle')}</span>
                <span class="flex items-center gap-1.5 opacity-60">
                  <span>{ossProjects.length}</span>
                  <svg viewBox="0 0 24 24" width="15" height="15" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="m9 18 6-6-6-6" /></svg>
                </span>
              </button>
              <button
                type="button"
                onclick={() => (activeSubPanel = { kind: 'about_disclaimer' })}
                class="flex w-full items-center justify-between gap-3 px-4 py-3 text-left transition-colors hover:bg-black/[0.04] dark:hover:bg-white/[0.05]"
              >
                <span class="font-medium">{appStore.t('settings.disclaimerTitle')}</span>
                <svg viewBox="0 0 24 24" width="15" height="15" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" class="opacity-55"><path d="m9 18 6-6-6-6" /></svg>
              </button>
            </div>
          </section>
        </div>

        </div>
      </div>
    </div>
  {/if}

  <!-- 全局悬浮未保存更改提示栏（修改任意设置即刻浮现，随时一键保存或撤销） -->
  {#if hasAnyDirty && !activeSubPanel}
    <div
      class="k-kb-hide pointer-events-none fixed inset-x-0 bottom-[calc(1rem+env(safe-area-inset-bottom,0px))] z-40 flex justify-center px-3 transition-opacity duration-150"
    >
      <div class="glass-float k-anim-rise pointer-events-auto flex w-full max-w-xl items-center justify-between gap-3 rounded-2xl px-4 py-2.5 shadow-lg">
        <div class="flex min-w-0 items-center gap-2.5">
          <span class="h-2 w-2 shrink-0 rounded-full bg-[var(--accent)]"></span>
          <div class="min-w-0">
            <div class="truncate text-[12.5px] font-semibold">
              {appStore.lang === 'en' ? 'Unsaved changes' : appStore.lang === 'zh-tw' ? '有未儲存的變更' : '有未保存的更改'}
            </div>
            <div class="truncate text-[11px] opacity-65">
              {dirtySectionLabels.join(' · ')}
            </div>
          </div>
        </div>
        <div class="flex shrink-0 items-center gap-2">
          <button
            type="button"
            onclick={discardAllDirty}
            disabled={savingAllDirty}
            class="k-pill k-tap h-8 rounded-full bg-black/[0.06] px-3 text-[12px] font-medium hover:bg-black/10 disabled:opacity-50 dark:bg-white/10 dark:hover:bg-white/15"
          >{appStore.lang === 'en' ? 'Discard' : appStore.lang === 'zh-tw' ? '復原' : '撤销'}</button>
          <button
            type="button"
            onclick={saveAllDirty}
            disabled={savingAllDirty}
            class="k-pill k-tap h-8 rounded-full bg-[var(--accent)] px-4 text-[12px] font-semibold text-white shadow hover:brightness-110 disabled:opacity-50"
          >{savingAllDirty ? appStore.t('common.saving') : (appStore.lang === 'en' ? 'Save changes' : appStore.lang === 'zh-tw' ? '儲存變更' : '保存更改')}</button>
        </div>
      </div>
    </div>
  {/if}
</div>

<!-- 统一二级设置子面板（无框毛玻璃抽屉/弹窗，支持 ESC 与返回键退出） -->
{#if activeSubPanel}
  <div
    use:portal
    use:backdropClose={() => (activeSubPanel = null)}
    role="dialog" aria-modal="true" class="k-anim-backdrop fixed inset-0 z-[60] flex items-end justify-center bg-black/50 sm:items-center sm:p-4 {loginPreviewOpen ? 'invisible pointer-events-none' : ''}"
  >
    <div class="glass-float k-anim-sheet flex max-h-[86dvh] w-full max-w-xl flex-col overflow-hidden rounded-t-3xl pb-[env(safe-area-inset-bottom,0px)] text-xs shadow-lg sm:rounded-xl sm:pb-0">
      <!-- 二级子面板顶栏 -->
      <div class="flex shrink-0 items-center justify-between gap-3 px-5 py-4">
        <div class="flex min-w-0 items-center gap-2">
          <h3 class="truncate text-sm font-semibold">
            {#if activeSubPanel.kind === 'webdav_config'}
              {appStore.t('settings.webdavTitle')}
            {:else if activeSubPanel.kind === 'shares_manage'}
              {appStore.t('share.navTitle')}
            {:else if activeSubPanel.kind === 'account_self'}
              {isAdmin ? appStore.t('settings.curAdmin') : appStore.t('settings.curMember')}
            {:else if activeSubPanel.kind === 'account_users'}
              {appStore.t('settings.userListTitle')} ({managedUsers.length})
            {:else if activeSubPanel.kind === 'account_create'}
              {appStore.t('settings.createUserTitle')}
            {:else if activeSubPanel.kind === 'account_member'}
              {@const memberId = activeSubPanel.userId}
              {managedUsers.find((x) => x.id === memberId)?.username || appStore.t('settings.userListTitle')}
            {:else if activeSubPanel.kind === 'downloader_detail'}
              {activeSubPanel.engine === 'qb' ? 'qBittorrent' : activeSubPanel.engine === 'aria2' ? 'aria2' : activeSubPanel.engine === 'transmission' ? 'Transmission' : appStore.t('dl.engineXunlei')}
            {:else if activeSubPanel.kind === 'ui_login'}
              {appStore.t('settings.loginStyle')}
            {:else if activeSubPanel.kind === 'ui_colors'}
              {appStore.lang === 'en' ? 'Background & Colors' : appStore.lang === 'zh-tw' ? '背景與配色' : '背景与配色'}
            {:else if activeSubPanel.kind === 'ui_icons'}
              {appStore.t('settings.iconStyleLabel')}
            {:else if activeSubPanel.kind === 'ui_brand'}
              {appStore.t('settings.brandSectionTitle')}
            {:else if activeSubPanel.kind === 'about_oss'}
              {appStore.t('settings.ossTitle')}
            {:else if activeSubPanel.kind === 'about_disclaimer'}
              {appStore.t('settings.disclaimerTitle')}
            {/if}
          </h3>
        </div>
        <button
          type="button"
          onclick={() => (activeSubPanel = null)}
          class="k-tap flex h-8 w-8 shrink-0 items-center justify-center rounded-full bg-black/[0.05] hover:bg-black/[0.09] dark:bg-white/[0.08] dark:hover:bg-white/[0.14]"
          aria-label={appStore.t('common.close')}
        >
          <svg viewBox="0 0 24 24" width="15" height="15" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round"><path d="M18 6L6 18M6 6l12 12" /></svg>
        </button>
      </div>

      <!-- 二级子面板主体滚动区 -->
      {#key activeSubPanel.kind}
      <div class="{subPanelSwitched ? 'k-view-enter' : ''} min-h-0 flex-1 space-y-4 overflow-y-auto px-5 pb-5">
        {#if activeSubPanel.kind === 'webdav_config'}
          {#if davEnabled && davUrl}
            <div class="space-y-2 rounded-2xl bg-[var(--accent-10)] p-3.5">
              <div class="font-semibold text-[var(--accent)]">{appStore.t('webdav.connBoxTitle')}</div>
              <div class="grid gap-2 sm:grid-cols-2">
                <div class="flex min-w-0 items-center justify-between gap-2 rounded-xl bg-black/5 px-3 py-2 sm:col-span-2 dark:bg-black/25">
                  <div class="min-w-0 flex-1">
                    <div class="text-[10.5px] opacity-60">{appStore.t('webdav.address')}</div>
                    <div class="truncate font-mono font-medium select-all">{davUrl}</div>
                  </div>
                  <button type="button" onclick={() => copyAndToast(davUrl)} class="k-pill k-tap h-7 shrink-0 rounded-full bg-[var(--accent)] px-3 text-[11px] font-medium text-white">{appStore.t('common.copy')}</button>
                </div>
                <div class="flex min-w-0 items-center justify-between gap-2 rounded-xl bg-black/5 px-3 py-2 dark:bg-black/25">
                  <div class="min-w-0 flex-1">
                    <div class="text-[10.5px] opacity-60">{appStore.t('settings.webdavUser')}</div>
                    <div class="truncate font-mono font-medium select-all">{davUsername}</div>
                  </div>
                  <button type="button" onclick={() => copyAndToast(davUsername)} class="k-pill k-tap h-7 shrink-0 rounded-full bg-black/10 px-2.5 text-[11px] dark:bg-white/15">{appStore.t('common.copy')}</button>
                </div>
                <div class="flex min-w-0 items-center justify-between gap-2 rounded-xl bg-black/5 px-3 py-2 dark:bg-black/25">
                  <div class="min-w-0 flex-1">
                    <div class="text-[10.5px] opacity-60">{appStore.t('settings.webdavPass')}</div>
                    <div class="truncate font-mono font-medium">{davHasPassword ? '••••••••' : appStore.t('settings.notSet')}</div>
                  </div>
                </div>
              </div>
            </div>
          {/if}

          <div class="grid gap-3 sm:grid-cols-2">
            <label class="space-y-1 sm:col-span-2">
              <span class="opacity-70">{appStore.t('webdav.mountDir')}</span>
              <div class="flex gap-2">
                <input bind:value={davRootDir} placeholder={rootDir || '/mnt/data'} class="k-input min-w-0 flex-1 rounded-xl px-3 py-2" />
                <button
                  type="button"
                  onclick={() => openHostDirPicker(davRootDir || rootDir, (picked) => (davRootDir = picked))}
                  class="k-pill k-tap h-9 shrink-0 rounded-xl bg-black/[0.06] px-3 font-medium dark:bg-white/10"
                >{appStore.t('common.chooseDir')}</button>
              </div>
            </label>
            <label class="space-y-1">
              <span class="opacity-70">{appStore.t('webdav.port')}</span>
              <input type="number" min="1" max="65535" bind:value={davPort} class="k-input w-full rounded-xl px-3 py-2" />
            </label>
            <div class="space-y-1">
              <span class="block opacity-70">{appStore.t('settings.accessPerm')}</span>
              <div class="inline-flex h-9 items-center gap-1 rounded-xl bg-black/[0.05] p-1 dark:bg-white/[0.08]">
                <button type="button" onclick={() => (davReadonly = true)} class="k-pill k-tap h-7 rounded-lg px-3 {davReadonly ? 'bg-[var(--accent)] font-medium text-white' : 'opacity-70'}">{appStore.t('settings.permReadonly')}</button>
                <button type="button" onclick={() => (davReadonly = false)} class="k-pill k-tap h-7 rounded-lg px-3 {!davReadonly ? 'bg-[var(--accent)] font-medium text-white' : 'opacity-70'}">{appStore.t('settings.permRw')}</button>
              </div>
            </div>
            <label class="space-y-1">
              <span class="opacity-70">{appStore.t('settings.webdavUser')}</span>
              <input bind:value={davUsername} placeholder="webdav" class="k-input w-full rounded-xl px-3 py-2" />
            </label>
            <label class="space-y-1">
              <span class="opacity-70">{appStore.t('settings.webdavPass')}</span>
              <input type="password" autocomplete="new-password" bind:value={davPassword} placeholder={davHasPassword ? appStore.t('settings.pwSavedHint') : appStore.t('settings.webdavPassPh')} class="k-input w-full rounded-xl px-3 py-2 font-mono" />
            </label>
          </div>
          <div class="flex justify-end pt-1">
            <button
              onclick={saveWebDav}
              disabled={savingDav}
              class="k-pill k-tap h-9 rounded-full bg-[var(--accent)] px-5 text-xs font-medium text-white shadow hover:brightness-110 disabled:opacity-50"
            >{savingDav ? appStore.t('settings.probingSave') : appStore.t('webdav.saveBtn')}</button>
          </div>

        {:else if activeSubPanel.kind === 'shares_manage'}
          <div class="space-y-3">
            <div class="flex flex-nowrap items-center gap-2">
              {#if myShares.length > 0}
                <div class="relative min-w-0 flex-1">
                  <svg viewBox="0 0 24 24" width="14" height="14" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" class="pointer-events-none absolute top-1/2 left-3 -translate-y-1/2 opacity-45"><circle cx="11" cy="11" r="8" /><path d="m21 21-4.3-4.3" /></svg>
                  <input
                    type="text"
                    bind:value={shareSearchQuery}
                    placeholder={appStore.lang === 'en' ? 'Search shares…' : appStore.lang === 'zh-tw' ? '搜尋檔名或帳號…' : '搜索文件名或账号…'}
                    class="k-input h-9 w-full rounded-xl pl-8 pr-3 text-xs sm:h-8"
                  />
                </div>
              {/if}
              <div class="flex shrink-0 flex-nowrap items-center gap-1.5 {myShares.length === 0 ? 'ml-auto' : ''}">
                {#if visibleShares.length > 0}
                  {@const allSharesChecked = visibleShares.length > 0 && visibleShares.every((x) => selectedShareTokens.has(x.token))}
                  <button
                    type="button"
                    onclick={toggleSelectAllShares}
                    class="k-pill k-tap h-9 shrink-0 whitespace-nowrap rounded-full bg-black/[0.05] px-3 text-xs hover:bg-black/[0.08] sm:h-8 dark:bg-white/[0.08]"
                  >{allSharesChecked ? appStore.t('share.deselectAll') : appStore.t('share.selectAll')}</button>
                  {#if visibleSelectedShareTokens.length > 0}
                    <button
                      type="button"
                      disabled={batchCancellingShares}
                      onclick={batchCancelShares}
                      class="k-pill k-tap h-9 shrink-0 whitespace-nowrap rounded-full bg-red-600 px-3 text-xs font-medium text-white shadow hover:bg-red-500 disabled:opacity-50 sm:h-8"
                    >{appStore.t('share.cancelSelected', { n: visibleSelectedShareTokens.length })}</button>
                  {/if}
                {/if}
                <button
                  type="button"
                  onclick={loadMyShares}
                  class="k-pill k-tap h-9 shrink-0 whitespace-nowrap rounded-full bg-black/[0.05] px-3 text-xs hover:bg-black/[0.08] sm:h-8 dark:bg-white/[0.08]"
                >{appStore.t('common.refresh')}</button>
              </div>
            </div>

            {#if sharesLoading}
              <div class="flex items-center justify-center py-12"><ActivitySpinner class="h-6 w-6 opacity-75" label={appStore.t('app.loading')} /></div>
            {:else if myShares.length === 0}
              <div class="rounded-2xl bg-black/[0.03] py-12 text-center text-xs opacity-55 dark:bg-white/[0.04]">
                {appStore.t('share.empty')}
              </div>
            {:else if visibleShares.length === 0}
              <div class="rounded-2xl bg-black/[0.03] py-10 text-center text-xs opacity-55 dark:bg-white/[0.04]">
                {appStore.t('fs.noSearchMatch')}
              </div>
            {:else}
              <div class="space-y-2 text-xs">
                {#each visibleShares as s (s.token)}
                  {@const shareChecked = selectedShareTokens.has(s.token)}
                  {@const expiryOpen = shareExpiryOpenToken === s.token}
                  <div class="space-y-2.5 rounded-2xl p-3.5 transition-[background-color,box-shadow] duration-200 {shareChecked ? 'bg-[var(--accent-12)] shadow-xs' : 'bg-black/[0.03] hover:bg-black/[0.045] dark:bg-white/[0.04] dark:hover:bg-white/[0.06]'}">
                    <div class="flex flex-col gap-2.5 sm:flex-row sm:items-center sm:justify-between">
                      <div class="flex min-w-0 flex-1 items-start gap-2.5">
                        <input
                          type="checkbox"
                          checked={shareChecked}
                          onchange={() => toggleShareToken(s.token)}
                          class="mt-1 h-4 w-4 shrink-0 cursor-pointer accent-[var(--accent)]"
                        />
                        <div class="min-w-0 flex-1">
                          <div class="flex flex-wrap items-center gap-1.5">
                            <span class="truncate text-[13px] font-semibold">{s.filename || s.name || s.rel_path || s.path || appStore.t('settings.unknownFile')}</span>
                            {#if s.is_dir}
                              <span class="k-pill h-4.5 shrink-0 rounded-full bg-black/[0.06] px-2 text-[10px] dark:bg-white/[0.10]">ZIP</span>
                            {/if}
                            {#if isAdmin && s.created_by_username}
                              <span class="k-pill h-4.5 shrink-0 rounded-full bg-[var(--accent-15)] px-2 text-[10px] font-medium text-[var(--accent)]">{appStore.t('share.owner')}: {s.created_by_username}</span>
                            {/if}
                          </div>
                          <div class="mt-0.5 flex flex-wrap items-center gap-2 text-[11px] opacity-60 tabular-nums">
                            <span>{fmtExpiry(s.expires_at || 0)}</span>
                            <span>·</span>
                            <span>{appStore.t('share.dlCount', { n: s.download_count ?? s.downloads ?? 0 })}</span>
                          </div>
                        </div>
                      </div>

                      <div class="flex shrink-0 flex-wrap items-center gap-1.5 pl-6 sm:pl-0">
                        <button
                          type="button"
                          onclick={() => copyAndToast(s.direct_url)}
                          class="k-pill k-tap h-7 rounded-full bg-[var(--accent)] px-3 text-[11px] font-medium text-white"
                        >{appStore.t('share.copyLink')}</button>
                        <button
                          type="button"
                          onclick={() => (shareExpiryOpenToken = expiryOpen ? null : s.token)}
                          class="k-pill k-tap h-7 rounded-full px-2.5 text-[11px] font-medium transition-colors {expiryOpen ? 'bg-[var(--accent-15)] text-[var(--accent)]' : 'bg-black/[0.05] hover:bg-black/[0.09] dark:bg-white/[0.08]'}"
                        >{appStore.t('settings.editExpiry')}</button>
                        <button
                          type="button"
                          onclick={() => deleteShareItem(s)}
                          class="k-pill k-tap h-7 rounded-full bg-red-500/12 px-2.5 text-[11px] font-medium text-red-500 hover:bg-red-500/20"
                        >{appStore.t('share.cancel')}</button>
                      </div>
                    </div>

                    {#if expiryOpen}
                      <div class="k-anim-rise flex flex-wrap items-center gap-1.5 rounded-xl bg-black/[0.035] px-3 py-2 text-[11px] dark:bg-white/[0.045]">
                        {#each [[1, appStore.t('share.days1')], [7, appStore.t('share.days7')], [30, appStore.t('share.days30')], [0, appStore.t('share.forever')]] as [d, lbl]}
                          <button
                            type="button"
                            onclick={() => updateShareExpiry(s, Number(d))}
                            class="k-pill k-tap h-6 rounded-full bg-black/[0.06] px-2.5 hover:bg-[var(--accent-15)] hover:text-[var(--accent)] dark:bg-white/[0.09]"
                          >{lbl}</button>
                        {/each}
                        <div class="ml-auto flex items-center gap-1">
                          <input
                            type="number"
                            min="1"
                            max="3650"
                            placeholder={appStore.t('common.days')}
                            value={customShareDaysMap[s.token] || ''}
                            oninput={(e) => {
                              customShareDaysMap[s.token] = Number((e.currentTarget as HTMLInputElement).value);
                            }}
                            class="k-input h-6 min-h-8 w-16 rounded-lg px-2 text-[11px] sm:min-h-0"
                          />
                          <button
                            type="button"
                            onclick={() => {
                              const d = Math.max(1, Math.round(Number(customShareDaysMap[s.token]) || 7));
                              updateShareExpiry(s, d);
                            }}
                            class="k-pill k-tap h-8 rounded-full bg-black/[0.08] px-2.5 sm:h-6 dark:bg-white/[0.12]"
                          >{appStore.t('common.set')}</button>
                        </div>
                      </div>
                    {/if}
                  </div>
                {/each}
              </div>
            {/if}
          </div>

        {:else if activeSubPanel.kind === 'account_self'}
          <div class="space-y-3">
            {#if isAdmin}
              <label class="block space-y-1">
                <span class="opacity-70">{appStore.t('settings.adminUsername')}</span>
                <input bind:value={newUsername} placeholder="admin" class="k-input w-full rounded-xl px-3 py-2.5" />
              </label>
            {/if}
            <label class="block space-y-1">
              <span class="opacity-70">{appStore.t('settings.curPwLabel')}</span>
              <input type="password" autocomplete="current-password" bind:value={currentPassword} placeholder={appStore.t('settings.curPwPh')} class="k-input w-full rounded-xl px-3 py-2.5" />
            </label>
            <div class="grid gap-3 sm:grid-cols-2">
              <label class="block space-y-1">
                <span class="opacity-70">{appStore.t('settings.newPwLabel', { opt: isAdmin ? appStore.t('settings.keepBlankComma') : '' })}</span>
                <input type="password" autocomplete="new-password" bind:value={newPassword} placeholder={appStore.t('settings.newPwPh')} class="k-input w-full rounded-xl px-3 py-2.5" />
              </label>
              <label class="block space-y-1">
                <span class="opacity-70">{appStore.t('settings.confirmNewPw')}</span>
                <input type="password" autocomplete="new-password" bind:value={confirmPassword} placeholder={appStore.t('settings.confirmNewPwPh')} class="k-input w-full rounded-xl px-3 py-2.5" />
              </label>
            </div>
          </div>
          <div class="flex justify-end pt-1">
            <button
              onclick={saveAccountSettings}
              disabled={savingAccount}
              class="k-pill k-tap h-9 rounded-full bg-[var(--accent)] px-5 text-xs font-medium text-white shadow hover:brightness-110 disabled:opacity-50"
            >{savingAccount ? appStore.t('common.saving') : isAdmin ? appStore.t('settings.saveCurAccount') : appStore.t('settings.changePwBtn')}</button>
          </div>

        {:else if activeSubPanel.kind === 'account_users'}
          <div class="space-y-3">
            <div class="flex items-center justify-between gap-2">
              <span class="text-xs opacity-60">{appStore.t('settings.userListTitle')} · {managedUsers.length}</span>
              <button
                type="button"
                onclick={() => (activeSubPanel = { kind: 'account_create' })}
                class="k-pill k-tap h-8 rounded-full bg-[var(--accent-15)] px-3.5 text-xs font-medium text-[var(--accent)] hover:bg-[var(--accent-25)]"
              >+ {appStore.t('settings.createUserTitle')}</button>
            </div>
            <div class="space-y-1.5 text-xs">
              {#each managedUsers as u (u.id)}
                {@const isSelf = u.id === appStore.user?.id}
                <button
                  type="button"
                  onclick={() => (activeSubPanel = isSelf ? { kind: 'account_self' } : { kind: 'account_member', userId: u.id })}
                  class="k-tap flex w-full items-center justify-between gap-2.5 rounded-2xl bg-black/[0.03] px-3.5 py-2.5 text-left transition-colors hover:bg-black/[0.055] dark:bg-white/[0.04] dark:hover:bg-white/[0.07]"
                >
                  <div class="flex min-w-0 items-center gap-2.5">
                    <UserAvatar role={u.role} size="sm" />
                    <div class="min-w-0">
                      <div class="flex flex-wrap items-center gap-1.5">
                        <span class="truncate text-[13px] font-semibold">{u.username}</span>
                        {#if isSelf}
                          <span class="k-pill h-4.5 rounded-full bg-[var(--accent-15)] px-2 text-[10px] text-[var(--accent)]">{appStore.t('settings.currentTag')}</span>
                        {/if}
                        {#if u.role !== 'admin' && !u.readonly && u.allow_hidden}
                          <span class="k-pill h-4.5 rounded-full bg-[var(--accent-15)] px-2 text-[10px] text-[var(--accent)]">{appStore.t('settings.permHiddenTag')}</span>
                        {/if}
                      </div>
                      <div class="truncate text-[11px] opacity-55">
                        {u.role === 'admin' ? appStore.t('settings.roleAdmin') : u.readonly ? `${appStore.t('settings.roleUser')} · ${appStore.t('settings.permReadonly')}` : `${appStore.t('settings.roleUser')} · ${appStore.t('settings.permReadWrite')}`}
                        {#if u.role !== 'admin' && u.editRootDir}
                          · {u.editRootDir}
                        {/if}
                      </div>
                    </div>
                  </div>
                  <svg viewBox="0 0 24 24" width="16" height="16" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" class="shrink-0 opacity-45"><path d="m9 18 6-6-6-6" /></svg>
                </button>
              {/each}
            </div>
          </div>

        {:else if activeSubPanel.kind === 'account_create'}
          <div class="grid gap-3 sm:grid-cols-2">
            <label class="block space-y-1">
              <span class="opacity-70">{appStore.t('settings.username')}</span>
              <input bind:value={createUsername} placeholder={appStore.t('settings.userPh')} class="k-input w-full rounded-xl px-3 py-2" />
            </label>
            <label class="block space-y-1">
              <span class="opacity-70">{appStore.t('settings.initPassword')}</span>
              <input type="password" autocomplete="new-password" bind:value={createPassword} placeholder={appStore.t('settings.initPwPh')} class="k-input w-full rounded-xl px-3 py-2" />
            </label>
            <div class="space-y-1">
              <span class="block opacity-70">{appStore.t('settings.role')}</span>
              <div class="inline-flex h-9 items-center gap-1 rounded-xl bg-black/[0.05] p-1 dark:bg-white/[0.08]">
                <button type="button" onclick={() => (createRole = 'user')} class="k-pill k-tap h-7 rounded-lg px-3.5 {createRole === 'user' ? 'bg-[var(--accent)] font-medium text-white' : 'opacity-75'}">{appStore.t('settings.roleUser')}</button>
                <button type="button" onclick={() => (createRole = 'admin')} class="k-pill k-tap h-7 rounded-lg px-3.5 {createRole === 'admin' ? 'bg-[var(--accent)] font-medium text-white' : 'opacity-75'}">{appStore.t('settings.roleAdmin')}</button>
              </div>
            </div>
            {#if createRole === 'user'}
              <div class="space-y-1">
                <span class="block opacity-70">{appStore.t('settings.dirPerm')}</span>
                <div class="inline-flex h-9 items-center gap-1 rounded-xl bg-black/[0.05] p-1 dark:bg-white/[0.08]">
                  <button type="button" onclick={() => { createReadonly = true; createAllowHidden = false; }} class="k-pill k-tap h-7 rounded-lg px-3 {createReadonly ? 'bg-[var(--accent)] font-medium text-white' : 'opacity-75'}">{appStore.t('settings.permReadonly')}</button>
                  <button type="button" onclick={() => (createReadonly = false)} class="k-pill k-tap h-7 rounded-lg px-3 {!createReadonly ? 'bg-[var(--accent)] font-medium text-white' : 'opacity-75'}">{appStore.t('settings.permReadWrite')}</button>
                </div>
              </div>
              {#if !createReadonly}
                <div class="flex items-center justify-between gap-3 rounded-2xl bg-black/[0.035] px-3.5 py-2.5 sm:col-span-2 dark:bg-white/[0.045]">
                  <span class="font-medium">{appStore.t('settings.hiddenPermToggle')}</span>
                  <button
                    type="button"
                    role="switch"
                    aria-label={appStore.t('settings.hiddenPermToggle')}
                    aria-checked={createAllowHidden}
                    onclick={() => (createAllowHidden = !createAllowHidden)}
                    class="k-tap relative inline-flex h-6 w-11 shrink-0 items-center rounded-full transition {createAllowHidden ? 'bg-[var(--accent)]' : 'bg-black/18 dark:bg-white/20'}"
                  >
                    <span class="inline-block h-4.5 w-4.5 rounded-full bg-white shadow transition-transform {createAllowHidden ? 'translate-x-5.5' : 'translate-x-1'}"></span>
                  </button>
                </div>
              {/if}
              <label class="block space-y-1 sm:col-span-2">
                <span class="opacity-70">{appStore.t('settings.allowedDir')}</span>
                <div class="flex gap-2">
                  <input bind:value={createRootDir} placeholder={rootDir || '/mnt/data'} class="k-input min-w-0 flex-1 rounded-xl px-3 py-2" />
                  <button type="button" onclick={() => openHostDirPicker(createRootDir || rootDir, (picked) => (createRootDir = picked))} class="k-pill k-tap h-9 shrink-0 rounded-xl bg-black/[0.06] px-3 font-medium dark:bg-white/10">{appStore.t('common.chooseDir')}</button>
                </div>
              </label>
            {/if}
          </div>
          <div class="flex justify-end pt-1">
            <button
              onclick={async () => { if (await createNewUser()) activeSubPanel = null; }}
              disabled={creatingUser}
              class="k-pill k-tap h-9 rounded-full bg-[var(--accent)] px-5 text-xs font-medium text-white shadow hover:brightness-110 disabled:opacity-50"
            >{creatingUser ? appStore.t('settings.creatingUser') : appStore.t('settings.createUserBtn')}</button>
          </div>

        {:else if activeSubPanel.kind === 'account_member'}
          {@const memberId = activeSubPanel.userId}
          {@const u = managedUsers.find((x) => x.id === memberId)}
          {#if u}
            <div class="flex items-center justify-between gap-2 rounded-2xl bg-black/[0.03] px-3.5 py-2.5 dark:bg-white/[0.04]">
              <div class="flex items-center gap-2.5">
                <UserAvatar role={u.role} size="sm" />
                <span class="text-sm font-semibold">{u.username}</span>
                <span class="k-pill h-5 rounded-full bg-black/[0.06] px-2 text-[10px] dark:bg-white/10">
                  {u.role === 'admin' ? appStore.t('settings.roleAdmin') : appStore.t('settings.roleUser')}
                </span>
              </div>
              <button
                onclick={async () => { if (await removeManagedUser(u)) activeSubPanel = null; }}
                class="k-pill k-tap h-7 shrink-0 rounded-full bg-red-500/12 px-3 text-[11px] font-medium text-red-500 hover:bg-red-500/20"
              >{appStore.t('common.delete')}</button>
            </div>

            {#if u.role !== 'admin'}
              <div class="grid gap-3 sm:grid-cols-2">
                <label class="space-y-1 sm:col-span-2">
                  <span class="opacity-70">{appStore.t('settings.allowedDir')}</span>
                  <div class="flex gap-2">
                    <input bind:value={u.editRootDir} placeholder={rootDir || '/mnt/data'} class="k-input min-w-0 flex-1 rounded-xl px-3 py-2" />
                    <button type="button" onclick={() => openHostDirPicker(u.editRootDir || rootDir, (picked) => (u.editRootDir = picked))} class="k-pill k-tap h-9 shrink-0 rounded-xl bg-black/[0.06] px-3 font-medium dark:bg-white/10">{appStore.t('common.chooseDir')}</button>
                  </div>
                </label>
                <div class="space-y-1">
                  <span class="block opacity-70">{appStore.t('settings.dirPerm')}</span>
                  <div class="inline-flex h-8.5 items-center gap-1 rounded-xl bg-black/[0.05] p-1 dark:bg-white/[0.08]">
                    <button type="button" onclick={() => { u.editReadonly = true; u.editAllowHidden = false; }} class="k-pill k-tap h-6.5 rounded-lg px-2.5 text-[11px] {u.editReadonly ? 'bg-[var(--accent)] font-medium text-white' : 'opacity-70'}">{appStore.t('settings.permReadonly')}</button>
                    <button type="button" onclick={() => (u.editReadonly = false)} class="k-pill k-tap h-6.5 rounded-lg px-2.5 text-[11px] {!u.editReadonly ? 'bg-[var(--accent)] font-medium text-white' : 'opacity-70'}">{appStore.t('settings.permReadWrite')}</button>
                  </div>
                </div>
                <label class="space-y-1">
                  <span class="opacity-70">{appStore.t('settings.resetPwOpt')}</span>
                  <input type="password" autocomplete="new-password" bind:value={u.editPassword} placeholder={appStore.t('settings.keepBlank')} class="k-input w-full rounded-xl px-3 py-2" />
                </label>
                {#if !u.editReadonly}
                  <div class="flex items-center justify-between gap-3 rounded-2xl bg-black/[0.035] px-3.5 py-2.5 sm:col-span-2 dark:bg-white/[0.045]">
                    <span class="font-medium">{appStore.t('settings.hiddenPermToggle')}</span>
                    <button
                      type="button"
                      role="switch"
                      aria-label={appStore.t('settings.hiddenPermToggle')}
                      aria-checked={u.editAllowHidden}
                      onclick={() => (u.editAllowHidden = !u.editAllowHidden)}
                      class="k-tap relative inline-flex h-6 w-11 shrink-0 items-center rounded-full transition {u.editAllowHidden ? 'bg-[var(--accent)]' : 'bg-black/18 dark:bg-white/20'}"
                    >
                      <span class="inline-block h-4.5 w-4.5 rounded-full bg-white shadow transition-transform {u.editAllowHidden ? 'translate-x-5.5' : 'translate-x-1'}"></span>
                    </button>
                  </div>
                {/if}
              </div>
              <div class="flex justify-end pt-1">
                <button
                  onclick={() => saveManagedUser(u)}
                  disabled={u.saving}
                  class="k-pill k-tap h-9 rounded-full bg-[var(--accent)] px-5 font-medium text-white shadow disabled:opacity-50"
                >{u.saving ? appStore.t('common.saving') : appStore.t('settings.savePerm')}</button>
              </div>
            {:else}
              <div class="flex items-end gap-2">
                <label class="flex-1 space-y-1">
                  <span class="opacity-70">{appStore.t('settings.resetPwOpt')}</span>
                  <input type="password" autocomplete="new-password" bind:value={u.editPassword} placeholder={appStore.t('settings.keepBlank')} class="k-input w-full rounded-xl px-3 py-2" />
                </label>
                <button
                  onclick={() => saveManagedUser(u)}
                  disabled={u.saving || !u.editPassword}
                  class="k-pill k-tap h-9 rounded-full bg-[var(--accent)] px-4 font-medium text-white shadow disabled:opacity-50"
                >{u.saving ? appStore.t('common.saving') : appStore.t('settings.resetBtn')}</button>
              </div>
            {/if}
          {/if}

        {:else if activeSubPanel.kind === 'downloader_detail'}
          {@const eng = activeSubPanel.engine}
          {@const engSt = eng === 'qb' ? qbSt : eng === 'aria2' ? a2St : eng === 'transmission' ? trSt : xlSt}
          {@const engHasUpd = Boolean(engSt?.installed && dlVersions[eng]?.has_update)}
          <!-- 版本与安装/卸载状态栏 -->
          <div class="flex flex-wrap items-center justify-between gap-2 rounded-2xl px-3.5 py-2.5 {engHasUpd ? 'bg-amber-500/[0.08] ring-1 ring-amber-500/35 dark:bg-amber-400/[0.08] dark:ring-amber-400/35' : 'bg-black/[0.035] dark:bg-white/[0.05]'}">
            <div class="flex flex-wrap items-center gap-2 text-[11.5px]">
              {#if !engSt && dlEngineLoading[eng]}
                <span class="inline-flex items-center gap-1.5 opacity-60">
                  <ActivitySpinner class="h-3 w-3" />
                  {appStore.t('settings.checkingStatus')}
                </span>
              {:else}
                <span class="opacity-70">{appStore.t('settings.versionLabel')} <strong class="font-mono font-medium opacity-100">{engSt?.installed_version ? `v${engSt.installed_version}` : engSt?.installed ? appStore.t('settings.installedTag') : appStore.t('settings.notInstalledTag')}</strong></span>
                {#if engHasUpd && dlVersions[eng]?.latest_version}
                  <span class="inline-flex items-center gap-1 rounded-full bg-amber-500/15 px-2 py-0.5 text-[10.5px] font-semibold text-amber-600 ring-1 ring-amber-500/35 dark:bg-amber-400/15 dark:text-amber-300 dark:ring-amber-400/35">
                    <span class="h-1.5 w-1.5 animate-pulse rounded-full bg-amber-500 dark:bg-amber-300"></span>
                    {appStore.t('settings.dlNewVerBadge', { ver: dlVersions[eng]?.latest_version || '' })}
                  </span>
                {:else if dlVersions[eng]?.latest_version}
                  <span class="opacity-55">{appStore.t('settings.latestTag', { ver: dlVersions[eng]?.latest_version || '' })}</span>
                {/if}
              {/if}
            </div>
            <div class="flex items-center gap-1.5">
              {#if !(!engSt && dlEngineLoading[eng])}
                {#if !engSt?.installed || dlVersions[eng]?.has_update}
                  <button
                    type="button"
                    onclick={() => askInstallOrUpdateDownloader(eng, Boolean(engSt?.installed))}
                    disabled={updatingDlEngine === eng || uninstallingDlEngine === eng}
                    class="k-pill k-tap h-7 rounded-full px-3 text-[11px] font-medium transition {dlVersions[eng]?.has_update ? 'bg-[var(--accent)] text-white' : 'bg-black/[0.08] hover:bg-black/15 dark:bg-white/12 dark:hover:bg-white/20'} disabled:opacity-45"
                  >{updatingDlEngine === eng ? (engSt?.installed ? appStore.t('settings.stUpdating') : appStore.t('settings.stInstalling')) : engSt?.installed ? appStore.t('settings.updateToVer', { ver: dlVersions[eng]?.latest_version || '' }) : appStore.t('settings.installBtn')}</button>
                {/if}
                {#if engSt?.installed}
                  <button
                    type="button"
                    onclick={() => askUninstallDownloader(eng)}
                    disabled={uninstallingDlEngine === eng || updatingDlEngine === eng}
                    class="k-pill k-tap h-7 rounded-full bg-red-500/12 px-3 text-[11px] font-medium text-red-600 transition hover:bg-red-500/20 disabled:opacity-45 dark:text-red-400"
                  >{uninstallingDlEngine === eng ? appStore.t('settings.uninstalling') : appStore.t('settings.uninstallBtn')}</button>
                {/if}
              {/if}
            </div>
          </div>

          {#if eng === 'xunlei'}
            <div class="flex min-w-0 items-center justify-between gap-2.5 rounded-2xl bg-black/[0.035] px-3.5 py-2.5 dark:bg-white/[0.05]">
              {#if xlEnabled}
                {#if xunleiAuth?.logged_in}
                  <div class="flex min-w-0 flex-1 items-center gap-2.5">
                    {#if xunleiAuth.avatar}
                      <img src={xunleiAuth.avatar} referrerpolicy="no-referrer" alt={xunleiAuth.account || appStore.t('dl.engineXunlei')} class="h-8 w-8 shrink-0 rounded-full object-cover" />
                    {:else}
                      <div class="flex h-8 w-8 shrink-0 items-center justify-center rounded-full bg-[var(--accent)]/15 text-xs font-semibold text-[var(--accent)]">{(xunleiAuth.account || 'X').slice(0, 1)}</div>
                    {/if}
                    <div class="min-w-0 flex-1">
                      <div class="flex items-center gap-1.5">
                        <span class="truncate text-xs font-semibold">{xunleiAuth.account || appStore.t('settings.xunleiUser')}</span>
                        {#if xunleiAuth.vip_label}
                          <span class="shrink-0 rounded bg-amber-500/15 px-1.5 py-0.5 text-[10px] font-medium text-amber-600 dark:text-amber-400">{xunleiAuth.vip_label}</span>
                        {/if}
                      </div>
                      {#if xunleiAuth.daily_limit}
                        <div class="mt-0.5 line-clamp-2 text-[10px] opacity-55">{xunleiAuth.daily_limit}</div>
                      {/if}
                    </div>
                  </div>
                  <button type="button" onclick={askXunleiLogout} disabled={loggingOutXunlei} class="k-pill k-tap h-7 shrink-0 rounded-full bg-red-500/12 px-3 text-[11px] font-medium text-red-600 dark:text-red-400">
                    {loggingOutXunlei ? appStore.t('settings.loggingOut') : appStore.t('settings.logoutShort')}
                  </button>
                {:else if loadingXunleiAuth || (!xunleiAuthLoaded && (dlEngineLoading['xunlei'] || !xlSt || xlSt?.running))}
                  <span class="inline-flex items-center gap-1.5 text-[11px] opacity-60">
                    <ActivitySpinner class="h-3 w-3" />
                    {appStore.t('settings.checkingAccount')}
                  </span>
                {:else if xlSt?.running}
                  <span class="text-xs opacity-65">{appStore.t('settings.notLoggedIn')}</span>
                  <button type="button" onclick={openXunleiLoginModal} class="k-pill k-tap h-7 rounded-full bg-[var(--accent)] px-3.5 text-[11px] font-medium text-white">{appStore.t('auth.login')}</button>
                {:else}
                  <span class="text-[11px] opacity-55">{appStore.t('settings.xunleiEnableHint')}</span>
                {/if}
              {:else}
                <span class="text-[11px] opacity-55">{appStore.t('settings.xunleiEnableHint')}</span>
              {/if}
            </div>
          {/if}

          <div class="grid gap-3 sm:grid-cols-2">
            {#if eng === 'qb'}
              <label class="space-y-1"><span class="opacity-70">{appStore.t('settings.webuiUrl')}</span><input bind:value={qbUrl} placeholder="http://127.0.0.1:8080" class="k-input w-full rounded-xl px-3 py-2" /></label>
              <label class="space-y-1"><span class="opacity-70">{appStore.t('settings.dlSavePath')}</span><input bind:value={qbSavePath} placeholder={rootDir || '/mnt/data'} class="k-input w-full rounded-xl px-3 py-2" /></label>
              <label class="space-y-1"><span class="opacity-70">{appStore.t('settings.username')}</span><input bind:value={qbUsername} placeholder="admin" class="k-input w-full rounded-xl px-3 py-2" /></label>
              <label class="space-y-1"><span class="opacity-70">{appStore.t('auth.password')}</span><input type="password" autocomplete="new-password" bind:value={qbPassword} placeholder={qbHasPassword ? appStore.t('settings.pwSavedHint') : appStore.t('settings.qbPwPh')} class="k-input w-full rounded-xl px-3 py-2" /></label>
            {:else if eng === 'aria2'}
              <label class="space-y-1"><span class="opacity-70">{appStore.t('settings.rpcAddr')}</span><input bind:value={aria2RpcUrl} placeholder="http://127.0.0.1:6060/jsonrpc" class="k-input w-full rounded-xl px-3 py-2" /></label>
              <label class="space-y-1"><span class="opacity-70">{appStore.t('settings.dlSavePath')}</span><input bind:value={aria2SavePath} placeholder={rootDir || '/mnt/data'} class="k-input w-full rounded-xl px-3 py-2" /></label>
              <label class="space-y-1 sm:col-span-2"><span class="opacity-70">{appStore.t('settings.rpcSecret')}</span><input type="password" autocomplete="new-password" bind:value={aria2Secret} placeholder={aria2HasSecret ? appStore.t('settings.pwSavedHint') : appStore.t('settings.aria2SecretPh')} class="k-input w-full rounded-xl px-3 py-2" /></label>
            {:else if eng === 'transmission'}
              <label class="space-y-1"><span class="opacity-70">{appStore.t('settings.rpcAddr')}</span><input bind:value={trRpcUrl} placeholder="http://127.0.0.1:9090/transmission/rpc" class="k-input w-full rounded-xl px-3 py-2" /></label>
              <label class="space-y-1"><span class="opacity-70">{appStore.t('settings.dlSavePath')}</span><input bind:value={trSavePath} placeholder={rootDir || '/mnt/data'} class="k-input w-full rounded-xl px-3 py-2" /></label>
              <label class="space-y-1"><span class="opacity-70">{appStore.t('settings.username')}{appStore.t('settings.optionalParen')}</span><input bind:value={trUsername} placeholder={appStore.t('settings.noAuthPh')} class="k-input w-full rounded-xl px-3 py-2" /></label>
              <label class="space-y-1"><span class="opacity-70">{appStore.t('auth.password')}{appStore.t('settings.optionalParen')}</span><input type="password" autocomplete="new-password" bind:value={trPassword} placeholder={trHasPassword ? appStore.t('settings.pwSavedHint') : appStore.t('settings.noPassPh')} class="k-input w-full rounded-xl px-3 py-2" /></label>
            {:else}
              <label class="space-y-1"><span class="opacity-70">{appStore.t('settings.serviceUrl')}</span><input bind:value={xlUrl} placeholder="http://127.0.0.1:7070" class="k-input w-full rounded-xl px-3 py-2" /></label>
              <label class="space-y-1"><span class="opacity-70">{appStore.t('settings.dlSavePath')}</span><input bind:value={xlSavePath} placeholder={rootDir || '/mnt/data'} class="k-input w-full rounded-xl px-3 py-2" /></label>
            {/if}
          </div>
          <div class="flex justify-end pt-1">
            <button
              type="button"
              onclick={applyDownloaderSettings}
              disabled={savingDl}
              class="k-pill k-tap h-9 rounded-full bg-[var(--accent)] px-5 text-xs font-medium text-white shadow hover:brightness-110 disabled:opacity-50"
            >{savingDl ? appStore.t('settings.savingAll') : appStore.t('settings.saveAllParams')}</button>
          </div>

        {:else if activeSubPanel.kind === 'ui_login'}
          <div class="flex items-center justify-between gap-2">
            <span class="opacity-65">{appStore.lang === 'en' ? 'Choose a login layout and preview live' : appStore.lang === 'zh-tw' ? '選擇登入頁版面，可隨時全螢幕即時預覽' : '选择登录页布局，可随时全屏实时预览'}</span>
            <button
              type="button"
              onclick={() => {
                previewUi();
                appStore.pushNavLayer('login-preview');
                loginPreviewOpen = true;
              }}
              class="k-pill k-tap h-7.5 gap-1.5 rounded-full bg-[var(--accent-15)] px-3 text-[11px] font-medium text-[var(--accent)] hover:bg-[var(--accent-25)]"
            >
              <svg viewBox="0 0 24 24" width="13" height="13" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M1 12s4-8 11-8 11 8 11 8-4 8-11 8-11-8-11-8z" /><circle cx="12" cy="12" r="3" /></svg>
              <span>{appStore.t('settings.previewLoginBtn')}</span>
            </button>
          </div>
          <div class="grid grid-cols-2 gap-2.5 sm:grid-cols-3">
            {#each LOGIN_STYLE_OPTIONS as opt (opt.id)}
              {@const active = normalizeLoginStyle(uiDraft.login_style) === opt.id}
              <button
                type="button"
                onclick={() => { uiDraft.login_style = opt.id; previewUi(); }}
                class="k-tap flex flex-col gap-2 rounded-2xl p-2.5 text-left transition-[background-color,box-shadow] duration-200 {active
                  ? 'bg-[var(--accent-14)] shadow-xs'
                  : 'bg-black/[0.03] hover:bg-black/[0.055] dark:bg-white/[0.04] dark:hover:bg-white/[0.07]'}"
              >
                <div class="relative aspect-[16/10] w-full overflow-hidden rounded-xl bg-black/[0.06] dark:bg-black/35">
                  {#if opt.id === 'elevated'}
                    <div class="flex h-full w-full items-center justify-center p-2" style="background: var(--bg-page);">
                      <div class="flex h-full w-3/5 flex-col items-center justify-center gap-1 rounded-lg bg-white/75 p-1.5 shadow-sm dark:bg-white/12">
                        <span class="h-2.5 w-2.5 rounded-md bg-[var(--accent)]"></span>
                        <span class="h-1 w-4/5 rounded-full bg-current opacity-20"></span>
                        <span class="h-1 w-4/5 rounded-full bg-current opacity-20"></span>
                        <span class="h-1.5 w-4/5 rounded-full bg-[var(--accent)] opacity-85"></span>
                      </div>
                    </div>
                  {:else if opt.id === 'split'}
                    <div class="grid h-full w-full grid-cols-[1.1fr_1fr]">
                      <div class="flex flex-col justify-between p-1.5" style="background: var(--bg-sidebar); border-right: 1px solid var(--border-subtle);">
                        <span class="h-2 w-2 rounded-sm bg-white/90"></span>
                        <div class="space-y-0.5"><span class="block h-1 w-4/5 rounded-full bg-white/80"></span><span class="block h-1 w-3/5 rounded-full bg-white/40"></span></div>
                      </div>
                      <div class="flex flex-col justify-center gap-1 bg-white/85 p-1.5 dark:bg-slate-900/90">
                        <span class="h-1 w-full rounded-sm bg-current opacity-20"></span>
                        <span class="h-1 w-full rounded-sm bg-current opacity-20"></span>
                        <span class="h-1.5 w-full rounded-sm bg-[var(--accent)]"></span>
                      </div>
                    </div>
                  {:else if opt.id === 'focused'}
                    <div class="flex h-full w-full items-center justify-center p-2" style="background: var(--bg-page);">
                      <div class="relative flex h-full w-3/5 flex-col justify-center gap-1 overflow-hidden rounded-md bg-slate-900/90 p-1.5">
                        <div class="absolute inset-x-0 top-0 h-[1.5px] bg-[var(--accent)]"></div>
                        <div class="flex items-center gap-1"><span class="h-2 w-2 rounded-sm bg-[var(--accent)]"></span><span class="h-1 w-1/2 rounded-full bg-white/60"></span></div>
                        <span class="h-1 w-full rounded-sm bg-white/15"></span>
                        <span class="h-1.5 w-full rounded-sm bg-[var(--accent)]"></span>
                      </div>
                    </div>
                  {:else if opt.id === 'clock'}
                    <div class="flex h-full w-full items-end justify-between p-1.5" style="background: var(--bg-sidebar);">
                      <div class="space-y-0.5 pb-0.5"><span class="block h-2 w-6 rounded-sm bg-white/85"></span><span class="block h-1 w-4 rounded-full bg-white/45"></span></div>
                      <div class="flex h-4/5 w-[46%] flex-col justify-center gap-1 rounded-md bg-white/75 p-1 shadow dark:bg-white/15">
                        <span class="h-1 w-full rounded-sm bg-current opacity-25"></span>
                        <span class="h-1.5 w-full rounded-full bg-[var(--accent)]"></span>
                      </div>
                    </div>
                  {:else}
                    <div class="flex h-full w-full flex-col items-center justify-center gap-1 p-2">
                      <span class="h-2.5 w-2.5 rounded-md bg-[var(--accent)] opacity-85"></span>
                      <span class="h-1 w-1/2 rounded-full bg-current opacity-20"></span>
                      <span class="h-1 w-1/2 rounded-full bg-current opacity-20"></span>
                      <span class="h-1.5 w-1/2 rounded-full bg-[var(--accent)]"></span>
                    </div>
                  {/if}
                </div>
                <div class="min-w-0 px-0.5">
                  <div class="truncate text-[11.5px] font-semibold {active ? 'text-[var(--accent)]' : ''}">{opt.label}</div>
                  <div class="truncate text-[10px] opacity-55">{opt.desc}</div>
                </div>
              </button>
            {/each}
          </div>

        {:else if activeSubPanel.kind === 'ui_colors'}
          <!-- 图案背景与自定义壁纸 -->
          <div class="space-y-2">
            <div class="flex items-center justify-between">
              <span class="opacity-70">{appStore.t('settings.bgPatternLabel')}</span>
              <input bind:this={bgFileInput} type="file" accept="image/png,image/jpeg,image/webp,image/gif,image/svg+xml,image/*" class="hidden" onchange={onUploadCustomBg} />
              <button
                type="button"
                disabled={uploadingBg}
                onclick={() => bgFileInput?.click()}
                class="k-pill k-tap h-7 gap-1.5 rounded-full bg-[var(--accent-15)] px-3 text-[11px] font-medium text-[var(--accent)] disabled:opacity-90"
              >
                {#if uploadingBg}
                  <span class="tabular-nums">{bgUploadPhase === 'compressing' ? appStore.t('settings.optimizingImg') : `${bgUploadPct}%`}</span>
                {:else}
                  <span>{appStore.t('settings.uploadBgBtn')}</span>
                {/if}
              </button>
            </div>
            {#if uploadingBg}
              <div class="flex items-center gap-2 pt-0.5">
                <div class="h-1.5 flex-1 overflow-hidden rounded-full bg-black/8 dark:bg-white/10">
                  <div
                    class="h-full rounded-full bg-[var(--accent)] transition-[width] duration-150 ease-out"
                    style="width: {bgUploadPhase === 'compressing' ? 16 : Math.max(6, bgUploadPct)}%"
                  ></div>
                </div>
                <span class="shrink-0 text-[10.5px] font-medium opacity-65 tabular-nums">
                  {bgUploadPhase === 'compressing' ? appStore.t('settings.optimizingImg') : `${bgUploadPct}%`}
                </span>
              </div>
            {/if}
            <div class="flex flex-wrap gap-1.5">
              {#each PATTERN_PRESETS as pat}
                <button
                  type="button"
                  onclick={() => { uiDraft.bg_pattern = pat.id; previewUi(); }}
                  class="k-pill k-tap h-7 rounded-full px-3 text-[11px] transition-colors {uiDraft.bg_pattern === pat.id
                    ? 'bg-[var(--accent-15)] font-medium text-[var(--accent)]'
                    : 'bg-black/[0.04] hover:bg-black/[0.07] dark:bg-white/[0.06] dark:hover:bg-white/[0.10]'}"
                >{pat.label}</button>
              {/each}
            </div>
            {#if uiDraft.bg_pattern === 'custom'}
              <input bind:value={uiDraft.bg_custom} oninput={() => previewUi()} placeholder={appStore.t('settings.bgUrlPh')} class="k-input mt-1 w-full rounded-xl px-3 py-2 text-xs" />
            {/if}
          </div>

          <!-- 强调色 -->
          <div class="space-y-2">
            <div class="flex items-center justify-between">
              <span class="opacity-70">{appStore.t('settings.accentColorLabel')}</span>
              <span class="font-mono text-[11px] opacity-60">{uiDraft.accent_color}</span>
            </div>
            <div class="flex flex-wrap items-center gap-2">
              {#each ACCENT_PRESETS as p}
                <button
                  type="button"
                  onclick={() => { uiDraft.accent_color = p.hex; previewUi(); }}
                  title={p.name}
                  class="k-tap h-7 w-7 rounded-full transition {(uiDraft.accent_color || '').toLowerCase() === p.hex ? 'scale-110 ring-2 ring-[var(--accent)] ring-offset-2 ring-offset-transparent' : 'opacity-85 hover:opacity-100'}"
                  style="background: {p.hex};"
                ></button>
              {/each}
              <label class="k-pill k-tap h-7 cursor-pointer rounded-full bg-black/[0.06] px-2.5 text-[11px] dark:bg-white/10">
                <input type="color" value={uiDraft.accent_color || '#0a84ff'} oninput={(e) => { uiDraft.accent_color = (e.currentTarget as HTMLInputElement).value; previewUi(); }} class="h-4 w-4 cursor-pointer rounded-full border-0 bg-transparent p-0" />
                <span>{appStore.t('common.custom')}</span>
              </label>
            </div>
          </div>

          <!-- 页面背景色 -->
          <div class="space-y-2">
            <div class="flex items-center justify-between">
              <span class="opacity-70">{appStore.t('settings.bgColorLabel')}</span>
              <span class="font-mono text-[11px] opacity-60">{uiDraft.bg_color || appStore.t('common.default')}</span>
            </div>
            <div class="flex flex-wrap items-center gap-1.5">
              {#each BG_PRESETS as p}
                <button
                  type="button"
                  onclick={() => { uiDraft.bg_color = p.hex; previewUi(); }}
                  class="k-pill k-tap h-7 rounded-full px-2.5 text-[11px] transition-colors {(uiDraft.bg_color || '').toLowerCase() === p.hex ? 'bg-[var(--accent-15)] font-medium text-[var(--accent)]' : 'bg-black/[0.04] hover:bg-black/[0.07] dark:bg-white/[0.06] dark:hover:bg-white/[0.10]'}"
                >
                  {#if p.hex}<span class="h-2.5 w-2.5 rounded-full shadow-xs" style="background: {p.hex};"></span>{/if}
                  <span>{p.label}</span>
                </button>
              {/each}
              <label class="k-pill k-tap h-7 cursor-pointer rounded-full bg-black/[0.06] px-2.5 text-[11px] dark:bg-white/10">
                <input type="color" value={uiDraft.bg_color || '#000000'} oninput={(e) => { uiDraft.bg_color = (e.currentTarget as HTMLInputElement).value; previewUi(); }} class="h-4 w-4 cursor-pointer rounded-full border-0 bg-transparent p-0" />
                <span>{appStore.t('common.pickColor')}</span>
              </label>
            </div>
          </div>

          <!-- 卡片表面色 -->
          <div class="space-y-2">
            <div class="flex items-center justify-between">
              <span class="opacity-70">{appStore.t('settings.surfaceColorLabel')}</span>
              <span class="font-mono text-[11px] opacity-60">{uiDraft.surface_color || appStore.t('common.auto')}</span>
            </div>
            <div class="flex flex-wrap items-center gap-1.5">
              {#each SURFACE_PRESETS as p}
                <button
                  type="button"
                  onclick={() => { uiDraft.surface_color = p.hex; previewUi(); }}
                  class="k-pill k-tap h-7 rounded-full px-2.5 text-[11px] transition-colors {(uiDraft.surface_color || '').toLowerCase() === p.hex ? 'bg-[var(--accent-15)] font-medium text-[var(--accent)]' : 'bg-black/[0.04] hover:bg-black/[0.07] dark:bg-white/[0.06] dark:hover:bg-white/[0.10]'}"
                >
                  {#if p.hex}<span class="h-2.5 w-2.5 rounded-full shadow-xs" style="background: {p.hex};"></span>{/if}
                  <span>{p.label}</span>
                </button>
              {/each}
              <label class="k-pill k-tap h-7 cursor-pointer rounded-full bg-black/[0.06] px-2.5 text-[11px] dark:bg-white/10">
                <input type="color" value={uiDraft.surface_color || '#161618'} oninput={(e) => { uiDraft.surface_color = (e.currentTarget as HTMLInputElement).value; previewUi(); }} class="h-4 w-4 cursor-pointer rounded-full border-0 bg-transparent p-0" />
                <span>{appStore.t('common.pickColor')}</span>
              </label>
            </div>
          </div>

        {:else if activeSubPanel.kind === 'ui_icons'}
          <div class="grid grid-cols-2 gap-2.5">
            {#each ICON_PACK_OPTIONS as pk}
              <button
                type="button"
                onclick={() => { uiDraft.icon_pack = pk.id; previewUi(); }}
                class="k-tap flex flex-col items-center gap-2 rounded-2xl p-4 transition-[background-color,box-shadow] duration-200 {uiDraft.icon_pack === pk.id
                  ? 'bg-[var(--accent-14)] shadow-xs'
                  : 'bg-black/[0.03] hover:bg-black/[0.055] dark:bg-white/[0.04] dark:hover:bg-white/[0.07]'}"
              >
                <div class="flex items-center gap-2">
                  <FileIcon isDir={true} name="Folder" mime="" pack={pk.id} size="sm" />
                  <FileIcon isDir={false} name="archive.zip" mime="application/zip" pack={pk.id} size="sm" />
                </div>
                <span class="text-xs font-medium">{pk.label}</span>
              </button>
            {/each}
          </div>

        {:else if activeSubPanel.kind === 'ui_brand'}
          <div class="flex flex-wrap items-center justify-between gap-3">
            <div class="flex items-center gap-3">
              <div class="k-checker-bg flex h-12 w-12 shrink-0 items-center justify-center rounded-2xl p-1.5">
                <img src={getEffectiveSiteIcon(uiDraft)} alt="site-icon" class="h-9 w-9 object-contain drop-shadow-[0_2px_6px_rgba(0,0,0,0.2)]" />
              </div>
              <p class="text-[11px] opacity-65">{appStore.lang === 'en' ? 'Cutout PNG icons or custom upload' : appStore.lang === 'zh-tw' ? '內建透明底鏤空 PNG 圖示，也支援自訂上傳' : '内置透明底镂空 PNG 图标，也支持自定义上传'}</p>
            </div>
            <div class="flex items-center gap-1.5">
              <input bind:this={iconFileInput} type="file" accept="image/png,image/jpeg,image/webp,image/svg+xml,image/x-icon,.ico,image/*" class="hidden" onchange={onUploadSiteIcon} />
              <button type="button" disabled={uploadingIcon} onclick={() => iconFileInput?.click()} class="k-pill k-tap h-8 rounded-full bg-black/[0.06] px-3 text-xs font-medium disabled:opacity-80 dark:bg-white/10">
                {#if uploadingIcon}
                  <span class="tabular-nums">{iconUploadPhase === 'compressing' ? appStore.t('settings.optimizingImg') : `${iconUploadPct}%`}</span>
                {:else}
                  {appStore.t('settings.uploadWebIcon')}
                {/if}
              </button>
              {#if uiDraft.site_icon_url}
                <button type="button" onclick={() => { uiDraft.site_icon_url = ''; previewUi(); }} class="k-pill k-tap h-8 rounded-full bg-red-500/12 px-3 text-xs text-red-400">
                  {appStore.t('settings.clearIcon')}
                </button>
              {/if}
            </div>
          </div>
          {#if uploadingIcon}
            <div class="flex items-center gap-2">
              <div class="h-1.5 flex-1 overflow-hidden rounded-full bg-black/8 dark:bg-white/10">
                <div
                  class="h-full rounded-full bg-[var(--accent)] transition-[width] duration-150 ease-out"
                  style="width: {iconUploadPhase === 'compressing' ? 16 : Math.max(6, iconUploadPct)}%"
                ></div>
              </div>
              <span class="shrink-0 text-[10.5px] font-medium opacity-65 tabular-nums">
                {iconUploadPhase === 'compressing' ? appStore.t('settings.optimizingImg') : `${iconUploadPct}%`}
              </span>
            </div>
          {/if}

          <div class="grid grid-cols-3 gap-2 sm:grid-cols-6">
            {#each BUILTIN_WEB_ICONS as ic (ic.id)}
              {@const activeIcon = getEffectiveSiteIcon(uiDraft) === ic.url}
              <button
                type="button"
                onclick={() => {

                  uiDraft.site_icon_url = ic.url;
                  previewUi();
                }}
                class="k-tap flex flex-col items-center gap-1.5 rounded-2xl p-2 transition-[background-color,box-shadow] duration-200 {activeIcon
                  ? 'bg-[var(--accent-14)] shadow-xs'
                  : 'bg-black/[0.03] hover:bg-black/[0.055] dark:bg-white/[0.04] dark:hover:bg-white/[0.07]'}"
              >
                <div class="k-checker-bg flex h-10 w-10 items-center justify-center rounded-xl p-1">
                  <img src={ic.url} alt={appStore.lang === 'en' ? ic.labelEn : appStore.lang === 'zh-tw' ? ic.labelTw : ic.label} class="h-8 w-8 object-contain" />
                </div>
                <span class="truncate text-[10.5px] font-medium opacity-85">{appStore.lang === 'en' ? ic.labelEn : appStore.lang === 'zh-tw' ? ic.labelTw : ic.label}</span>
              </button>
            {/each}
          </div>

          <div class="grid gap-3">
            <label class="space-y-1"><span class="opacity-70">{appStore.t('settings.siteTitleLabel')}</span><input bind:value={uiDraft.site_title} oninput={() => previewUi()} placeholder="KoraFS" class="k-input w-full rounded-xl px-3 py-2" /></label>
            <label class="space-y-1"><span class="opacity-70">{appStore.t('settings.loginTitleLabel')}</span><input bind:value={uiDraft.login_title} placeholder="KoraFS" class="k-input w-full rounded-xl px-3 py-2" /></label>
            <label class="space-y-1"><span class="opacity-70">{appStore.t('settings.loginSubLabel')}</span><input bind:value={uiDraft.login_subtitle} placeholder={appStore.t('settings.loginSubPh')} class="k-input w-full rounded-xl px-3 py-2" /></label>
            <label class="space-y-1"><span class="opacity-70">{appStore.t('settings.loginNoticeLabel')}</span><input bind:value={uiDraft.login_notice} placeholder={appStore.t('settings.loginNoticePh')} class="k-input w-full rounded-xl px-3 py-2" /></label>
          </div>
          <div class="flex justify-end pt-1">
            <button onclick={saveUiSettings} disabled={savingUi} class="k-pill k-tap h-9 rounded-full bg-[var(--accent)] px-5 text-xs font-medium text-white shadow hover:brightness-110 disabled:opacity-50">
              {savingUi ? appStore.t('common.saving') : appStore.t('settings.saveUiBtn')}
            </button>
          </div>

        {:else if activeSubPanel.kind === 'about_oss'}
          <div class="space-y-1.5">
            {#each ossProjects as item}
              <div class="flex flex-wrap items-center justify-between gap-2 rounded-2xl bg-black/[0.03] px-3.5 py-2.5 dark:bg-white/[0.04]">
                <div>
                  <div class="font-medium">{item.name}</div>
                  <div class="text-[11px] opacity-60">{item.role}</div>
                </div>
                <span class="k-pill h-5 rounded-full bg-black/[0.06] px-2.5 text-[10px] opacity-75 dark:bg-white/10">{item.license}</span>
              </div>
            {/each}
          </div>

        {:else if activeSubPanel.kind === 'about_disclaimer'}
          <div class="space-y-2.5 rounded-2xl bg-black/[0.03] p-4 text-[12px] leading-relaxed opacity-80 dark:bg-white/[0.04]">
            <p>{appStore.t('settings.disclaimer1')}</p>
            <p>{appStore.t('settings.disclaimer2')}</p>
            <p>{appStore.t('settings.disclaimer3')}</p>
          </div>
        {/if}
      </div>
      {/key}
    </div>
  </div>
{/if}

<!-- 宿主机逐级可视化目录选择器弹窗 -->
{#if hostDirPicker}
  <div
    use:portal
    use:backdropClose={() => (hostDirPicker = null)}
    class="k-anim-backdrop fixed inset-0 z-[75] flex items-end justify-center bg-black/60 sm:items-center sm:p-4"
  >
    <div class="glass-float k-anim-sheet flex max-h-[82dvh] w-full max-w-lg flex-col gap-3 rounded-t-3xl p-4 pb-[calc(1rem+env(safe-area-inset-bottom,0px))] text-xs shadow-lg sm:rounded-xl sm:p-5">
      <div class="flex items-center justify-between gap-2">
        <span class="text-sm font-semibold">{appStore.t('settings.chooseServerDir')}</span>
        <button
          type="button"
          onclick={() => (hostDirPicker = null)}
          class="k-tap flex h-8 w-8 shrink-0 items-center justify-center rounded-full bg-black/6 hover:bg-black/10 dark:bg-white/10 dark:hover:bg-white/15"
          title={appStore.t('common.close')}
          aria-label={appStore.t('common.close')}
        >
          <svg viewBox="0 0 24 24" width="16" height="16" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round"><path d="M18 6L6 18M6 6l12 12" /></svg>
        </button>
      </div>

      <div class="flex items-center justify-between gap-2 rounded-2xl bg-black/5 px-3 py-2 dark:bg-white/8">
        <button
          type="button"
          disabled={!hostDirPicker.parent || hostDirPicker.parent === hostDirPicker.current}
          onclick={() => hostDirPicker && browseHostDir(hostDirPicker.parent)}
          class="k-pill k-tap h-7 shrink-0 rounded-full bg-black/8 px-2.5 disabled:opacity-35 dark:bg-white/12"
        >↑ {appStore.t('fs.goUp')}</button>
        <span class="min-w-0 flex-1 truncate font-mono text-[11.5px]">{hostDirPicker.current}</span>
      </div>

      <div class="min-h-[240px] flex-1 space-y-0.5 overflow-y-auto rounded-2xl bg-black/[0.03] p-1.5 dark:bg-white/[0.04]">
        {#if hostDirPicker.loading}
          <div class="flex min-h-[220px] items-center justify-center"><ActivitySpinner class="h-5 w-5 opacity-75" label={appStore.t('app.loading')} /></div>
        {:else if hostDirPicker.dirs.length === 0}
          <div class="flex min-h-[220px] items-center justify-center opacity-50">{appStore.t('archive.noSubdirs')}</div>
        {:else}
          {#each hostDirPicker.dirs as d}
            <button
              type="button"
              onclick={() => browseHostDir(d.path)}
              class="flex w-full items-center justify-between rounded-xl px-3 py-2.5 text-left transition-colors hover:bg-black/[0.05] dark:hover:bg-white/[0.08]"
            >
              <span class="truncate font-medium">📁 {d.name}</span>
              <span class="opacity-45">→</span>
            </button>
          {/each}
        {/if}
      </div>

      <div class="flex justify-end gap-2 pt-1">
        <button type="button" onclick={() => (hostDirPicker = null)} class="k-pill k-tap h-9 rounded-full bg-black/6 px-4 dark:bg-white/10">{appStore.t('common.cancel')}</button>
        <button
          type="button"
          onclick={() => {
            if (hostDirPicker) {
              hostDirPicker.onPick(hostDirPicker.current);
              hostDirPicker = null;
            }
          }}
          class="k-pill k-tap h-9 rounded-full bg-[var(--accent)] px-5 font-medium text-white shadow"
        >{appStore.t('common.selectCurDir')}</button>
      </div>
    </div>
  </div>
{/if}

{#if dlActionConfirm}
  <div
    use:portal
    use:backdropClose={() => (dlActionConfirm = null)}
    role="dialog"
    aria-modal="true"
    tabindex="-1"
    class="fixed inset-0 z-[95] flex items-center justify-center bg-black/55 p-4"
  >
    <div
      role="presentation"
      class="glass-float k-anim-modal w-full max-w-sm space-y-4 rounded-xl p-5 shadow-lg"
    >
      <div class="space-y-1.5">
        <div class="text-[15px] font-semibold">{dlActionConfirm.title}</div>
        <p class="text-xs leading-relaxed opacity-75">
          {dlActionConfirm.desc}
        </p>
      </div>
      <div class="flex justify-end gap-2">
        <button
          type="button"
          onclick={() => (dlActionConfirm = null)}
          class="k-pill k-tap h-8 rounded-full bg-black/6 px-4 text-xs dark:bg-white/10"
        >{appStore.t('common.cancel')}</button>
        <button
          type="button"
          onclick={runConfirmedDlAction}
          class="k-pill k-tap h-8 rounded-full px-4 text-xs font-medium text-white shadow {dlActionConfirm.danger ? 'bg-red-600 hover:bg-red-500' : 'bg-[var(--accent)] hover:brightness-110'}"
        >{dlActionConfirm.confirmText}</button>
      </div>
    </div>
  </div>
{/if}

<!-- 登录页实时全屏预览弹窗 -->
{#if loginPreviewOpen}
  <div
    use:portal
    class="fixed inset-0 z-[110] overflow-hidden bg-transparent"
  >
    <Login
      previewMode={true}
      previewUi={uiDraft}
      onClosePreview={() => (loginPreviewOpen = false)}
      onSelectPreviewStyle={(st) => {
        uiDraft.login_style = st;
        previewUi();
      }}
      onTogglePreviewTheme={() => {
        appStore.toggleQuickTheme(false);
        uiDraft.theme_preset = appStore.ui.theme_preset;
        uiDraft.default_theme = appStore.ui.default_theme;
        uiDraft.accent_color = appStore.ui.accent_color;
        uiDraft.bg_color = appStore.ui.bg_color;
        uiDraft.surface_color = appStore.ui.surface_color;
        uiDraft.glass_opacity = appStore.ui.glass_opacity;
      }}
    />
  </div>
{/if}
