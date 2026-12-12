<script lang="ts">
  import { onDestroy, onMount } from 'svelte';
  import { api } from '../../shared/api/client';
  import { appStore, DEFAULT_UI, THEME_PRESETS, getEffectiveSiteIcon, type UiConfig } from '../../shared/stores/app.svelte';
  import { copyText } from '../../shared/utils/clipboard';
  import { backdropClose } from '../../shared/actions/backdrop';
  import { portal } from '../../shared/actions/portal';
  import FileIcon from '../../shared/components/FileIcon.svelte';
  import TopMenuButton from '../../shared/components/TopMenuButton.svelte';
  import UserAvatar from '../../shared/components/UserAvatar.svelte';

  type SubPage = 'home' | 'directory' | 'webdav' | 'shares' | 'account' | 'downloaders' | 'ui' | 'about';

  const VALID_SUB_PAGES: SubPage[] = ['home', 'directory', 'webdav', 'shares', 'account', 'downloaders', 'ui', 'about'];
  let subPage = $state<SubPage>(
    appStore.settingsTargetSection && VALID_SUB_PAGES.includes(appStore.settingsTargetSection as SubPage)
      ? (appStore.settingsTargetSection as SubPage)
      : 'home'
  );
  $effect(() => {
    const target = appStore.settingsTargetSection;
    if (target && VALID_SUB_PAGES.includes(target as SubPage)) {
      subPage = target as SubPage;
      appStore.settingsTargetSection = null;
    }
  });
  $effect(() => {
    appStore.settingsSection = subPage;
  });
  let isDesktop = $state(typeof window !== 'undefined' && window.innerWidth >= 1024);
  const isAdmin = $derived(appStore.user?.role === 'admin');
  const activeSection = $derived<SubPage>(
    isDesktop && subPage === 'home' ? (isAdmin ? 'directory' : 'shares') : subPage
  );

  let loading = $state(true);
  let banner = $state<{ text: string; kind: 'ok' | 'err' } | null>(null);
  let appVersion = $state('v1.0.0');

  // 界面语言、图案背景、自定义壁纸、图标主题与站点图标
  let uiDraft = $state<UiConfig>({ ...DEFAULT_UI });
  let savingUi = $state(false);
  let uploadingBg = $state(false);
  let bgUploadPct = $state(0);
  let bgUploadPhase = $state<'compressing' | 'uploading'>('uploading');
  let uploadingIcon = $state(false);
  let bgFileInput = $state<HTMLInputElement>();
  let iconFileInput = $state<HTMLInputElement>();

  const LANG_OPTIONS = [
    { id: 'zh-cn', label: '简体中文' },
    { id: 'zh-tw', label: '繁體中文' },
    { id: 'en', label: 'English' },
  ];

  const PATTERN_PRESETS = [
    { id: 'liquid_mesh', label: '液态流光' },
    { id: 'sky_bloom', label: '晴空微光' },
    { id: 'obsidian_silk', label: '曜石丝绒' },
    { id: 'mist_veil', label: '晨雾轻纱' },
    { id: '', label: '纯色' },
    { id: 'aurora', label: '极光' },
    { id: 'dots', label: '微点' },
    { id: 'grid', label: '网格' },
    { id: 'custom', label: '自定义壁纸' },
  ];

  const ICON_PACK_OPTIONS = [
    { id: 'folded', label: '折角质感' },
    { id: 'vivid', label: '灵动实色' },
    { id: 'minimal', label: '极简线性' },
    { id: 'pastel', label: '轻透柔彩' },
  ];

  const PILL_STYLE_OPTIONS = [
    { id: 'glass', label: '毛玻璃' },
    { id: 'soft', label: '柔和' },
    { id: 'solid', label: '纯色' },
    { id: 'outline', label: '描边' },
  ];

  const LOGIN_STYLE_OPTIONS = [
    { id: 'centered', label: '居中卡片' },
    { id: 'floating', label: '悬浮居中' },
    { id: 'card', label: '描边聚焦' },
    { id: 'minimal', label: '极简无框' },
  ];

  const ACCENT_PRESETS = [
    { name: '晴空蓝', hex: '#0a84ff' },
    { name: '靛蓝紫', hex: '#5e5ce6' },
    { name: '星云紫', hex: '#bf5af2' },
    { name: '玫瑰红', hex: '#ff375f' },
    { name: '琥珀橙', hex: '#ff9f0a' },
    { name: '翡翠绿', hex: '#30d158' },
    { name: '冰川青', hex: '#32ade6' },
  ];

  const BG_PRESETS = [
    { label: '默认暗黑', hex: '' },
    { label: 'OLED 纯黑', hex: '#000000' },
    { label: '深空夜蓝', hex: '#09111e' },
    { label: '石墨深灰', hex: '#111317' },
    { label: '柔雾浅灰', hex: '#f2f2f7' },
    { label: '暖白宣纸', hex: '#f6f3ec' },
  ];

  const SURFACE_PRESETS = [
    { label: '自动适配', hex: '' },
    { label: '深炭卡片', hex: '#161618' },
    { label: '夜蓝卡片', hex: '#121c2e' },
    { label: '纯净白卡', hex: '#ffffff' },
    { label: '象牙暖卡', hex: '#fffdf8' },
  ];

  // 存储目录（彻底移除外链/投屏访问基址）
  let rootDir = $state('');
  let savingDir = $state(false);

  // 可视化宿主机目录选择器（供存储目录、WebDAV 目录、子账号目录共用）
  let hostDirPicker = $state<{
    current: string;
    parent: string;
    dirs: Array<{ name: string; path: string }>;
    loading: boolean;
    onPick: (picked: string) => void;
  } | null>(null);

  async function openHostDirPicker(initialPath: string, onPick: (picked: string) => void) {
    hostDirPicker = { current: initialPath || rootDir || '/', parent: '', dirs: [], loading: true, onPick };
    await browseHostDir(initialPath || rootDir || '');
  }

  async function browseHostDir(targetPath: string) {
    if (!hostDirPicker) return;
    hostDirPicker.loading = true;
    try {
      const res = await api<{ current: string; parent: string; dirs: Array<{ name: string; path: string }> }>(
        `/settings/dirs?path=${encodeURIComponent(targetPath)}`
      );
      if (hostDirPicker) {
        hostDirPicker.current = res.current;
        hostDirPicker.parent = res.parent;
        hostDirPicker.dirs = res.dirs || [];
      }
    } catch (e: any) {
      showBanner(appStore.err(e?.message), 'err');
    } finally {
      if (hostDirPicker) hostDirPicker.loading = false;
    }
  }

  // 内置 WebDAV 状态与显式连接信息
  let davEnabled = $state(false);
  let davPort = $state(4918);
  let davRootDir = $state('');
  let davReadonly = $state(false);
  let davUsername = $state('webdav');
  let davPassword = $state('');
  let davUrl = $state('');
  let davStatus = $state<{ enabled: boolean; running: boolean; port: number; message: string }>({
    enabled: false,
    running: false,
    port: 4918,
    message: '未启用',
  });
  let savingDav = $state(false);

  // 分享管理（所有账号均可见但严格隔离本人创建的分享）
  interface ManagedShare {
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
  let pendingBgFile = $state<File | null>(null);
  let pendingBgPreview = '';
  let pendingIconFile = $state<File | null>(null);
  let pendingIconPreview = '';
  let sharesLoading = $state(false);
  let customShareDaysMap = $state<Record<string, number>>({});

  // 当前账号设置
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
    editRootDir: string;
    editReadonly: boolean;
    editPassword: string;
    saving: boolean;
  }
  let managedUsers = $state<ManagedUser[]>([]);
  let createUsername = $state('');
  let createPassword = $state('');
  let createRole = $state<'user' | 'admin'>('user');
  let createRootDir = $state('');
  let createReadonly = $state(true);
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
  let qbUrl = $state('http://127.0.0.1:8081');
  let qbUsername = $state('admin');
  let qbPassword = $state('');
  let qbHasPassword = $state(false);
  let qbSavePath = $state('');

  let aria2Enabled = $state(false);
  let aria2RpcUrl = $state('http://127.0.0.1:6800/jsonrpc');
  let aria2Secret = $state('');
  let aria2HasSecret = $state(false);
  let aria2SavePath = $state('');

  let trEnabled = $state(false);
  let trRpcUrl = $state('http://127.0.0.1:9091/transmission/rpc');
  let trUsername = $state('');
  let trPassword = $state('');
  let trHasPassword = $state(false);
  let trSavePath = $state('');

  let xlEnabled = $state(false);
  let xlUrl = $state('http://127.0.0.1:2345');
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

  let dlExpanded = $state<Record<string, boolean>>({});
  let dlStatuses = $state<Record<string, DownloaderRuntimeStatus>>(appStore.dlStatusesCache ?? {});
  const qbSt = $derived(dlStatuses['qb']);
  const a2St = $derived(dlStatuses['aria2']);
  const trSt = $derived(dlStatuses['transmission']);
  const xlSt = $derived(dlStatuses['xunlei']);
  let loadingDlStatuses = $state(false);
  let xunleiAuth = $state<XunleiAuthStatus | null>(null);
  let loadingXunleiAuth = $state(false);
  let loggingOutXunlei = $state(false);
  let showXunleiLoginModal = $state(false);
  let xunleiIframeKey = $state(0);
  let dlStatusesLoaded = $state(false);
  let webdavLoaded = $state(false);
  let usersLoaded = $state(false);
  let sharesLoaded = $state(false);

  $effect(() => {
    const sec = isDesktop ? activeSection : subPage;
    if (sec === 'downloaders' && isAdmin && !dlStatusesLoaded && !loadingDlStatuses) {
      dlStatusesLoaded = true;
      void loadDownloaderStatuses().then(() => {
        if (xlEnabled) void loadXunleiAuthStatus();
      });
    } else if (sec === 'webdav' && !webdavLoaded) {
      webdavLoaded = true;
      void loadWebDav();
    } else if (sec === 'account' && isAdmin && !usersLoaded) {
      usersLoaded = true;
      void loadManagedUsers();
    } else if (sec === 'shares' && !sharesLoaded) {
      sharesLoaded = true;
      void loadMyShares();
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
  let updateError = $state('');
  let updateInfo = $state<{
    current_version: string;
    latest_version: string;
    has_update: boolean;
    release_url: string;
    notes: string;
    published_at: string;
  } | null>(null);

  const ossProjects = [
    { name: 'Rust / Tokio / Axum / Socket2', license: 'MIT / Apache-2.0', role: '后端服务与路由' },
    { name: 'SQLx / SQLite WAL + FTS5', license: 'MIT', role: '高并发本地元数据存储与毫秒级全文索引' },
    { name: 'Svelte 5 / Vite / Tailwind CSS', license: 'MIT', role: '响应式跨终端界面框架' },
    { name: 'ArtPlayer / hls.js / JASSUB', license: 'MIT / Apache-2.0', role: '全格式流媒体、统计面板与字幕渲染' },
    { name: 'read-excel-file / JSZip', license: 'MIT', role: '浏览器端安全零依赖 Word / Excel / PPT 预览与编辑' },
    { name: 'FFmpeg (NVENC/QSV/VAAPI/RKMPP)', license: 'LGPL / GPL', role: '宿主机硬件加速转码、抽轨与缩略图' },
    { name: '7-Zip', license: 'LGPL', role: '多核流式压缩、加密校验与零落盘预览' },
    { name: 'qBittorrent / aria2 / Transmission / 迅雷', license: 'GPL-2.0 / MIT', role: '离线下载引擎' },
  ];

  // 关于标题严格仅显示“关于” / “About”，不附带站点名或其他文字
  const aboutLabel = $derived(appStore.lang === 'en' ? 'About' : appStore.lang === 'zh-tw' ? '關於' : '关于');
  const settingsRootTitle = $derived(appStore.t('nav.settings'));

  const pageTitle = $derived.by(() => {
    if (isDesktop || subPage === 'home') return settingsRootTitle;
    switch (subPage) {
      case 'directory': return appStore.lang === 'en' ? 'Storage Directory' : appStore.lang === 'zh-tw' ? '儲存目錄' : '存储目录';
      case 'webdav': return 'WebDAV';
      case 'shares': return appStore.t('share.navTitle');
      case 'account': return isAdmin
        ? (appStore.lang === 'en' ? 'Accounts' : appStore.lang === 'zh-tw' ? '帳號管理' : '账号管理')
        : (appStore.lang === 'en' ? 'Account Settings' : appStore.lang === 'zh-tw' ? '帳號設定' : '账号设置');
      case 'downloaders': return appStore.lang === 'en' ? 'Downloaders' : appStore.lang === 'zh-tw' ? '下載器設定' : '下载器调用设置';
      case 'ui': return appStore.lang === 'en' ? 'Interface' : '界面';
      case 'about': return aboutLabel;
      default: return settingsRootTitle;
    }
  });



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
    if (hostDirPicker) {
      hostDirPicker = null;
      return;
    }
    if (!isDesktop && subPage !== 'home') {
      subPage = 'home';
    } else {
      appStore.activeTab = 'files';
    }
  }

  function previewUi() {
    appStore.applyUi(uiDraft);
  }

  function resetUiColors() {
    uiDraft.accent_color = DEFAULT_UI.accent_color;
    uiDraft.bg_color = '';
    uiDraft.surface_color = '';
    uiDraft.bg_pattern = '';
    previewUi();
  }

  function applyThemePreset(presetId: string) {
    const found = THEME_PRESETS.find((t) => t.id === presetId);
    if (!found) return;
    if (pendingBgPreview) {
      URL.revokeObjectURL(pendingBgPreview);
      pendingBgPreview = '';
    }
    pendingBgFile = null;
    uiDraft = { ...uiDraft, ...found.config, bg_custom: '' };
    previewUi();
  }

  async function saveUiSettings() {
    savingUi = true;
    try {
      if (pendingBgFile && uiDraft.bg_pattern === 'custom') {
        uploadingBg = true;
        bgUploadPct = 0;
        bgUploadPhase = pendingBgFile.size > 450 * 1024 ? 'compressing' : 'uploading';
        const { blob, contentType } = await optimizeBgImage(pendingBgFile);
        bgUploadPhase = 'uploading';
        const data = await uploadBinaryWithProgress('/api/v1/settings/bg', blob, contentType, (pct) => {
          bgUploadPct = pct;
        });
        uiDraft.bg_custom = data.url;
        if (pendingBgPreview) {
          URL.revokeObjectURL(pendingBgPreview);
          pendingBgPreview = '';
        }
        pendingBgFile = null;
        uploadingBg = false;
      } else if (uiDraft.bg_pattern !== 'custom' && pendingBgFile) {
        if (pendingBgPreview) {
          URL.revokeObjectURL(pendingBgPreview);
          pendingBgPreview = '';
        }
        pendingBgFile = null;
      }

      if (pendingIconFile) {
        uploadingIcon = true;
        const res = await fetch('/api/v1/settings/icon', {
          method: 'POST',
          credentials: 'include',
          headers: { 'Content-Type': pendingIconFile.type || 'application/octet-stream' },
          body: pendingIconFile,
        });
        const data = await res.json().catch(() => ({}));
        if (!res.ok) throw new Error(data.error || res.statusText);
        uiDraft.site_icon_url = data.url;
        if (pendingIconPreview) {
          URL.revokeObjectURL(pendingIconPreview);
          pendingIconPreview = '';
        }
        pendingIconFile = null;
        uploadingIcon = false;
      }

      await api('/settings', {
        method: 'PUT',
        body: JSON.stringify({ ui: uiDraft }),
      });
      appStore.applyUi(uiDraft, { saveCache: true });
      showBanner(appStore.t('settings.uiSaved'));
    } catch (err: any) {
      showBanner(appStore.err(err?.message), 'err');
    } finally {
      uploadingBg = false;
      uploadingIcon = false;
      savingUi = false;
    }
  }

  async function optimizeBgImage(file: File): Promise<{ blob: Blob; contentType: string }> {
    const mime = (file.type || '').toLowerCase();
    // 动图 GIF、矢量 SVG 或本身已足够轻量的图片直接原样上传
    if (mime === 'image/gif' || mime === 'image/svg+xml' || file.size <= 450 * 1024) {
      return { blob: file, contentType: file.type || 'application/octet-stream' };
    }
    try {
      const bmp = await createImageBitmap(file);
      const maxEdge = 2560;
      const scale = Math.min(1, maxEdge / Math.max(bmp.width, bmp.height));
      const w = Math.max(1, Math.round(bmp.width * scale));
      const h = Math.max(1, Math.round(bmp.height * scale));
      const canvas = document.createElement('canvas');
      canvas.width = w;
      canvas.height = h;
      const ctx = canvas.getContext('2d');
      if (!ctx) {
        bmp.close();
        return { blob: file, contentType: file.type || 'application/octet-stream' };
      }
      ctx.drawImage(bmp, 0, 0, w, h);
      bmp.close();
      const webpBlob = await new Promise<Blob | null>((resolve) =>
        canvas.toBlob((b) => resolve(b), 'image/webp', 0.86)
      );
      if (webpBlob && webpBlob.size > 0 && webpBlob.size < file.size) {
        return { blob: webpBlob, contentType: 'image/webp' };
      }
    } catch {}
    return { blob: file, contentType: file.type || 'application/octet-stream' };
  }

  function uploadBinaryWithProgress(
    url: string,
    body: Blob,
    contentType: string,
    onProgress: (pct: number) => void
  ): Promise<any> {
    return new Promise((resolve, reject) => {
      const xhr = new XMLHttpRequest();
      xhr.open('POST', url, true);
      xhr.withCredentials = true;
      xhr.setRequestHeader('Content-Type', contentType);
      xhr.upload.onprogress = (ev) => {
        if (ev.lengthComputable && ev.total > 0) {
          onProgress(Math.min(99, Math.round((ev.loaded / ev.total) * 100)));
        }
      };
      xhr.onload = () => {
        onProgress(100);
        let data: any = {};
        try {
          data = JSON.parse(xhr.responseText || '{}');
        } catch {}
        if (xhr.status >= 200 && xhr.status < 300) {
          resolve(data);
        } else {
          reject(new Error(data.error || data.message || xhr.statusText || `HTTP ${xhr.status}`));
        }
      };
      xhr.onerror = () => reject(new Error('网络连接中断，上传失败'));
      xhr.onabort = () => reject(new Error('上传已取消'));
      xhr.send(body);
    });
  }

  async function onUploadCustomBg(e: Event) {
    const file = (e.currentTarget as HTMLInputElement).files?.[0];
    (e.currentTarget as HTMLInputElement).value = '';
    if (!file) return;
    if (pendingBgPreview) URL.revokeObjectURL(pendingBgPreview);
    pendingBgFile = file;
    pendingBgPreview = URL.createObjectURL(file);
    uiDraft.bg_pattern = 'custom';
    uiDraft.bg_custom = pendingBgPreview;
    previewUi();
  }

  async function onUploadSiteIcon(e: Event) {
    const file = (e.currentTarget as HTMLInputElement).files?.[0];
    (e.currentTarget as HTMLInputElement).value = '';
    if (!file) return;
    if (pendingIconPreview) URL.revokeObjectURL(pendingIconPreview);
    pendingIconFile = file;
    pendingIconPreview = URL.createObjectURL(file);
    uiDraft.site_icon_url = pendingIconPreview;
    previewUi();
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
      davPassword = res.password || '';
      davUrl = res.url || '';
      if (res.status) davStatus = res.status;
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
      if (res.status) davStatus = res.status;
      if (res.enabled && !res.status?.running) {
        showBanner(res.status?.message || 'WebDAV 启动异常', 'err');
      } else {
        showBanner(res.enabled ? 'WebDAV 服务已启动并通过实时探活校验' : 'WebDAV 服务已关闭');
      }
    } catch (err: any) {
      showBanner(appStore.err(err?.message), 'err');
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
    } catch (err: any) {
      showBanner(appStore.err(err?.message), 'err');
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
      showBanner('分享有效期已更新');
    } catch (err: any) {
      showBanner(appStore.err(err?.message), 'err');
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
    } catch (err: any) {
      showBanner(appStore.err(err?.message), 'err');
    }
  }

  function toggleShareToken(token: string) {
    const next = new Set(selectedShareTokens);
    if (next.has(token)) next.delete(token);
    else next.add(token);
    selectedShareTokens = next;
  }

  function toggleSelectAllShares() {
    const allTokens = myShares.map((s) => s.token);
    const allChecked = allTokens.length > 0 && allTokens.every((t) => selectedShareTokens.has(t));
    selectedShareTokens = allChecked ? new Set() : new Set(allTokens);
  }

  async function batchCancelShares() {
    const tokens = myShares.filter((s) => selectedShareTokens.has(s.token)).map((s) => s.token);
    if (tokens.length === 0 || batchCancellingShares) return;
    batchCancellingShares = true;
    try {
      await api('/shares/batch-delete', {
        method: 'POST',
        body: JSON.stringify({ tokens }),
      });
      const removed = new Set(tokens);
      myShares = myShares.filter((x) => !removed.has(x.token));
      selectedShareTokens = new Set();
      showBanner(appStore.t('share.cancelledBatch', { n: tokens.length }));
    } catch (err: any) {
      showBanner(appStore.err(err?.message), 'err');
    } finally {
      batchCancellingShares = false;
    }
  }

  function fmtExpiry(ts: number): string {
    if (!ts || ts <= 0) return appStore.t('share.permanentTag');
    const d = new Date(ts * 1000);
    return appStore.t('share.expiresAt', {
      time: `${d.getFullYear()}-${String(d.getMonth() + 1).padStart(2, '0')}-${String(d.getDate()).padStart(2, '0')} ${String(d.getHours()).padStart(2, '0')}:${String(d.getMinutes()).padStart(2, '0')}`,
    });
  }

  async function loadManagedUsers() {
    if (!isAdmin) return;
    try {
      const list = await api<Array<{ id: number; username: string; role: string; root_dir: string; readonly: boolean }>>('/admin/users');
      managedUsers = list.map((u) => ({
        ...u,
        editRootDir: u.root_dir || '',
        editReadonly: Boolean(u.readonly),
        editPassword: '',
        saving: false,
      }));
    } catch {}
  }

  async function createNewUser() {
    if (!createUsername.trim() || createPassword.length < 6) {
      showBanner(appStore.t('settings.pwMinErr'), 'err');
      return;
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
        }),
      });
      createUsername = '';
      createPassword = '';
      createRootDir = '';
      createRole = 'user';
      createReadonly = true;
      await loadManagedUsers();
      showBanner(appStore.t('settings.userCreated'));
    } catch (err: any) {
      showBanner(appStore.err(err?.message), 'err');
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
          new_password: u.editPassword || undefined,
        }),
      });
      u.editPassword = '';
      await loadManagedUsers();
      showBanner(appStore.t('settings.userUpdated', { user: u.username }));
    } catch (err: any) {
      showBanner(appStore.err(err?.message), 'err');
    } finally {
      u.saving = false;
    }
  }

  async function removeManagedUser(u: ManagedUser) {
    try {
      await api(`/admin/users/${u.id}`, { method: 'DELETE' });
      await loadManagedUsers();
      showBanner(appStore.t('settings.userDeleted', { user: u.username }));
    } catch (err: any) {
      showBanner(appStore.err(err?.message), 'err');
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
      qbUrl = qb.url || 'http://127.0.0.1:8081';
      qbUsername = qb.username || 'admin';
      qbHasPassword = Boolean(qb.has_password);
      qbSavePath = qb.save_path || '';
    }
    const a2 = res.downloaders?.aria2;
    if (a2) {
      aria2Enabled = Boolean(a2.enabled);
      aria2RpcUrl = a2.rpc_url || 'http://127.0.0.1:6800/jsonrpc';
      aria2HasSecret = Boolean(a2.has_secret);
      aria2SavePath = a2.save_path || '';
    }
    const tr = res.downloaders?.transmission;
    if (tr) {
      trEnabled = Boolean(tr.enabled);
      trRpcUrl = tr.rpc_url || 'http://127.0.0.1:9091/transmission/rpc';
      trUsername = tr.username || '';
      trHasPassword = Boolean(tr.has_password);
      trSavePath = tr.save_path || '';
    }
    const xl = res.downloaders?.xunlei;
    if (xl) {
      xlEnabled = Boolean(xl.enabled);
      xlUrl = xl.url || 'http://127.0.0.1:2345';
      xlSavePath = xl.save_path || '';
    }
  }

  async function loadAll() {
    if (!isAdmin) {
      newUsername = appStore.user?.username || '';
      loading = false;
      void api<{ version?: string }>('/health').then((h) => { if (h?.version) appVersion = h.version; }).catch(() => {});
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
        api<{ version?: string }>('/health').catch(() => ({ version: 'v1.0.0' })),
      ]);
      if (health.version) appVersion = health.version;
      appStore.settingsCache = res;
      hydrateSettingsPayload(res);
      // WebDAV / 多账号 / 分享列表改由切换对应分组时按需加载，显著加快进入设置页速度
    } catch (err: any) {
      showBanner(appStore.err(err?.message), 'err');
    } finally {
      loading = false;
    }
  }

  async function saveDirectorySettings() {
    if (!rootDir.trim()) {
      showBanner('工作目录路径不能为空', 'err');
      return;
    }
    savingDir = true;
    try {
      await api('/settings', {
        method: 'PUT',
        body: JSON.stringify({ root_dir: rootDir.trim() }),
      });
      appStore.currentMount = 'root';
      appStore.currentPath = '';
      showBanner('存储根目录已保存并即时生效');
    } catch (err: any) {
      showBanner(appStore.err(err?.message), 'err');
    } finally {
      savingDir = false;
    }
  }

  async function saveAccountSettings() {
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
          new_username: isAdmin ? newUsername.trim() || undefined : undefined,
          new_password: newPassword || undefined,
        }),
      });
      appStore.user = updated;
      newPassword = '';
      confirmPassword = '';
      showBanner(isAdmin ? appStore.t('settings.accountUpdated', { user: updated.username }) : appStore.t('settings.pwUpdated'));
    } catch (err: any) {
      showBanner(appStore.err(err?.message), 'err');
    } finally {
      savingAccount = false;
    }
  }

  async function loadDownloaderStatuses() {
    if (!isAdmin) return;
    loadingDlStatuses = true;
    try {
      const res = await api<{ root_dir: string; statuses: DownloaderRuntimeStatus[] }>('/settings/downloaders/status');
      const map: Record<string, DownloaderRuntimeStatus> = {};
      for (const s of res.statuses || []) {
        map[s.engine] = s;
      }
      dlStatuses = map;
    } catch {
      // 忽略首次静默探测失败
    } finally {
      loadingDlStatuses = false;
    }
  }

  const dlNameMap: Record<string, string> = {
    qb: 'qBittorrent',
    aria2: 'aria2',
    transmission: 'Transmission',
    xunlei: '迅雷',
  };

  async function loadXunleiAuthStatus(autoCloseOnLogin = false) {
    if (!isAdmin || loadingXunleiAuth) return;
    loadingXunleiAuth = true;
    try {
      const res = await api<XunleiAuthStatus>('/downloads/xunlei/auth');
      xunleiAuth = res;
      if (autoCloseOnLogin && res.logged_in && showXunleiLoginModal) {
        showXunleiLoginModal = false;
        showBanner(res.account ? `迅雷已登录：${res.account}` : '迅雷登录成功');
      }
    } catch {
      xunleiAuth = null;
    } finally {
      loadingXunleiAuth = false;
    }
  }

  function openXunleiLoginModal() {
    xunleiIframeKey += 1;
    showXunleiLoginModal = true;
    void loadXunleiAuthStatus(true);
  }

  function askXunleiLogout() {
    dlActionConfirm = {
      kind: 'xunlei-logout',
      engine: 'xunlei',
      title: '注销迅雷账号？',
      desc: '将退出当前迅雷登录状态，已下载的本地文件不受影响。',
      confirmText: '确认注销',
      danger: true,
    };
  }

  async function executeXunleiLogout() {
    loggingOutXunlei = true;
    try {
      const res = await api<XunleiAuthStatus>('/downloads/xunlei/logout', { method: 'POST' });
      xunleiAuth = res;
      showXunleiLoginModal = false;
      showBanner('迅雷账号已注销');
    } catch (err: any) {
      showBanner(appStore.err(err?.message), 'err');
    } finally {
      loggingOutXunlei = false;
    }
  }

  function toggleDlAdvanced(engine: string) {
    dlExpanded = { ...dlExpanded, [engine]: !dlExpanded[engine] };
  }

  function dlStageLabel(engine: string): { text: string; cls: string; spinning?: boolean } | null {
    const stage = dlInstallStage[engine] || 'idle';
    if (stage === 'installing') {
      return { text: '安装中...', cls: 'bg-[var(--accent)]/15 text-[var(--accent)]', spinning: true };
    }
    if (stage === 'installed') {
      return { text: '安装成功', cls: 'bg-emerald-500/18 text-emerald-600 dark:text-emerald-400' };
    }
    if (stage === 'starting') {
      return { text: '启动中...', cls: 'bg-[var(--accent)]/15 text-[var(--accent)]', spinning: true };
    }
    if (stage === 'started') {
      return { text: '已启动', cls: 'bg-emerald-500/18 text-emerald-600 dark:text-emerald-400' };
    }
    if (stage === 'updating') {
      return { text: '更新中...', cls: 'bg-[var(--accent)]/15 text-[var(--accent)]', spinning: true };
    }
    if (stage === 'updated') {
      return { text: '更新成功', cls: 'bg-emerald-500/18 text-emerald-600 dark:text-emerald-400' };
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

  async function checkDownloaderVersions() {
    if (!isAdmin) return;
    checkingDlVersions = true;
    try {
      const res = await api<{ versions: DownloaderVersionInfo[] }>('/settings/downloaders/versions');
      const map: Record<string, DownloaderVersionInfo> = {};
      for (const v of res.versions || []) map[v.engine] = v;
      dlVersions = map;
    } catch (err: any) {
      showBanner(appStore.err(err?.message), 'err');
    } finally {
      checkingDlVersions = false;
    }
  }

  function askInstallOrUpdateDownloader(engine: string, isInstalled: boolean) {
    const label = dlNameMap[engine] || engine;
    const latest = dlVersions[engine]?.latest_version;
    if (isInstalled) {
      dlActionConfirm = {
        kind: 'update',
        engine,
        title: `更新 ${label}？`,
        desc: latest ? `将更新至 v${latest} 并自动重启服务，过程无旧版本残留。` : `将检查并更新 ${label} 至最新版本，自动重启服务。`,
        confirmText: '确认更新',
      };
    } else {
      dlActionConfirm = {
        kind: 'install',
        engine,
        title: `安装 ${label}？`,
        desc: `将在本机安装 ${label}，安装完成后可通过开关启用。`,
        confirmText: '确认安装',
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
      showBanner(res.result?.message || (res.ok ? '操作成功' : '操作失败'), res.ok ? 'ok' : 'err');
      void checkDownloaderVersions();
    } catch (err: any) {
      dlInstallStage = { ...dlInstallStage, [engine]: 'idle' };
      showBanner(appStore.err(err?.message), 'err');
    } finally {
      updatingDlEngine = null;
    }
  }

  function askUninstallDownloader(engine: string) {
    const label = dlNameMap[engine] || engine;
    dlActionConfirm = {
      kind: 'uninstall',
      engine,
      title: `彻底卸载 ${label}？`,
      desc: '将停止进程并卸载程序及配置，已下载的文件不受影响。',
      confirmText: '确认彻底卸载',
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
      dlInstallStage = { ...dlInstallStage, [engine]: 'idle' };
      if (engine === 'qb') { qbEnabled = false; qbUrl = ''; qbUsername = ''; qbPassword = ''; qbHasPassword = false; }
      else if (engine === 'aria2') { aria2Enabled = false; aria2RpcUrl = ''; aria2Secret = ''; aria2HasSecret = false; }
      else if (engine === 'transmission') { trEnabled = false; trRpcUrl = ''; trUsername = ''; trPassword = ''; trHasPassword = false; }
      else if (engine === 'xunlei') { xlEnabled = false; xlUrl = 'http://127.0.0.1:2345'; xlSavePath = ''; xunleiAuth = null; showXunleiLoginModal = false; }
      showBanner(res.result?.message || (res.ok ? '已彻底卸载' : '卸载未完全完成'), res.ok ? 'ok' : 'err');
      void checkDownloaderVersions();
    } catch (err: any) {
      showBanner(appStore.err(err?.message), 'err');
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
    testingDl = true;
    testResult = null;
    try {
      testResult = await api('/settings/downloaders/test', {
        method: 'POST',
        body: JSON.stringify({
          qbittorrent: qbEnabled
            ? { url: qbUrl.trim(), username: qbUsername.trim(), password: qbPassword || undefined }
            : null,
          aria2: aria2Enabled
            ? { rpc_url: aria2RpcUrl.trim(), secret: aria2Secret || undefined }
            : null,
          transmission: trEnabled
            ? { rpc_url: trRpcUrl.trim(), username: trUsername.trim(), password: trPassword || undefined }
            : null,
          xunlei: xlEnabled
            ? { url: xlUrl.trim() }
            : null,
        }),
      });
    } catch (err: any) {
      showBanner(appStore.err(err?.message), 'err');
    } finally {
      testingDl = false;
    }
  }

  function applyDownloaderSettings() {
    const toInstall: string[] = [];
    if (qbEnabled && !dlStatuses['qb']?.installed) toInstall.push(dlNameMap.qb);
    if (aria2Enabled && !dlStatuses['aria2']?.installed) toInstall.push(dlNameMap.aria2);
    if (trEnabled && !dlStatuses['transmission']?.installed) toInstall.push(dlNameMap.transmission);
    if (xlEnabled && !dlStatuses['xunlei']?.installed) toInstall.push(dlNameMap.xunlei);
    if (toInstall.length > 0) {
      dlActionConfirm = {
        kind: 'save-install',
        title: '确认安装并保存？',
        desc: `将自动安装并启动：${toInstall.join('、')}。如安装或启动失败，对应勾选将自动取消。`,
        confirmText: '确认安装并保存',
      };
      return;
    }
    void executeApplyDownloaderSettings();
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
        provision?: ProvisionResult[];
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
      }

      if (failedMsgs.length > 0) {
        showBanner(failedMsgs.join('；'), 'err');
      } else {
        showBanner('下载器配置已保存');
      }
    } catch (err: any) {
      const nextStage = { ...dlInstallStage };
      for (const eng of pendingInstall) {
        nextStage[eng] = 'idle';
        setEngineEnabledFlag(eng, false);
      }
      dlInstallStage = nextStage;
      showBanner(appStore.err(err?.message), 'err');
    } finally {
      savingDl = false;
    }
  }

  async function checkUpdate() {
    checkingUpdate = true;
    updateError = '';
    try {
      updateInfo = await api('/system/update');
    } catch (err: any) {
      updateError = appStore.err(err?.message);
    } finally {
      checkingUpdate = false;
    }
  }

  async function logout() {
    await api('/auth/logout', { method: 'POST' }).catch(() => {});
    appStore.user = null;
  }

  const navItems = $derived<Array<{ key: SubPage; label: string; desc: string; badge?: string }>>(
    isAdmin
      ? [
          { key: 'directory', label: appStore.lang === 'en' ? 'Storage Directory' : appStore.lang === 'zh-tw' ? '儲存目錄' : '存储目录', desc: '管理服务器主存储根目录', badge: rootDir || '' },
          { key: 'webdav', label: 'WebDAV', desc: appStore.t('webdav.navDesc'), badge: davStatus.running ? appStore.t('webdav.running') : appStore.t('webdav.stopped') },
          { key: 'shares', label: appStore.t('share.navTitle'), desc: appStore.t('share.navDesc'), badge: `${myShares.length}` },
          { key: 'account', label: appStore.lang === 'en' ? 'Accounts' : appStore.lang === 'zh-tw' ? '帳號管理' : '账号管理', desc: '多账号创建、目录隔离与只读/修改权限', badge: `${managedUsers.length || 1}` },
          { key: 'downloaders', label: appStore.lang === 'en' ? 'Downloaders' : appStore.lang === 'zh-tw' ? '下載器設定' : '下载器调用设置', desc: 'qBittorrent / aria2 / Transmission / 迅雷' },
          { key: 'ui', label: appStore.lang === 'en' ? 'Interface' : '界面', desc: '多语言、配色、简约图案/自定义壁纸、多套图标与站点图标' },
          { key: 'about', label: aboutLabel, desc: '版本信息、检查更新、开源致谢与免责声明', badge: appVersion },
        ]
      : [
          { key: 'shares', label: appStore.t('share.navTitle'), desc: appStore.t('share.navDesc'), badge: `${myShares.length}` },
          { key: 'account', label: appStore.lang === 'en' ? 'Account Settings' : appStore.lang === 'zh-tw' ? '帳號設定' : '账号设置', desc: '查看当前账号信息与修改密码', badge: appStore.user?.username || '' },
          { key: 'about', label: aboutLabel, desc: '版本信息、开源致谢与免责声明', badge: appVersion },
        ]
  );

  function selectNav(key: SubPage) {
    banner = null;
    subPage = key;
    if (key === 'shares') loadMyShares();
    else if (key === 'webdav') loadWebDav();
    else if (key === 'account' && isAdmin) loadManagedUsers();
  }

  let mqCleanup: (() => void) | null = null;

  onMount(() => {
    if (typeof window !== 'undefined') {
      const mq = window.matchMedia('(min-width: 1024px)');
      isDesktop = mq.matches;
      const listener = (e: MediaQueryListEvent) => {
        isDesktop = e.matches;
      };
      mq.addEventListener('change', listener);
      mqCleanup = () => mq.removeEventListener('change', listener);
    }
    appStore.backHandler = () => {
      handleBack();
      return true;
    };
    loadAll();
  });

  onDestroy(() => {
    mqCleanup?.();
    if (appStore.backHandler) appStore.backHandler = null;
  });
</script>

<div class="mx-auto w-full max-w-[1920px] space-y-3.5 px-3 pt-2 pb-6 sm:px-6 sm:pt-3.5 lg:px-10 2xl:px-12">
  <!-- 顶部导航（与主界面 / 离线下载像素级对齐） -->
  <div class="flex h-11 items-center justify-between gap-2">
    <div class="flex min-w-0 items-center gap-2">
      <button
        onclick={handleBack}
        class="k-tap -ml-1 flex h-9 w-9 shrink-0 items-center justify-center rounded-full hover:bg-black/8 dark:hover:bg-white/10"
        title={appStore.t('common.back')}
      >
        <svg viewBox="0 0 24 24" width="21" height="21" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M19 12H5M12 19l-7-7 7-7" /></svg>
      </button>
      <h1 class="truncate text-[17px] font-semibold leading-tight tracking-tight">{pageTitle}</h1>
    </div>
    <TopMenuButton />
  </div>

  {#if banner}
    <div
      use:portal
      class="k-toast k-anim-dock pointer-events-none fixed left-1/2 z-[85] max-w-[calc(100vw-2rem)] -translate-x-1/2 {banner.kind === 'err' ? 'k-toast-err' : 'k-toast-ok'}"
      style="top: calc(0.85rem + env(safe-area-inset-top, 0px));"
    >{banner.text}</div>
  {/if}

  {#if loading}
    <div class="glass-panel mx-auto max-w-5xl rounded-3xl p-8 text-center text-xs opacity-60">{appStore.t('app.loading')}</div>
  {:else}
    <div class="mx-auto w-full max-w-5xl lg:grid lg:grid-cols-[228px_minmax(0,1fr)] lg:items-start lg:gap-6">
      <!-- 桌面端双栏侧边导航（管理员与普通账号共享统一二级结构，普通账号绝不直接跳入密码页） -->
      <aside class="glass-panel hidden lg:flex lg:flex-col lg:gap-1 lg:rounded-2xl lg:p-2">
        {#each navItems as item (item.key)}
          <button
            onclick={() => selectNav(item.key)}
            class="k-tap flex items-center justify-between gap-2 rounded-xl px-3 py-2.5 text-left text-[13px] transition {activeSection === item.key ? 'bg-[var(--accent-15)] font-semibold text-[var(--accent)]' : 'opacity-80 hover:bg-black/5 hover:opacity-100 dark:hover:bg-white/8'}"
          >
            <span class="truncate">{item.label}</span>
            {#if item.badge}
              <span class="max-w-20 truncate text-[11px] opacity-60">{item.badge}</span>
            {/if}
          </button>
        {/each}
        <div class="my-1 border-t border-black/6 dark:border-white/8"></div>
        <button
          onclick={logout}
          class="k-tap rounded-xl px-3 py-2.5 text-left text-[13px] font-medium text-red-500 transition hover:bg-red-500/10 dark:text-red-400"
        >退出当前账号</button>
      </aside>

      {#key activeSection}
        <div class="k-anim-page min-w-0 space-y-3">
          {#if activeSection === 'home'}
            <!-- 移动端一级设置菜单列表 -->
            <div class="glass-panel divide-y divide-black/5 overflow-hidden rounded-3xl dark:divide-white/8">
              {#each navItems as item (item.key)}
                <button
                  onclick={() => selectNav(item.key)}
                  class="k-tap flex w-full items-center justify-between gap-3 px-4 py-3.5 text-left hover:bg-black/4 dark:hover:bg-white/6"
                >
                  <div class="min-w-0 flex-1">
                    <div class="text-sm font-medium">{item.label}</div>
                    <div class="mt-0.5 truncate text-[11px] opacity-60">{item.desc}</div>
                  </div>
                  <div class="flex shrink-0 items-center gap-2 text-xs opacity-65">
                    {#if item.badge}
                      <span class="max-w-28 truncate">{item.badge}</span>
                    {/if}
                    <span>›</span>
                  </div>
                </button>
              {/each}
            </div>

            <button
              onclick={logout}
              class="glass-panel k-pill k-tap h-10 w-full rounded-full text-xs font-medium text-red-500 hover:bg-red-500/10 dark:text-red-400"
            >退出当前账号</button>

          {:else if activeSection === 'directory' && isAdmin}
            <!-- 存储目录（已彻底移除外链/投屏基址，所有链接动态生成） -->
            <section class="glass-panel space-y-3.5 rounded-3xl p-4 sm:p-5">
              <div>
                <h2 class="text-sm font-semibold">存储目录</h2>
                <p class="mt-0.5 text-[11px] opacity-60">直接管理并展示该根目录下的全部文件与文件夹；分享与直链自动基于当前访问域名生成。</p>
              </div>
              <div class="space-y-1.5 text-xs">
                <span class="opacity-75">服务器工作根目录</span>
                <div class="flex gap-2">
                  <input
                    bind:value={rootDir}
                    placeholder="/mnt/data"
                    class="k-input min-w-0 flex-1 rounded-xl px-3 py-2.5"
                  />
                  <button
                    type="button"
                    onclick={() => openHostDirPicker(rootDir, (picked) => (rootDir = picked))}
                    class="k-pill k-tap h-10 shrink-0 rounded-xl bg-black/6 px-3.5 font-medium dark:bg-white/10"
                  >浏览选择</button>
                </div>
              </div>
              <div class="flex justify-end pt-1">
                <button
                  onclick={saveDirectorySettings}
                  disabled={savingDir}
                  class="k-pill k-tap h-9 rounded-full bg-[var(--accent)] px-5 text-xs font-medium text-white shadow hover:brightness-110 disabled:opacity-50"
                >{savingDir ? '保存中...' : '保存存储目录'}</button>
              </div>
            </section>

          {:else if activeSection === 'webdav' && isAdmin}
            <!-- 内置双栈 WebDAV 服务设置 + 实时探活状态 + 显式连接信息一键复制 -->
            <section class="glass-panel min-w-0 space-y-4 overflow-hidden rounded-3xl p-4 sm:p-5">
              <div class="flex flex-wrap items-center justify-between gap-2">
                <div class="min-w-0 flex-1">
                  <div class="flex flex-wrap items-center gap-2">
                    <h2 class="text-sm font-semibold">内置 WebDAV 服务</h2>
                    <span
                      class="k-pill max-w-full truncate h-5 rounded-full px-2.5 text-[11px] font-medium {davStatus.running
                        ? 'bg-emerald-500/15 text-emerald-500 dark:text-emerald-400'
                        : davStatus.enabled
                          ? 'bg-red-500/15 text-red-400'
                          : 'bg-black/6 opacity-70 dark:bg-white/10'}"
                    >
                      {davStatus.running ? appStore.t('webdav.running') : davStatus.message || appStore.t('webdav.stopped')}
                    </span>
                  </div>
                  <p class="mt-0.5 text-[11px] opacity-60">保存时自动检测端口占用并执行实时 OPTIONS 探活校验</p>
                </div>
                <label class="flex shrink-0 cursor-pointer items-center gap-2 text-xs font-medium">
                  <span>启用 WebDAV</span>
                  <input type="checkbox" bind:checked={davEnabled} class="h-4 w-4 accent-[var(--accent)]" />
                </label>
              </div>

              {#if davEnabled && davUrl}
                <!-- 显式呈现的完整 WebDAV 连接信息与一键复制按钮 -->
                <div class="min-w-0 space-y-2.5 overflow-hidden rounded-2xl border border-[var(--accent-40)] bg-[var(--accent-10)] p-3.5 text-xs">
                  <div class="font-semibold text-[var(--accent)]">{appStore.t('webdav.connBoxTitle')}</div>
                  <div class="grid min-w-0 grid-cols-1 gap-2">
                    <div class="flex min-w-0 items-center justify-between gap-2 rounded-xl bg-black/5 px-3 py-2 dark:bg-black/25">
                      <div class="min-w-0 flex-1">
                        <div class="text-[10.5px] opacity-60">{appStore.t('webdav.address')}</div>
                        <div class="truncate font-mono font-medium select-all">{davUrl}</div>
                      </div>
                      <button type="button" onclick={() => copyAndToast(davUrl)} class="k-pill k-tap h-7 shrink-0 rounded-full bg-[var(--accent)] px-3 text-[11px] font-medium text-white">{appStore.t('common.copy')}</button>
                    </div>
                    <div class="grid min-w-0 grid-cols-1 gap-2 sm:grid-cols-2">
                      <div class="flex min-w-0 items-center justify-between gap-2 rounded-xl bg-black/5 px-3 py-2 dark:bg-black/25">
                        <div class="min-w-0 flex-1">
                          <div class="text-[10.5px] opacity-60">WebDAV 账号</div>
                          <div class="truncate font-mono font-medium select-all">{davUsername}</div>
                        </div>
                        <button type="button" onclick={() => copyAndToast(davUsername)} class="k-pill k-tap h-7 shrink-0 rounded-full bg-black/10 px-3 text-[11px] font-medium dark:bg-white/15">{appStore.t('common.copy')}</button>
                      </div>
                      <div class="flex min-w-0 items-center justify-between gap-2 rounded-xl bg-black/5 px-3 py-2 dark:bg-black/25">
                        <div class="min-w-0 flex-1">
                          <div class="text-[10.5px] opacity-60">WebDAV 密码</div>
                          <div class="truncate font-mono font-medium select-all">{davPassword || '（未设置）'}</div>
                        </div>
                        {#if davPassword}
                          <button type="button" onclick={() => copyAndToast(davPassword)} class="k-pill k-tap h-7 shrink-0 rounded-full bg-black/10 px-3 text-[11px] font-medium dark:bg-white/15">{appStore.t('common.copy')}</button>
                        {/if}
                      </div>
                    </div>
                  </div>
                </div>
              {/if}

              <div class="grid min-w-0 grid-cols-1 gap-3 text-xs sm:grid-cols-2">
                <label class="min-w-0 space-y-1 sm:col-span-2">
                  <span class="opacity-75">{appStore.t('webdav.mountDir')}</span>
                  <div class="flex gap-2">
                    <input bind:value={davRootDir} placeholder={rootDir || '/mnt/data'} class="k-input min-w-0 flex-1 rounded-xl px-3 py-2" />
                    <button
                      type="button"
                      onclick={() => openHostDirPicker(davRootDir || rootDir, (picked) => (davRootDir = picked))}
                      class="k-pill k-tap h-9 shrink-0 rounded-xl bg-black/6 px-3 font-medium dark:bg-white/10"
                    >选择目录</button>
                  </div>
                </label>

                <label class="space-y-1">
                  <span class="opacity-75">{appStore.t('webdav.port')}</span>
                  <input type="number" min="1" max="65535" bind:value={davPort} class="k-input w-full rounded-xl px-3 py-2" />
                </label>

                <div class="space-y-1">
                  <span class="block opacity-75">访问权限</span>
                  <div class="inline-flex h-9 items-center gap-1 rounded-xl bg-black/5 p-1 dark:bg-white/8">
                    <button
                      type="button"
                      onclick={() => (davReadonly = false)}
                      class="k-pill k-tap h-7 rounded-lg px-3 {!davReadonly ? 'bg-[var(--accent)] font-medium text-white' : 'opacity-70'}"
                    >读写</button>
                    <button
                      type="button"
                      onclick={() => (davReadonly = true)}
                      class="k-pill k-tap h-7 rounded-lg px-3 {davReadonly ? 'bg-[var(--accent)] font-medium text-white' : 'opacity-70'}"
                    >只读</button>
                  </div>
                </div>

                <label class="space-y-1">
                  <span class="opacity-75">WebDAV 账号</span>
                  <input bind:value={davUsername} placeholder="webdav" class="k-input w-full rounded-xl px-3 py-2" />
                </label>

                <label class="space-y-1">
                  <span class="opacity-75">WebDAV 密码</span>
                  <input type="text" bind:value={davPassword} placeholder="请设置连接密码" class="k-input w-full rounded-xl px-3 py-2 font-mono" />
                </label>
              </div>

              <div class="flex justify-end pt-1">
                <button
                  onclick={saveWebDav}
                  disabled={savingDav}
                  class="k-pill k-tap h-9 rounded-full bg-[var(--accent)] px-5 text-xs font-medium text-white shadow hover:brightness-110 disabled:opacity-50"
                >{savingDav ? '探活保存中...' : appStore.t('webdav.saveBtn')}</button>
              </div>
            </section>

          {:else if activeSection === 'shares'}
            <!-- 分享管理：所有账号均可见且按账号严格隔离，显式展示文件名、有效期、下载次数、一键复制、改期与删除 -->
            <section class="glass-panel space-y-3.5 rounded-3xl p-4 sm:p-5">
              <div class="flex flex-wrap items-center justify-between gap-2">
                <div>
                  <h2 class="text-sm font-semibold">{appStore.t('share.navTitle')}</h2>
                  <p class="mt-0.5 text-[11px] opacity-60">{appStore.t('share.navDesc')}</p>
                </div>
                <div class="flex flex-wrap items-center gap-1.5">
                  {#if myShares.length > 0}
                    {@const allSharesChecked = myShares.length > 0 && myShares.every((x) => selectedShareTokens.has(x.token))}
                    <button
                      type="button"
                      onclick={toggleSelectAllShares}
                      class="k-pill k-tap h-7 rounded-full bg-black/6 px-3 text-xs dark:bg-white/10"
                    >{allSharesChecked ? appStore.t('share.deselectAll') : appStore.t('share.selectAll')}</button>
                    {#if selectedShareTokens.size > 0}
                      <button
                        type="button"
                        disabled={batchCancellingShares}
                        onclick={batchCancelShares}
                        class="k-pill k-tap h-7 rounded-full bg-red-600 px-3 text-xs font-medium text-white shadow hover:bg-red-500 disabled:opacity-50"
                      >{appStore.t('share.cancelSelected', { n: selectedShareTokens.size })}</button>
                    {/if}
                  {/if}
                  <button
                    type="button"
                    onclick={loadMyShares}
                    class="k-pill k-tap h-7 rounded-full bg-black/6 px-3 text-xs dark:bg-white/10"
                  >{appStore.t('common.refresh')}</button>
                </div>
              </div>

              {#if sharesLoading}
                <div class="py-8 text-center text-xs opacity-60">{appStore.t('app.loading')}</div>
              {:else if myShares.length === 0}
                <div class="rounded-2xl border border-dashed border-black/10 py-10 text-center text-xs opacity-55 dark:border-white/10">
                  {appStore.t('share.empty')}
                </div>
              {:else}
                <div class="space-y-2.5 text-xs">
                  {#each myShares as s (s.token)}
                    {@const shareChecked = selectedShareTokens.has(s.token)}
                    <div class="space-y-2.5 rounded-2xl border p-3.5 transition {shareChecked ? 'border-[var(--accent)] bg-[var(--accent-10)]' : 'border-black/8 dark:border-white/10'}">
                      <div class="flex flex-col gap-2.5 sm:flex-row sm:items-start sm:justify-between">
                        <div class="flex min-w-0 flex-1 items-start gap-2.5">
                          <input
                            type="checkbox"
                            checked={shareChecked}
                            onchange={() => toggleShareToken(s.token)}
                            class="mt-1 h-4 w-4 shrink-0 cursor-pointer accent-[var(--accent)]"
                          />
                          <div class="min-w-0 flex-1">
                          <div class="flex flex-wrap items-center gap-1.5">
                            <span class="truncate text-sm font-semibold">{s.filename || s.name || s.rel_path || s.path || '未知文件'}</span>
                            {#if s.is_dir}
                              <span class="k-pill h-5 shrink-0 rounded-full bg-black/6 px-2 text-[10px] dark:bg-white/10">ZIP</span>
                            {/if}
                            {#if isAdmin && s.created_by_username}
                              <span class="k-pill h-5 shrink-0 rounded-full bg-[var(--accent-15)] px-2 text-[10px] font-medium text-[var(--accent)]">{appStore.t('share.owner')}: {s.created_by_username}</span>
                            {/if}
                          </div>
                          {#if (s.rel_path || s.path) && (s.rel_path || s.path) !== (s.filename || s.name)}
                            <div class="mt-0.5 truncate font-mono text-[10.5px] opacity-50">{s.rel_path || s.path}</div>
                          {/if}
                          <div class="mt-1 flex flex-wrap items-center gap-2 text-[11px] opacity-65 tabular-nums">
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
                            onclick={() => deleteShareItem(s)}
                            class="k-pill k-tap h-7 rounded-full bg-red-500/12 px-3 text-[11px] font-medium text-red-500 hover:bg-red-500/20"
                          >{appStore.t('share.cancel')}</button>
                        </div>
                      </div>

                      <!-- 显式修改有效期按钮栏 -->
                      <div class="flex flex-wrap items-center gap-1.5 border-t border-black/6 pt-2 text-[11px] dark:border-white/8">
                        <span class="opacity-60">修改时限：</span>
                        {#each [[1, appStore.t('share.days1')], [7, appStore.t('share.days7')], [30, appStore.t('share.days30')], [0, appStore.t('share.forever')]] as [d, lbl]}
                          <button
                            type="button"
                            onclick={() => updateShareExpiry(s, Number(d))}
                            class="k-pill k-tap h-6 rounded-full bg-black/5 px-2.5 hover:bg-[var(--accent-15)] hover:text-[var(--accent)] dark:bg-white/8"
                          >{lbl}</button>
                        {/each}
                        <div class="ml-auto flex items-center gap-1">
                          <input
                            type="number"
                            min="1"
                            max="3650"
                            placeholder="天数"
                            value={customShareDaysMap[s.token] || ''}
                            oninput={(e) => {
                              customShareDaysMap[s.token] = Number((e.currentTarget as HTMLInputElement).value);
                            }}
                            class="k-input h-6 w-16 rounded-lg px-2 text-[11px]"
                          />
                          <button
                            type="button"
                            onclick={() => {
                              const d = Math.max(1, Math.round(Number(customShareDaysMap[s.token]) || 7));
                              updateShareExpiry(s, d);
                            }}
                            class="k-pill k-tap h-6 rounded-full bg-black/8 px-2.5 dark:bg-white/12"
                          >设定</button>
                        </div>
                      </div>
                    </div>
                  {/each}
                </div>
              {/if}
            </section>

          {:else if activeSection === 'account'}
            <!-- 当前账号信息与密码修改（管理员与普通用户采用固定角色头像区分） -->
            <section class="glass-panel space-y-4 rounded-3xl p-4 sm:p-5">
              <div class="flex flex-wrap items-center justify-between gap-3">
                <div class="flex min-w-0 items-center gap-3">
                  <UserAvatar role={appStore.user?.role} size="lg" />
                  <div class="min-w-0">
                    <div class="flex items-center gap-2">
                      <h2 class="truncate text-sm font-semibold">{isAdmin ? '当前管理员账号' : '当前成员账号'}</h2>
                      <span class="k-pill h-5 rounded-full px-2 text-[10px] font-medium {isAdmin
                        ? 'bg-amber-500/15 text-amber-500'
                        : 'bg-sky-500/15 text-sky-500'}">
                        {isAdmin ? '管理员' : '普通用户'}
                      </span>
                    </div>
                    <p class="mt-0.5 text-[11px] opacity-60">
                      账号：{appStore.user?.username} · 权限：{isAdmin ? '全部管理权限' : appStore.user?.readonly ? '只读' : '读写'}
                    </p>
                  </div>
                </div>
              </div>

              <div class="space-y-3 text-xs">
                {#if isAdmin}
                  <label class="block space-y-1">
                    <span class="opacity-75">管理员用户名</span>
                    <input bind:value={newUsername} placeholder="admin" class="k-input w-full rounded-xl px-3 py-2.5" />
                  </label>
                {/if}
                <div class="grid gap-3 sm:grid-cols-2">
                  <label class="block space-y-1">
                    <span class="opacity-75">新密码（至少 6 位{isAdmin ? '，留空不改' : ''}）</span>
                    <input type="password" bind:value={newPassword} placeholder="输入新密码" class="k-input w-full rounded-xl px-3 py-2.5" />
                  </label>
                  <label class="block space-y-1">
                    <span class="opacity-75">确认新密码</span>
                    <input type="password" bind:value={confirmPassword} placeholder="再次输入新密码" class="k-input w-full rounded-xl px-3 py-2.5" />
                  </label>
                </div>
              </div>
              <div class="flex justify-end pt-1">
                <button
                  onclick={saveAccountSettings}
                  disabled={savingAccount}
                  class="k-pill k-tap h-9 rounded-full bg-[var(--accent)] px-5 text-xs font-medium text-white shadow hover:brightness-110 disabled:opacity-50"
                >{savingAccount ? '保存中...' : isAdmin ? '保存当前账号' : '修改密码'}</button>
              </div>
            </section>

            {#if isAdmin}
              <!-- 新建成员账号（毛玻璃胶囊角色切换，彻底解决暗夜下拉框泛白看不清） -->
              <section class="glass-panel min-w-0 space-y-3 overflow-hidden rounded-3xl p-4 sm:p-5">
                <div>
                  <h2 class="text-sm font-semibold">{appStore.t('settings.createUserTitle')}</h2>
                  <p class="mt-0.5 text-[11px] opacity-60">{appStore.t('settings.createUserDesc')}</p>
                </div>
                <div class="grid min-w-0 grid-cols-1 gap-3 text-xs sm:grid-cols-2">
                  <label class="block min-w-0 space-y-1">
                    <span class="opacity-75">{appStore.t('settings.username')}</span>
                    <input bind:value={createUsername} placeholder="例如：family" class="k-input w-full min-w-0 rounded-xl px-3 py-2" />
                  </label>
                  <label class="block min-w-0 space-y-1">
                    <span class="opacity-75">{appStore.t('settings.initPassword')}</span>
                    <input type="password" bind:value={createPassword} placeholder="输入初始密码" class="k-input w-full min-w-0 rounded-xl px-3 py-2" />
                  </label>
                  <div class="space-y-1">
                    <span class="block opacity-75">{appStore.t('settings.role')}</span>
                    <div class="inline-flex h-9 items-center gap-1 rounded-xl bg-black/5 p-1 dark:bg-white/8">
                      <button
                        type="button"
                        onclick={() => (createRole = 'user')}
                        class="k-pill k-tap h-7 rounded-lg px-3.5 {createRole === 'user' ? 'bg-[var(--accent)] font-medium text-white' : 'opacity-75 hover:opacity-100'}"
                      >{appStore.t('settings.roleUser')}</button>
                      <button
                        type="button"
                        onclick={() => (createRole = 'admin')}
                        class="k-pill k-tap h-7 rounded-lg px-3.5 {createRole === 'admin' ? 'bg-[var(--accent)] font-medium text-white' : 'opacity-75 hover:opacity-100'}"
                      >{appStore.t('settings.roleAdmin')}</button>
                    </div>
                  </div>
                  {#if createRole === 'user'}
                    <div class="space-y-1">
                      <span class="block opacity-75">{appStore.t('settings.dirPerm')}</span>
                      <div class="inline-flex h-9 items-center gap-1 rounded-xl bg-black/5 p-1 dark:bg-white/8">
                        <button
                          type="button"
                          onclick={() => (createReadonly = true)}
                          class="k-pill k-tap h-7 rounded-lg px-3 {createReadonly ? 'bg-[var(--accent)] font-medium text-white' : 'opacity-75'}"
                        >{appStore.t('settings.permReadonly')}</button>
                        <button
                          type="button"
                          onclick={() => (createReadonly = false)}
                          class="k-pill k-tap h-7 rounded-lg px-3 {!createReadonly ? 'bg-[var(--accent)] font-medium text-white' : 'opacity-75'}"
                        >{appStore.t('settings.permReadWrite')}</button>
                      </div>
                    </div>
                    <label class="block min-w-0 space-y-1 sm:col-span-2">
                      <span class="block opacity-75">{appStore.t('settings.allowedDir')}</span>
                      <div class="flex min-w-0 gap-2">
                        <input bind:value={createRootDir} placeholder={rootDir || '/mnt/data'} class="k-input min-w-0 flex-1 rounded-xl px-3 py-2" />
                        <button
                          type="button"
                          onclick={() => openHostDirPicker(createRootDir || rootDir, (picked) => (createRootDir = picked))}
                          class="k-pill k-tap h-9 shrink-0 rounded-xl bg-black/6 px-3 font-medium dark:bg-white/10"
                        >选择目录</button>
                      </div>
                    </label>
                  {/if}
                </div>
                <div class="flex justify-end pt-1">
                  <button
                    onclick={createNewUser}
                    disabled={creatingUser}
                    class="k-pill k-tap h-9 rounded-full bg-[var(--accent)] px-5 text-xs font-medium text-white shadow hover:brightness-110 disabled:opacity-50"
                  >{creatingUser ? appStore.t('settings.creatingUser') : appStore.t('settings.createUserBtn')}</button>
                </div>
              </section>

              <!-- 已有账号权限列表 -->
              <section class="glass-panel min-w-0 space-y-3 overflow-hidden rounded-3xl p-4 sm:p-5">
                <div>
                  <h2 class="text-sm font-semibold">{appStore.t('settings.userListTitle')}</h2>
                  <p class="mt-0.5 text-[11px] opacity-60">{appStore.t('settings.userListDesc')}</p>
                </div>
                <div class="space-y-2.5 text-xs">
                  {#each managedUsers as u (u.id)}
                    <div class="space-y-2.5 rounded-2xl border border-black/8 p-3.5 dark:border-white/10">
                      <div class="flex items-center justify-between gap-2">
                        <div class="flex items-center gap-2.5">
                          <UserAvatar role={u.role} size="sm" />
                          <span class="text-sm font-semibold">{u.username}</span>
                          <span class="k-pill h-5 rounded-full bg-black/6 px-2 text-[10px] dark:bg-white/10">
                            {u.role === 'admin' ? appStore.t('settings.roleAdmin') : u.readonly ? `${appStore.t('settings.roleUser')} · ${appStore.t('settings.permReadonly')}` : `${appStore.t('settings.roleUser')} · ${appStore.t('settings.permReadWrite')}`}
                          </span>
                          {#if u.id === appStore.user?.id}
                            <span class="k-pill h-5 rounded-full bg-[var(--accent-15)] px-2 text-[10px] text-[var(--accent)]">{appStore.t('settings.currentTag')}</span>
                          {/if}
                        </div>
                        {#if u.id !== appStore.user?.id}
                          <button
                            onclick={() => removeManagedUser(u)}
                            class="k-pill k-tap h-7 rounded-full bg-red-500/10 px-3 text-[11px] text-red-500 hover:bg-red-500/20"
                          >{appStore.t('common.delete')}</button>
                        {/if}
                      </div>

                      {#if u.id !== appStore.user?.id && u.role !== 'admin'}
                        <div class="grid gap-2.5 sm:grid-cols-2">
                          <label class="space-y-1 sm:col-span-2">
                            <span class="opacity-70">{appStore.t('settings.allowedDir')}</span>
                            <div class="flex gap-2">
                              <input bind:value={u.editRootDir} placeholder={rootDir || '/mnt/data'} class="k-input min-w-0 flex-1 rounded-xl px-3 py-2" />
                              <button
                                type="button"
                                onclick={() => openHostDirPicker(u.editRootDir || rootDir, (picked) => (u.editRootDir = picked))}
                                class="k-pill k-tap h-9 shrink-0 rounded-xl bg-black/6 px-3 font-medium dark:bg-white/10"
                              >选择目录</button>
                            </div>
                          </label>
                          <div class="space-y-1">
                            <span class="block opacity-70">{appStore.t('settings.dirPerm')}</span>
                            <div class="inline-flex h-8 items-center gap-1 rounded-xl bg-black/5 p-1 dark:bg-white/8">
                              <button
                                type="button"
                                onclick={() => (u.editReadonly = true)}
                                class="k-pill k-tap h-6 rounded-lg px-2.5 text-[11px] {u.editReadonly ? 'bg-[var(--accent)] font-medium text-white' : 'opacity-70'}"
                              >{appStore.t('settings.permReadonly')}</button>
                              <button
                                type="button"
                                onclick={() => (u.editReadonly = false)}
                                class="k-pill k-tap h-6 rounded-lg px-2.5 text-[11px] {!u.editReadonly ? 'bg-[var(--accent)] font-medium text-white' : 'opacity-70'}"
                              >{appStore.t('settings.permReadWrite')}</button>
                            </div>
                          </div>
                          <label class="space-y-1">
                            <span class="opacity-70">{appStore.t('settings.resetPwOpt')}</span>
                            <input type="password" bind:value={u.editPassword} placeholder={appStore.t('settings.keepBlank')} class="k-input w-full rounded-xl px-3 py-1.5" />
                          </label>
                        </div>
                        <div class="flex justify-end">
                          <button
                            onclick={() => saveManagedUser(u)}
                            disabled={u.saving}
                            class="k-pill k-tap h-8 rounded-full bg-[var(--accent)] px-4 font-medium text-white shadow disabled:opacity-50"
                          >{u.saving ? '保存中...' : appStore.t('settings.savePerm')}</button>
                        </div>
                      {:else if u.id !== appStore.user?.id}
                        <div class="flex items-end gap-2">
                          <label class="flex-1 space-y-1">
                            <span class="opacity-70">{appStore.t('settings.resetPwOpt')}</span>
                            <input type="password" bind:value={u.editPassword} placeholder={appStore.t('settings.keepBlank')} class="k-input w-full rounded-xl px-3 py-1.5" />
                          </label>
                          <button
                            onclick={() => saveManagedUser(u)}
                            disabled={u.saving || !u.editPassword}
                            class="k-pill k-tap h-8 rounded-full bg-[var(--accent)] px-4 font-medium text-white shadow disabled:opacity-50"
                          >{u.saving ? '保存中...' : appStore.t('settings.resetBtn')}</button>
                        </div>
                      {/if}
                    </div>
                  {/each}
                </div>
              </section>
            {/if}

          {:else if activeSection === 'downloaders' && isAdmin}
            <section class="glass-panel space-y-4 rounded-3xl p-4 sm:p-5">
              <!-- 顶部栏 -->
              <div class="flex flex-wrap items-center justify-between gap-3 rounded-2xl border border-black/8 bg-black/[0.03] px-4 py-3 dark:border-white/10 dark:bg-white/[0.04]">
                <div class="flex flex-wrap items-center gap-2 min-w-0">
                  <h2 class="text-sm font-semibold">下载器管理</h2>
                  {#if rootDir}
                    <code class="truncate rounded-md bg-black/6 px-2 py-0.5 font-mono text-[11px] opacity-65 dark:bg-white/10">{rootDir}</code>
                  {/if}
                </div>
                <div class="flex flex-wrap items-center gap-1.5 shrink-0">
                  <button
                    type="button"
                    onclick={checkDownloaderVersions}
                    disabled={checkingDlVersions}
                    class="k-pill k-tap h-8 rounded-full bg-black/6 px-3 text-[11px] font-medium hover:bg-black/10 disabled:opacity-50 dark:bg-white/10 dark:hover:bg-white/15"
                  >{checkingDlVersions ? '检查中...' : '检查更新'}</button>
                  <button
                    type="button"
                    onclick={loadDownloaderStatuses}
                    disabled={loadingDlStatuses}
                    class="k-pill k-tap h-8 rounded-full bg-black/6 px-3 text-[11px] font-medium hover:bg-black/10 disabled:opacity-50 dark:bg-white/10 dark:hover:bg-white/15"
                  >{loadingDlStatuses ? '刷新中...' : '刷新'}</button>
                </div>
              </div>

              <!-- 四下载器统一卡片 -->
              <div class="grid gap-3 md:grid-cols-2">
                <!-- 1. qBittorrent -->
                <div class="flex flex-col justify-between gap-3 rounded-2xl border p-4 text-xs transition-colors {qbEnabled ? 'border-[var(--accent)]/45 bg-[var(--accent)]/[0.04]' : 'border-black/8 bg-black/[0.02] dark:border-white/10 dark:bg-white/[0.02]'}">
                  <div class="space-y-3">
                    <div class="flex items-center justify-between gap-2">
                      <div class="flex flex-wrap items-center gap-1.5 min-w-0">
                        <span class="text-sm font-semibold">qBittorrent</span>
                        <span class="rounded-full bg-black/6 px-2 py-0.5 text-[10px] opacity-65 dark:bg-white/10">BT / 磁力 / 种子</span>
                        {#if dlStageLabel('qb')}
                          {@const stg = dlStageLabel('qb')!}
                          <span class="inline-flex items-center gap-1 rounded-full px-2 py-0.5 text-[10px] font-medium {stg.cls}">
                            {#if stg.spinning}
                              <span class="h-2.5 w-2.5 animate-spin rounded-full border border-current border-t-transparent"></span>
                            {/if}
                            {stg.text}
                          </span>
                        {/if}
                      </div>
                      <label class="relative inline-flex cursor-pointer items-center shrink-0">
                        <input
                          type="checkbox"
                          checked={qbEnabled}
                          disabled={dlInstallStage['qb'] === 'installing' || dlInstallStage['qb'] === 'starting' || dlInstallStage['qb'] === 'updating'}
                          onchange={(e) => onToggleDownloader('qb', (e.currentTarget as HTMLInputElement).checked)}
                          class="peer sr-only"
                        />
                        <span class="h-5 w-9 rounded-full bg-black/15 transition-colors peer-checked:bg-[var(--accent)] peer-disabled:opacity-45 dark:bg-white/20"></span>
                        <span class="pointer-events-none absolute left-0.5 top-0.5 h-4 w-4 rounded-full bg-white shadow-xs transition-transform peer-checked:translate-x-4"></span>
                      </label>
                    </div>

                    <div class="flex flex-wrap items-center justify-between gap-2 rounded-xl bg-black/[0.03] px-3 py-2 dark:bg-white/[0.04]">
                      <div class="flex flex-wrap items-center gap-2 text-[11px]">
                        <span class="opacity-70">版本 <strong class="font-mono font-medium opacity-100">{qbSt?.installed_version ? `v${qbSt.installed_version}` : qbSt?.installed ? '已安装' : '未安装'}</strong></span>
                        {#if dlVersions['qb']?.latest_version}
                          <span class="opacity-55">最新 v{dlVersions['qb'].latest_version}</span>
                        {/if}
                      </div>
                      <div class="flex items-center gap-1.5">
                        {#if !qbSt?.installed || dlVersions['qb']?.has_update}
                          <button
                            type="button"
                            onclick={() => askInstallOrUpdateDownloader('qb', Boolean(qbSt?.installed))}
                            disabled={updatingDlEngine === 'qb' || uninstallingDlEngine === 'qb'}
                            class="rounded-full px-2.5 py-0.5 text-[11px] font-medium transition {dlVersions['qb']?.has_update ? 'bg-[var(--accent)] text-white' : 'bg-black/8 hover:bg-black/15 dark:bg-white/12 dark:hover:bg-white/20'} disabled:opacity-45"
                          >{updatingDlEngine === 'qb' ? (qbSt?.installed ? '更新中...' : '安装中...') : qbSt?.installed ? `更新至 v${dlVersions['qb'].latest_version}` : '安装'}</button>
                        {/if}
                        {#if qbSt?.installed}
                          <button
                            type="button"
                            onclick={() => askUninstallDownloader('qb')}
                            disabled={uninstallingDlEngine === 'qb' || updatingDlEngine === 'qb'}
                            class="rounded-full bg-red-500/12 px-2.5 py-0.5 text-[11px] font-medium text-red-600 transition hover:bg-red-500/20 disabled:opacity-45 dark:text-red-400"
                          >{uninstallingDlEngine === 'qb' ? '卸载中...' : '卸载'}</button>
                        {/if}
                        <button type="button" onclick={() => toggleDlAdvanced('qb')} class="ml-1 text-[11px] text-[var(--accent)] hover:underline">
                          {dlExpanded['qb'] ? '收起' : '参数'}
                        </button>
                      </div>
                    </div>

                    {#if dlExpanded['qb']}
                      <div class="grid gap-2 pt-0.5 sm:grid-cols-2">
                        <label class="space-y-1">
                          <span class="text-[11px] opacity-70">{appStore.t('settings.webuiUrl')}</span>
                          <input bind:value={qbUrl} placeholder="http://127.0.0.1:8081" class="k-input w-full rounded-xl px-2.5 py-1.5 text-xs" />
                        </label>
                        <label class="space-y-1">
                          <span class="text-[11px] opacity-70">{appStore.t('settings.dlSavePath')}</span>
                          <input bind:value={qbSavePath} placeholder={rootDir || '/mnt/data'} class="k-input w-full rounded-xl px-2.5 py-1.5 text-xs" />
                        </label>
                        <label class="space-y-1">
                          <span class="text-[11px] opacity-70">{appStore.t('settings.username')}</span>
                          <input bind:value={qbUsername} placeholder="admin" class="k-input w-full rounded-xl px-2.5 py-1.5 text-xs" />
                        </label>
                        <label class="space-y-1">
                          <span class="text-[11px] opacity-70">{appStore.t('auth.password')}</span>
                          <input type="password" bind:value={qbPassword} placeholder={qbHasPassword ? appStore.t('settings.pwSavedHint') : '自动生成或留空'} class="k-input w-full rounded-xl px-2.5 py-1.5 text-xs" />
                        </label>
                      </div>
                    {/if}
                  </div>
                </div>

                <!-- 2. aria2 -->
                <div class="flex flex-col justify-between gap-3 rounded-2xl border p-4 text-xs transition-colors {aria2Enabled ? 'border-[var(--accent)]/45 bg-[var(--accent)]/[0.04]' : 'border-black/8 bg-black/[0.02] dark:border-white/10 dark:bg-white/[0.02]'}">
                  <div class="space-y-3">
                    <div class="flex items-center justify-between gap-2">
                      <div class="flex flex-wrap items-center gap-1.5 min-w-0">
                        <span class="text-sm font-semibold">aria2</span>
                        <span class="rounded-full bg-black/6 px-2 py-0.5 text-[10px] opacity-65 dark:bg-white/10">HTTP / FTP / 批量</span>
                        {#if dlStageLabel('aria2')}
                          {@const stg = dlStageLabel('aria2')!}
                          <span class="inline-flex items-center gap-1 rounded-full px-2 py-0.5 text-[10px] font-medium {stg.cls}">
                            {#if stg.spinning}
                              <span class="h-2.5 w-2.5 animate-spin rounded-full border border-current border-t-transparent"></span>
                            {/if}
                            {stg.text}
                          </span>
                        {/if}
                      </div>
                      <label class="relative inline-flex cursor-pointer items-center shrink-0">
                        <input
                          type="checkbox"
                          checked={aria2Enabled}
                          disabled={dlInstallStage['aria2'] === 'installing' || dlInstallStage['aria2'] === 'starting' || dlInstallStage['aria2'] === 'updating'}
                          onchange={(e) => onToggleDownloader('aria2', (e.currentTarget as HTMLInputElement).checked)}
                          class="peer sr-only"
                        />
                        <span class="h-5 w-9 rounded-full bg-black/15 transition-colors peer-checked:bg-[var(--accent)] peer-disabled:opacity-45 dark:bg-white/20"></span>
                        <span class="pointer-events-none absolute left-0.5 top-0.5 h-4 w-4 rounded-full bg-white shadow-xs transition-transform peer-checked:translate-x-4"></span>
                      </label>
                    </div>

                    <div class="flex flex-wrap items-center justify-between gap-2 rounded-xl bg-black/[0.03] px-3 py-2 dark:bg-white/[0.04]">
                      <div class="flex flex-wrap items-center gap-2 text-[11px]">
                        <span class="opacity-70">版本 <strong class="font-mono font-medium opacity-100">{a2St?.installed_version ? `v${a2St.installed_version}` : a2St?.installed ? '已安装' : '未安装'}</strong></span>
                        {#if dlVersions['aria2']?.latest_version}
                          <span class="opacity-55">最新 v{dlVersions['aria2'].latest_version}</span>
                        {/if}
                      </div>
                      <div class="flex items-center gap-1.5">
                        {#if !a2St?.installed || dlVersions['aria2']?.has_update}
                          <button
                            type="button"
                            onclick={() => askInstallOrUpdateDownloader('aria2', Boolean(a2St?.installed))}
                            disabled={updatingDlEngine === 'aria2' || uninstallingDlEngine === 'aria2'}
                            class="rounded-full px-2.5 py-0.5 text-[11px] font-medium transition {dlVersions['aria2']?.has_update ? 'bg-[var(--accent)] text-white' : 'bg-black/8 hover:bg-black/15 dark:bg-white/12 dark:hover:bg-white/20'} disabled:opacity-45"
                          >{updatingDlEngine === 'aria2' ? (a2St?.installed ? '更新中...' : '安装中...') : a2St?.installed ? `更新至 v${dlVersions['aria2'].latest_version}` : '安装'}</button>
                        {/if}
                        {#if a2St?.installed}
                          <button
                            type="button"
                            onclick={() => askUninstallDownloader('aria2')}
                            disabled={uninstallingDlEngine === 'aria2' || updatingDlEngine === 'aria2'}
                            class="rounded-full bg-red-500/12 px-2.5 py-0.5 text-[11px] font-medium text-red-600 transition hover:bg-red-500/20 disabled:opacity-45 dark:text-red-400"
                          >{uninstallingDlEngine === 'aria2' ? '卸载中...' : '卸载'}</button>
                        {/if}
                        <button type="button" onclick={() => toggleDlAdvanced('aria2')} class="ml-1 text-[11px] text-[var(--accent)] hover:underline">
                          {dlExpanded['aria2'] ? '收起' : '参数'}
                        </button>
                      </div>
                    </div>

                    {#if dlExpanded['aria2']}
                      <div class="grid gap-2 pt-0.5 sm:grid-cols-2">
                        <label class="space-y-1">
                          <span class="text-[11px] opacity-70">{appStore.t('settings.rpcUrl')}</span>
                          <input bind:value={aria2RpcUrl} placeholder="http://127.0.0.1:6800/jsonrpc" class="k-input w-full rounded-xl px-2.5 py-1.5 text-xs" />
                        </label>
                        <label class="space-y-1">
                          <span class="text-[11px] opacity-70">{appStore.t('settings.rpcSecret')}</span>
                          <input type="password" bind:value={aria2Secret} placeholder={aria2HasSecret ? appStore.t('settings.pwSavedHint') : '自动生成随机密钥'} class="k-input w-full rounded-xl px-2.5 py-1.5 text-xs" />
                        </label>
                        <label class="space-y-1 sm:col-span-2">
                          <span class="text-[11px] opacity-70">{appStore.t('settings.dlSavePath')}</span>
                          <input bind:value={aria2SavePath} placeholder={rootDir || '/mnt/data'} class="k-input w-full rounded-xl px-2.5 py-1.5 text-xs" />
                        </label>
                      </div>
                    {/if}
                  </div>
                </div>

                <!-- 3. Transmission -->
                <div class="flex flex-col justify-between gap-3 rounded-2xl border p-4 text-xs transition-colors {trEnabled ? 'border-[var(--accent)]/45 bg-[var(--accent)]/[0.04]' : 'border-black/8 bg-black/[0.02] dark:border-white/10 dark:bg-white/[0.02]'}">
                  <div class="space-y-3">
                    <div class="flex items-center justify-between gap-2">
                      <div class="flex flex-wrap items-center gap-1.5 min-w-0">
                        <span class="text-sm font-semibold">Transmission</span>
                        <span class="rounded-full bg-black/6 px-2 py-0.5 text-[10px] opacity-65 dark:bg-white/10">BT / PT</span>
                        {#if dlStageLabel('transmission')}
                          {@const stg = dlStageLabel('transmission')!}
                          <span class="inline-flex items-center gap-1 rounded-full px-2 py-0.5 text-[10px] font-medium {stg.cls}">
                            {#if stg.spinning}
                              <span class="h-2.5 w-2.5 animate-spin rounded-full border border-current border-t-transparent"></span>
                            {/if}
                            {stg.text}
                          </span>
                        {/if}
                      </div>
                      <label class="relative inline-flex cursor-pointer items-center shrink-0">
                        <input
                          type="checkbox"
                          checked={trEnabled}
                          disabled={dlInstallStage['transmission'] === 'installing' || dlInstallStage['transmission'] === 'starting' || dlInstallStage['transmission'] === 'updating'}
                          onchange={(e) => onToggleDownloader('transmission', (e.currentTarget as HTMLInputElement).checked)}
                          class="peer sr-only"
                        />
                        <span class="h-5 w-9 rounded-full bg-black/15 transition-colors peer-checked:bg-[var(--accent)] peer-disabled:opacity-45 dark:bg-white/20"></span>
                        <span class="pointer-events-none absolute left-0.5 top-0.5 h-4 w-4 rounded-full bg-white shadow-xs transition-transform peer-checked:translate-x-4"></span>
                      </label>
                    </div>

                    <div class="flex flex-wrap items-center justify-between gap-2 rounded-xl bg-black/[0.03] px-3 py-2 dark:bg-white/[0.04]">
                      <div class="flex flex-wrap items-center gap-2 text-[11px]">
                        <span class="opacity-70">版本 <strong class="font-mono font-medium opacity-100">{trSt?.installed_version ? `v${trSt.installed_version}` : trSt?.installed ? '已安装' : '未安装'}</strong></span>
                        {#if dlVersions['transmission']?.latest_version}
                          <span class="opacity-55">最新 v{dlVersions['transmission'].latest_version}</span>
                        {/if}
                      </div>
                      <div class="flex items-center gap-1.5">
                        {#if !trSt?.installed || dlVersions['transmission']?.has_update}
                          <button
                            type="button"
                            onclick={() => askInstallOrUpdateDownloader('transmission', Boolean(trSt?.installed))}
                            disabled={updatingDlEngine === 'transmission' || uninstallingDlEngine === 'transmission'}
                            class="rounded-full px-2.5 py-0.5 text-[11px] font-medium transition {dlVersions['transmission']?.has_update ? 'bg-[var(--accent)] text-white' : 'bg-black/8 hover:bg-black/15 dark:bg-white/12 dark:hover:bg-white/20'} disabled:opacity-45"
                          >{updatingDlEngine === 'transmission' ? (trSt?.installed ? '更新中...' : '安装中...') : trSt?.installed ? `更新至 v${dlVersions['transmission'].latest_version}` : '安装'}</button>
                        {/if}
                        {#if trSt?.installed}
                          <button
                            type="button"
                            onclick={() => askUninstallDownloader('transmission')}
                            disabled={uninstallingDlEngine === 'transmission' || updatingDlEngine === 'transmission'}
                            class="rounded-full bg-red-500/12 px-2.5 py-0.5 text-[11px] font-medium text-red-600 transition hover:bg-red-500/20 disabled:opacity-45 dark:text-red-400"
                          >{uninstallingDlEngine === 'transmission' ? '卸载中...' : '卸载'}</button>
                        {/if}
                        <button type="button" onclick={() => toggleDlAdvanced('transmission')} class="ml-1 text-[11px] text-[var(--accent)] hover:underline">
                          {dlExpanded['transmission'] ? '收起' : '参数'}
                        </button>
                      </div>
                    </div>

                    {#if dlExpanded['transmission']}
                      <div class="grid gap-2 pt-0.5 sm:grid-cols-2">
                        <label class="space-y-1">
                          <span class="text-[11px] opacity-70">RPC 地址</span>
                          <input bind:value={trRpcUrl} placeholder="http://127.0.0.1:9091/transmission/rpc" class="k-input w-full rounded-xl px-2.5 py-1.5 text-xs" />
                        </label>
                        <label class="space-y-1">
                          <span class="text-[11px] opacity-70">{appStore.t('settings.dlSavePath')}</span>
                          <input bind:value={trSavePath} placeholder={rootDir || '/mnt/data'} class="k-input w-full rounded-xl px-2.5 py-1.5 text-xs" />
                        </label>
                        <label class="space-y-1">
                          <span class="text-[11px] opacity-70">{appStore.t('settings.username')}（可选）</span>
                          <input bind:value={trUsername} placeholder="留空表示无鉴权" class="k-input w-full rounded-xl px-2.5 py-1.5 text-xs" />
                        </label>
                        <label class="space-y-1">
                          <span class="text-[11px] opacity-70">{appStore.t('auth.password')}（可选）</span>
                          <input type="password" bind:value={trPassword} placeholder={trHasPassword ? appStore.t('settings.pwSavedHint') : '留空表示无密码'} class="k-input w-full rounded-xl px-2.5 py-1.5 text-xs" />
                        </label>
                      </div>
                    {/if}
                  </div>
                </div>

                <!-- 4. 迅雷 -->
                <div class="flex flex-col justify-between gap-3 rounded-2xl border p-4 text-xs transition-colors {xlEnabled ? 'border-[var(--accent)]/45 bg-[var(--accent)]/[0.04]' : 'border-black/8 bg-black/[0.02] dark:border-white/10 dark:bg-white/[0.02]'}">
                  <div class="space-y-3">
                    <div class="flex items-center justify-between gap-2">
                      <div class="flex flex-wrap items-center gap-1.5 min-w-0">
                        <span class="text-sm font-semibold">迅雷</span>
                        <span class="rounded-full bg-black/6 px-2 py-0.5 text-[10px] opacity-65 dark:bg-white/10">迅雷 / ed2k / 磁力</span>
                        {#if dlStageLabel('xunlei')}
                          {@const stg = dlStageLabel('xunlei')!}
                          <span class="inline-flex items-center gap-1 rounded-full px-2 py-0.5 text-[10px] font-medium {stg.cls}">
                            {#if stg.spinning}
                              <span class="h-2.5 w-2.5 animate-spin rounded-full border border-current border-t-transparent"></span>
                            {/if}
                            {stg.text}
                          </span>
                        {/if}
                      </div>
                      <label class="relative inline-flex cursor-pointer items-center shrink-0">
                        <input
                          type="checkbox"
                          checked={xlEnabled}
                          disabled={dlInstallStage['xunlei'] === 'installing' || dlInstallStage['xunlei'] === 'starting' || dlInstallStage['xunlei'] === 'updating'}
                          onchange={(e) => onToggleDownloader('xunlei', (e.currentTarget as HTMLInputElement).checked)}
                          class="peer sr-only"
                        />
                        <span class="h-5 w-9 rounded-full bg-black/15 transition-colors peer-checked:bg-[var(--accent)] peer-disabled:opacity-45 dark:bg-white/20"></span>
                        <span class="pointer-events-none absolute left-0.5 top-0.5 h-4 w-4 rounded-full bg-white shadow-xs transition-transform peer-checked:translate-x-4"></span>
                      </label>
                    </div>

                    <div class="flex flex-wrap items-center justify-between gap-2 rounded-xl bg-black/[0.03] px-3 py-2 dark:bg-white/[0.04]">
                      <div class="flex flex-wrap items-center gap-2 text-[11px]">
                        <span class="opacity-70">版本 <strong class="font-mono font-medium opacity-100">{xlSt?.installed_version ? `v${xlSt.installed_version}` : xlSt?.installed ? '已安装' : '未安装'}</strong></span>
                        {#if dlVersions['xunlei']?.latest_version}
                          <span class="opacity-55">最新 v{dlVersions['xunlei'].latest_version}</span>
                        {/if}
                      </div>
                      <div class="flex items-center gap-1.5">
                        {#if !xlSt?.installed || dlVersions['xunlei']?.has_update}
                          <button
                            type="button"
                            onclick={() => askInstallOrUpdateDownloader('xunlei', Boolean(xlSt?.installed))}
                            disabled={updatingDlEngine === 'xunlei' || uninstallingDlEngine === 'xunlei'}
                            class="rounded-full px-2.5 py-0.5 text-[11px] font-medium transition {dlVersions['xunlei']?.has_update ? 'bg-[var(--accent)] text-white' : 'bg-black/8 hover:bg-black/15 dark:bg-white/12 dark:hover:bg-white/20'} disabled:opacity-45"
                          >{updatingDlEngine === 'xunlei' ? (xlSt?.installed ? '更新中...' : '安装中...') : xlSt?.installed ? `更新至 v${dlVersions['xunlei'].latest_version}` : '安装'}</button>
                        {/if}
                        {#if xlSt?.installed}
                          <button
                            type="button"
                            onclick={() => askUninstallDownloader('xunlei')}
                            disabled={uninstallingDlEngine === 'xunlei' || updatingDlEngine === 'xunlei'}
                            class="rounded-full bg-red-500/12 px-2.5 py-0.5 text-[11px] font-medium text-red-600 transition hover:bg-red-500/20 disabled:opacity-45 dark:text-red-400"
                          >{uninstallingDlEngine === 'xunlei' ? '卸载中...' : '卸载'}</button>
                        {/if}
                        <button type="button" onclick={() => toggleDlAdvanced('xunlei')} class="ml-1 text-[11px] text-[var(--accent)] hover:underline">
                          {dlExpanded['xunlei'] ? '收起' : '参数'}
                        </button>
                      </div>
                    </div>

                    <!-- 迅雷账号状态栏：未登录显示“未登录 + 登录按钮”，已登录映射头像与用户名 + 注销按钮 -->
                    <div class="flex items-center justify-between gap-2.5 rounded-xl bg-black/[0.03] px-3 py-2 dark:bg-white/[0.04]">
                      {#if xlEnabled && xlSt?.running}
                        {#if xunleiAuth?.logged_in}
                          <div class="flex items-center gap-2.5 min-w-0">
                            {#if xunleiAuth.avatar}
                              <img
                                src={xunleiAuth.avatar}
                                alt={xunleiAuth.account || '迅雷'}
                                class="h-8 w-8 shrink-0 rounded-full object-cover ring-1 ring-black/10 dark:ring-white/15"
                              />
                            {:else}
                              <div class="flex h-8 w-8 shrink-0 items-center justify-center rounded-full bg-[var(--accent)]/15 text-xs font-semibold text-[var(--accent)]">
                                {(xunleiAuth.account || '迅').slice(0, 1)}
                              </div>
                            {/if}
                            <div class="min-w-0">
                              <div class="flex items-center gap-1.5 min-w-0">
                                <span class="truncate text-xs font-semibold">{xunleiAuth.account || '迅雷用户'}</span>
                                {#if xunleiAuth.vip_label}
                                  <span class="shrink-0 rounded bg-amber-500/15 px-1.5 py-0.5 text-[10px] font-medium text-amber-600 dark:text-amber-400">{xunleiAuth.vip_label}</span>
                                {/if}
                              </div>
                              {#if xunleiAuth.daily_limit}
                                <div class="truncate text-[10px] opacity-55" title={xunleiAuth.daily_limit}>{xunleiAuth.daily_limit}</div>
                              {/if}
                            </div>
                          </div>
                          <button
                            type="button"
                            onclick={askXunleiLogout}
                            disabled={loggingOutXunlei}
                            class="shrink-0 rounded-full bg-red-500/12 px-3 py-1 text-[11px] font-medium text-red-600 transition hover:bg-red-500/20 disabled:opacity-45 dark:text-red-400"
                          >{loggingOutXunlei ? '注销中...' : '注销'}</button>
                        {:else}
                          <span class="text-xs opacity-65">未登录</span>
                          <button
                            type="button"
                            onclick={openXunleiLoginModal}
                            class="shrink-0 rounded-full bg-[var(--accent)] px-3.5 py-1 text-[11px] font-medium text-white shadow-xs transition hover:brightness-110"
                          >登录</button>
                        {/if}
                      {:else}
                        <span class="text-[11px] opacity-55">开启并保存后可登录迅雷账号</span>
                      {/if}
                    </div>

                    {#if dlExpanded['xunlei']}
                      <div class="grid gap-2 pt-0.5 sm:grid-cols-2">
                        <label class="space-y-1">
                          <span class="text-[11px] opacity-70">服务地址</span>
                          <input bind:value={xlUrl} placeholder="http://127.0.0.1:2345" class="k-input w-full rounded-xl px-2.5 py-1.5 text-xs" />
                        </label>
                        <label class="space-y-1">
                          <span class="text-[11px] opacity-70">{appStore.t('settings.dlSavePath')}</span>
                          <input bind:value={xlSavePath} placeholder={rootDir || '/mnt/data'} class="k-input w-full rounded-xl px-2.5 py-1.5 text-xs" />
                        </label>
                      </div>
                    {/if}
                  </div>
                </div>
              </div>

              <!-- 连通性测试反馈 -->
              {#if testResult}
                <div class="k-anim-dock space-y-1 rounded-2xl border border-black/8 bg-black/5 p-3 text-xs dark:border-white/10 dark:bg-white/5">
                  {#if testResult.qbittorrent}
                    <div class={testResult.qbittorrent.ok ? 'text-emerald-500 dark:text-emerald-400' : 'text-red-400'}>
                      qBittorrent：{testResult.qbittorrent.ok ? `连接成功 (${testResult.qbittorrent.message})` : `失败 - ${appStore.err(testResult.qbittorrent.message)}`}
                    </div>
                  {/if}
                  {#if testResult.aria2}
                    <div class={testResult.aria2.ok ? 'text-emerald-500 dark:text-emerald-400' : 'text-red-400'}>
                      aria2：{testResult.aria2.ok ? `连接成功 (${testResult.aria2.message})` : `失败 - ${appStore.err(testResult.aria2.message)}`}
                    </div>
                  {/if}
                  {#if testResult.transmission}
                    <div class={testResult.transmission.ok ? 'text-emerald-500 dark:text-emerald-400' : 'text-red-400'}>
                      Transmission：{testResult.transmission.ok ? `连接成功 (${testResult.transmission.message})` : `失败 - ${appStore.err(testResult.transmission.message)}`}
                    </div>
                  {/if}
                  {#if testResult.xunlei}
                    <div class={testResult.xunlei.ok ? 'text-emerald-500 dark:text-emerald-400' : 'text-red-400'}>
                      迅雷：{testResult.xunlei.ok ? `连接成功 (${testResult.xunlei.message})` : `失败 - ${appStore.err(testResult.xunlei.message)}`}
                    </div>
                  {/if}
                </div>
              {/if}

              <div class="flex flex-wrap items-center justify-end gap-2">
                <button
                  type="button"
                  onclick={testDownloaderConnections}
                  disabled={testingDl}
                  class="k-pill k-tap h-9 rounded-full bg-black/6 px-4 text-xs font-medium hover:bg-black/10 disabled:opacity-50 dark:bg-white/10 dark:hover:bg-white/15"
                >{testingDl ? appStore.t('settings.testingConn') : appStore.t('settings.testConn')}</button>
                <button
                  type="button"
                  onclick={applyDownloaderSettings}
                  disabled={savingDl}
                  class="k-pill k-tap h-9 rounded-full bg-[var(--accent)] px-5 text-xs font-medium text-white shadow hover:brightness-110 disabled:opacity-50"
                >{savingDl ? '正在保存...' : '保存全部参数'}</button>
              </div>
            </section>

            <!-- 迅雷居中扫码登录弹窗：自动居中显示二维码，扫码成功后自动关闭并同步头像与用户名 -->
            {#if showXunleiLoginModal}
              <div
                use:portal
                role="dialog"
                aria-modal="true"
                tabindex="-1"
                onclick={() => (showXunleiLoginModal = false)}
                onkeydown={(e) => { if (e.key === 'Escape') showXunleiLoginModal = false; }}
                class="fixed inset-0 z-[92] flex items-center justify-center bg-black/60 p-4 backdrop-blur-sm"
              >
                <div
                  role="presentation"
                  onclick={(e) => e.stopPropagation()}
                  onkeydown={(e) => e.stopPropagation()}
                  class="glass-float k-anim-modal flex w-full max-w-[420px] flex-col overflow-hidden rounded-3xl border border-white/15 shadow-2xl"
                >
                  <div class="flex items-center justify-between gap-3 border-b border-black/8 px-5 py-3.5 dark:border-white/10">
                    <h3 class="text-sm font-semibold">迅雷扫码登录</h3>
                    <div class="flex items-center gap-1.5">
                      <button
                        type="button"
                        onclick={() => { xunleiIframeKey += 1; void loadXunleiAuthStatus(true); }}
                        class="k-pill k-tap h-7 rounded-full bg-black/6 px-2.5 text-[11px] font-medium hover:bg-black/10 dark:bg-white/10"
                      >刷新</button>
                      <button
                        type="button"
                        onclick={() => (showXunleiLoginModal = false)}
                        aria-label="关闭"
                        class="flex h-7 w-7 items-center justify-center rounded-full bg-black/6 text-xs hover:bg-black/12 dark:bg-white/10 dark:hover:bg-white/20"
                      >✕</button>
                    </div>
                  </div>
                  <div class="flex flex-col items-center justify-center bg-white p-4">
                    <div class="flex h-[460px] w-full max-w-[440px] items-center justify-center overflow-hidden rounded-2xl border border-black/8 bg-white">
                      {#key xunleiIframeKey}
                        <iframe
                          src="/api/v1/downloads/xunlei/ui/?korafs_qr=1"
                          title="迅雷扫码登录"
                          class="h-full w-full border-0 bg-white"
                        ></iframe>
                      {/key}
                    </div>
                    <p class="mt-3 text-center text-[11px] text-neutral-500">
                      使用手机迅雷扫码，登录成功后将自动关闭
                    </p>
                  </div>
                </div>
              </div>
            {/if}

          {:else if activeSection === 'ui' && isAdmin}
            <!-- 界面语言、配色、图案背景/自定义壁纸、多套文件图标与 Web 端图标上传 -->
            <section class="glass-panel space-y-4 rounded-3xl p-4 sm:p-5">
              <div class="flex items-center justify-between gap-3">
                <div>
                  <h2 class="text-sm font-semibold">语言、主题配色与图标背景</h2>
                  <p class="mt-0.5 text-[11px] opacity-60">所有选项间自动计算毛玻璃对比度与遮罩层，确保深色/浅色与壁纸互不冲突</p>
                </div>
                <button
                  type="button"
                  onclick={resetUiColors}
                  class="k-pill k-tap h-7 shrink-0 rounded-full bg-black/6 px-3 text-[11px] opacity-75 hover:opacity-100 dark:bg-white/10"
                >恢复默认配色</button>
              </div>

              <!-- 0. 内置系统主题套件（一键切换登录/主界面/胶囊/图标/配套配色） -->
              <div class="space-y-2 text-xs">
                <span class="block opacity-75">内置主题套件</span>
                <div class="grid grid-cols-1 gap-2 sm:grid-cols-2">
                  {#each THEME_PRESETS as preset (preset.id)}
                    {@const active = (uiDraft.theme_preset || 'liquid_glass') === preset.id}
                    <button
                      type="button"
                      onclick={() => applyThemePreset(preset.id)}
                      class="k-tap flex items-center justify-between gap-3 rounded-2xl border p-3 text-left transition {active
                        ? 'border-[var(--accent)] bg-[var(--accent-12)]'
                        : 'border-black/8 bg-black/[0.02] hover:bg-black/[0.04] dark:border-white/10 dark:bg-white/[0.03] dark:hover:bg-white/[0.06]'}"
                    >
                      <img src={preset.web_icon} alt={preset.name} class="h-9 w-9 shrink-0 rounded-xl object-cover shadow-xs" />
                      <div class="min-w-0 flex-1">
                        <div class="truncate text-[12.5px] font-semibold">{preset.name}</div>
                        <div class="mt-0.5 truncate text-[10.5px] opacity-60">{preset.subtitle}</div>
                      </div>
                      <div class="flex shrink-0 items-center -space-x-1">
                        {#each preset.swatches as sw}
                          <span class="h-4.5 w-4.5 rounded-full border border-white/40 shadow-xs" style="background: {sw};"></span>
                        {/each}
                      </div>
                    </button>
                  {/each}
                </div>
              </div>

              <!-- 0.5 胶囊与登录页样式（与内置主题互不冲突，支持独立微调） -->
              <div class="grid gap-3 text-xs sm:grid-cols-2">
                <div class="space-y-1.5">
                  <span class="block opacity-75">胶囊样式</span>
                  <div class="flex flex-wrap gap-1.5">
                    {#each PILL_STYLE_OPTIONS as opt}
                      <button
                        type="button"
                        onclick={() => { uiDraft.pill_style = opt.id; previewUi(); }}
                        class="k-pill k-tap h-7 rounded-full border px-3 text-[11px] {(uiDraft.pill_style || 'glass') === opt.id
                          ? 'border-[var(--accent)] bg-[var(--accent-15)] font-medium text-[var(--accent)]'
                          : 'border-black/10 bg-black/[0.03] dark:border-white/10 dark:bg-white/[0.05]'}"
                      >{opt.label}</button>
                    {/each}
                  </div>
                </div>
                <div class="space-y-1.5">
                  <span class="block opacity-75">登录页样式</span>
                  <div class="flex flex-wrap gap-1.5">
                    {#each LOGIN_STYLE_OPTIONS as opt}
                      <button
                        type="button"
                        onclick={() => { uiDraft.login_style = opt.id; previewUi(); }}
                        class="k-pill k-tap h-7 rounded-full border px-3 text-[11px] {(uiDraft.login_style || 'centered') === opt.id
                          ? 'border-[var(--accent)] bg-[var(--accent-15)] font-medium text-[var(--accent)]'
                          : 'border-black/10 bg-black/[0.03] dark:border-white/10 dark:bg-white/[0.05]'}"
                      >{opt.label}</button>
                    {/each}
                  </div>
                </div>
              </div>

              <!-- 1. 界面语言（简中 / 繁中 / English） -->
              <div class="space-y-2 text-xs">
                <span class="block opacity-75">界面语言 / Language</span>
                <div class="flex flex-wrap gap-1.5">
                  {#each LANG_OPTIONS as langOpt}
                    <button
                      type="button"
                      onclick={() => {
                        uiDraft.language = langOpt.id;
                        previewUi();
                      }}
                      class="k-pill k-tap h-8 rounded-full px-4 font-medium {uiDraft.language === langOpt.id
                        ? 'bg-[var(--accent)] text-white shadow-xs'
                        : 'bg-black/6 dark:bg-white/10'}"
                    >{langOpt.label}</button>
                  {/each}
                </div>
              </div>

              <!-- 2. 简约图案背景与自定义壁纸 -->
              <div class="space-y-2 text-xs">
                <div class="flex items-center justify-between">
                  <span class="opacity-75">背景纹理与自定义壁纸</span>
                  <input bind:this={bgFileInput} type="file" accept="image/png,image/jpeg,image/webp,image/gif,image/svg+xml" class="hidden" onchange={onUploadCustomBg} />
                  <button
                    type="button"
                    disabled={uploadingBg}
                    onclick={() => bgFileInput.click()}
                    class="k-pill k-tap h-7 gap-1.5 rounded-full bg-[var(--accent-15)] px-3 text-[11px] font-medium text-[var(--accent)] disabled:opacity-90"
                  >
                    {#if uploadingBg}
                      {@const ringR = 5.5}
                      {@const ringC = 2 * Math.PI * ringR}
                      <svg viewBox="0 0 16 16" width="14" height="14" class="-rotate-90 shrink-0">
                        <circle cx="8" cy="8" r={ringR} fill="none" stroke="currentColor" stroke-opacity="0.22" stroke-width="2" />
                        <circle
                          cx="8"
                          cy="8"
                          r={ringR}
                          fill="none"
                          stroke="currentColor"
                          stroke-width="2"
                          stroke-linecap="round"
                          stroke-dasharray={ringC}
                          stroke-dashoffset={ringC * (1 - bgUploadPct / 100)}
                          class="transition-[stroke-dashoffset] duration-150"
                        />
                      </svg>
                      <span class="tabular-nums">{bgUploadPhase === 'compressing' ? '优化图片...' : `${bgUploadPct}%`}</span>
                    {:else}
                      <span>上传自定义背景图</span>
                    {/if}
                  </button>
                </div>
                {#if uploadingBg}
                  <div class="h-1 w-full overflow-hidden rounded-full bg-black/8 dark:bg-white/10">
                    <div
                      class="h-full rounded-full bg-[var(--accent)] transition-[width] duration-150"
                      style="width: {bgUploadPhase === 'compressing' ? 12 : Math.max(4, bgUploadPct)}%"
                    ></div>
                  </div>
                {/if}
                <div class="flex flex-wrap gap-1.5">
                  {#each PATTERN_PRESETS as pat}
                    <button
                      type="button"
                      onclick={() => {
                        uiDraft.bg_pattern = pat.id;
                        previewUi();
                      }}
                      class="k-pill k-tap h-7 rounded-full border px-3 text-[11px] {uiDraft.bg_pattern === pat.id
                        ? 'border-[var(--accent)] bg-[var(--accent-15)] font-medium text-[var(--accent)]'
                        : 'border-black/10 bg-black/[0.03] dark:border-white/10 dark:bg-white/[0.05]'}"
                    >{pat.label}</button>
                  {/each}
                </div>
                {#if uiDraft.bg_pattern === 'custom'}
                  <input
                    bind:value={uiDraft.bg_custom}
                    oninput={() => previewUi()}
                    placeholder="可填写自定义背景图片 URL 或点击右上角上传本地壁纸"
                    class="k-input mt-1 w-full rounded-xl px-3 py-2 text-xs"
                  />
                {/if}
              </div>

              <!-- 3. 多套文件图标主题（实时预览） -->
              <div class="space-y-2 text-xs">
                <span class="block opacity-75">文件与目录图标风格</span>
                <div class="grid grid-cols-2 gap-2 sm:grid-cols-4">
                  {#each ICON_PACK_OPTIONS as pk}
                    <button
                      type="button"
                      onclick={() => {
                        uiDraft.icon_pack = pk.id;
                        previewUi();
                      }}
                      class="k-tap flex flex-col items-center gap-1.5 rounded-2xl border p-3 transition {uiDraft.icon_pack === pk.id
                        ? 'border-[var(--accent)] bg-[var(--accent-12)]'
                        : 'border-black/8 bg-black/[0.02] dark:border-white/10 dark:bg-white/[0.03]'}"
                    >
                      <div class="flex items-center gap-1.5">
                        <FileIcon isDir={true} name="Folder" mime="" pack={pk.id} size="sm" />
                        <FileIcon isDir={false} name="archive.zip" mime="application/zip" pack={pk.id} size="sm" />
                      </div>
                      <span class="text-[11px] font-medium">{pk.label}</span>
                    </button>
                  {/each}
                </div>
              </div>

              <!-- 4. 主题强调色 / 主界面背景色 / 卡片表面色 -->
              <div class="space-y-2 text-xs">
                <div class="flex items-center justify-between">
                  <span class="opacity-75">主题强调色</span>
                  <span class="font-mono text-[11px] opacity-60">{uiDraft.accent_color}</span>
                </div>
                <div class="flex flex-wrap items-center gap-2">
                  {#each ACCENT_PRESETS as p}
                    <button
                      type="button"
                      onclick={() => { uiDraft.accent_color = p.hex; previewUi(); }}
                      title={p.name}
                      class="k-tap h-7 w-7 rounded-full border-2 transition {uiDraft.accent_color.toLowerCase() === p.hex ? 'scale-110 border-white ring-2 ring-[var(--accent)]' : 'border-transparent opacity-85 hover:opacity-100'}"
                      style="background: {p.hex};"
                    ></button>
                  {/each}
                  <label class="k-pill k-tap h-7 cursor-pointer rounded-full bg-black/6 px-2.5 text-[11px] dark:bg-white/10">
                    <input
                      type="color"
                      value={uiDraft.accent_color || '#0a84ff'}
                      oninput={(e) => { uiDraft.accent_color = (e.currentTarget as HTMLInputElement).value; previewUi(); }}
                      class="h-4 w-4 cursor-pointer rounded-full border-0 bg-transparent p-0"
                    />
                    <span>自定义</span>
                  </label>
                </div>
              </div>

              <div class="space-y-2 text-xs">
                <div class="flex items-center justify-between">
                  <span class="opacity-75">主界面背景底色</span>
                  <span class="font-mono text-[11px] opacity-60">{uiDraft.bg_color || '默认'}</span>
                </div>
                <div class="flex flex-wrap items-center gap-1.5">
                  {#each BG_PRESETS as p}
                    <button
                      type="button"
                      onclick={() => { uiDraft.bg_color = p.hex; previewUi(); }}
                      class="k-pill k-tap h-7 rounded-full border px-2.5 text-[11px] {uiDraft.bg_color.toLowerCase() === p.hex ? 'border-[var(--accent)] bg-[var(--accent-15)] font-medium text-[var(--accent)]' : 'border-black/10 bg-black/[0.03] dark:border-white/10 dark:bg-white/[0.05]'}"
                    >
                      {#if p.hex}
                        <span class="h-2.5 w-2.5 rounded-full border border-white/25" style="background: {p.hex};"></span>
                      {/if}
                      <span>{p.label}</span>
                    </button>
                  {/each}
                  <label class="k-pill k-tap h-7 cursor-pointer rounded-full bg-black/6 px-2.5 text-[11px] dark:bg-white/10">
                    <input
                      type="color"
                      value={uiDraft.bg_color || '#000000'}
                      oninput={(e) => { uiDraft.bg_color = (e.currentTarget as HTMLInputElement).value; previewUi(); }}
                      class="h-4 w-4 cursor-pointer rounded-full border-0 bg-transparent p-0"
                    />
                    <span>取色</span>
                  </label>
                </div>
              </div>

              <div class="space-y-2 text-xs">
                <div class="flex items-center justify-between">
                  <span class="opacity-75">卡片与浮层表面色</span>
                  <span class="font-mono text-[11px] opacity-60">{uiDraft.surface_color || '自动'}</span>
                </div>
                <div class="flex flex-wrap items-center gap-1.5">
                  {#each SURFACE_PRESETS as p}
                    <button
                      type="button"
                      onclick={() => { uiDraft.surface_color = p.hex; previewUi(); }}
                      class="k-pill k-tap h-7 rounded-full border px-2.5 text-[11px] {uiDraft.surface_color.toLowerCase() === p.hex ? 'border-[var(--accent)] bg-[var(--accent-15)] font-medium text-[var(--accent)]' : 'border-black/10 bg-black/[0.03] dark:border-white/10 dark:bg-white/[0.05]'}"
                    >
                      {#if p.hex}
                        <span class="h-2.5 w-2.5 rounded-full border border-white/25" style="background: {p.hex};"></span>
                      {/if}
                      <span>{p.label}</span>
                    </button>
                  {/each}
                  <label class="k-pill k-tap h-7 cursor-pointer rounded-full bg-black/6 px-2.5 text-[11px] dark:bg-white/10">
                    <input
                      type="color"
                      value={uiDraft.surface_color || '#161618'}
                      oninput={(e) => { uiDraft.surface_color = (e.currentTarget as HTMLInputElement).value; previewUi(); }}
                      class="h-4 w-4 cursor-pointer rounded-full border-0 bg-transparent p-0"
                    />
                    <span>取色</span>
                  </label>
                </div>
              </div>
            </section>

            <!-- 站点品牌、自定义 Web 端图标上传与登录页内容 -->
            <section class="glass-panel space-y-3.5 rounded-3xl p-4 sm:p-5">
              <div class="flex flex-wrap items-center justify-between gap-3">
                <div class="flex items-center gap-3">
                  <img src={getEffectiveSiteIcon(uiDraft)} alt="site-icon" class="h-11 w-11 rounded-2xl object-cover shadow" />
                  <div>
                    <h2 class="text-sm font-semibold">Web 端图标与登录页展示</h2>
                    <p class="mt-0.5 text-[11px] opacity-60">
                      {uiDraft.site_icon_url
                        ? '当前使用自定义图标，同步应用于浏览器 Favicon、桌面快捷图标与站点 Logo'
                        : '当前自动使用所选主题配套的专属 Web 图标，也可上传自定义图片覆盖'}
                    </p>
                  </div>
                </div>
                <div class="flex items-center gap-2">
                  <input bind:this={iconFileInput} type="file" accept="image/png,image/jpeg,image/webp,image/svg+xml,image/x-icon,.ico" class="hidden" onchange={onUploadSiteIcon} />
                  <button
                    type="button"
                    disabled={uploadingIcon}
                    onclick={() => iconFileInput.click()}
                    class="k-pill k-tap h-8 rounded-full bg-black/6 px-3.5 text-xs font-medium dark:bg-white/10"
                  >{uploadingIcon ? '上传中...' : '上传 Web 图标'}</button>
                  {#if uiDraft.site_icon_url}
                    <button
                      type="button"
                      onclick={() => {
                        uiDraft.site_icon_url = '';
                        previewUi();
                      }}
                      class="k-pill k-tap h-8 rounded-full bg-red-500/12 px-3 text-xs text-red-400"
                    >清除图标</button>
                  {/if}
                </div>
              </div>

              <div class="grid gap-3 text-xs sm:grid-cols-2">
                <label class="space-y-1 sm:col-span-2">
                  <span class="opacity-75">站点名称（网页标题）</span>
                  <input bind:value={uiDraft.site_title} oninput={() => previewUi()} placeholder="KoraFS" class="k-input w-full rounded-xl px-3 py-2" />
                </label>
                <label class="space-y-1 sm:col-span-2">
                  <span class="opacity-75">登录主标题</span>
                  <input bind:value={uiDraft.login_title} placeholder="KoraFS" class="k-input w-full rounded-xl px-3 py-2" />
                </label>
                <label class="space-y-1 sm:col-span-2">
                  <span class="opacity-75">登录副标题</span>
                  <input bind:value={uiDraft.login_subtitle} placeholder="私有文件、影音播放与统一下载控制台" class="k-input w-full rounded-xl px-3 py-2" />
                </label>
                <label class="space-y-1 sm:col-span-2">
                  <span class="opacity-75">登录后欢迎语弹窗（留空不显示）</span>
                  <input bind:value={uiDraft.login_notice} placeholder="登录账号后以弹窗显示" class="k-input w-full rounded-xl px-3 py-2" />
                </label>
              </div>

              <div class="flex justify-end pt-1">
                <button
                  onclick={saveUiSettings}
                  disabled={savingUi}
                  class="k-pill k-tap h-9 rounded-full bg-[var(--accent)] px-5 text-xs font-medium text-white shadow hover:brightness-110 disabled:opacity-50"
                >{savingUi ? '保存中...' : '保存界面设置'}</button>
              </div>
            </section>

          {:else}
            <!-- 关于页面：标题严格仅为“关于”，展示版本、更新检查、开源致谢与免责声明 -->
            <section class="glass-panel space-y-4 rounded-3xl p-4 sm:p-5">
              <div class="flex items-center justify-between gap-3">
                <div class="flex min-w-0 items-center gap-3">
                  <img src={getEffectiveSiteIcon(appStore.ui)} alt="logo" class="h-12 w-12 shrink-0 rounded-2xl object-cover shadow" />
                  <div>
                    <div class="flex items-center gap-2 text-base font-semibold">
                      <span>koraFS</span>
                      <span class="k-pill h-5 rounded-full bg-black/6 px-2.5 text-[11px] font-normal opacity-80 dark:bg-white/10">{appVersion}</span>
                      <a
                        href="https://github.com/88860/korafs"
                        target="_blank"
                        rel="noopener noreferrer"
                        title="GitHub · koraFS"
                        aria-label="GitHub"
                        class="k-tap inline-flex h-6 w-6 items-center justify-center rounded-full bg-black/6 opacity-75 transition hover:bg-black/12 hover:opacity-100 dark:bg-white/10 dark:hover:bg-white/15"
                      >
                        <svg viewBox="0 0 24 24" width="14" height="14" fill="currentColor" aria-hidden="true">
                          <path d="M12 2C6.477 2 2 6.484 2 12.017c0 4.425 2.865 8.18 6.839 9.504.5.092.682-.217.682-.483 0-.237-.008-.868-.013-1.703-2.782.605-3.369-1.343-3.369-1.343-.454-1.158-1.11-1.466-1.11-1.466-.908-.62.069-.608.069-.608 1.003.07 1.53 1.032 1.53 1.032.892 1.53 2.341 1.088 2.91.832.092-.647.35-1.088.636-1.338-2.22-.253-4.555-1.113-4.555-4.951 0-1.093.39-1.988 1.029-2.688-.103-.253-.446-1.272.098-2.65 0 0 .84-.27 2.75 1.026A9.564 9.564 0 0 1 12 6.844a9.59 9.59 0 0 1 2.504.337c1.909-1.296 2.747-1.027 2.747-1.027.546 1.379.202 2.398.1 2.651.64.7 1.028 1.595 1.028 2.688 0 3.848-2.339 4.695-4.566 4.943.359.309.678.92.678 1.855 0 1.338-.012 2.419-.012 2.747 0 .268.18.58.688.482A10.02 10.02 0 0 0 22 12.017C22 6.484 17.522 2 12 2Z" />
                        </svg>
                      </a>
                    </div>
                    <p class="mt-0.5 text-[11px] opacity-65">{appStore.t('settings.curVersion')} {appVersion}</p>
                  </div>
                </div>
                {#if isAdmin}
                  <button
                    onclick={checkUpdate}
                    disabled={checkingUpdate}
                    class="k-pill k-tap h-8 shrink-0 rounded-full bg-[var(--accent)] px-4 text-xs font-medium text-white shadow hover:brightness-110 disabled:opacity-50"
                  >{checkingUpdate ? appStore.t('settings.checkingUpdate') : appStore.t('settings.checkUpdate')}</button>
                {/if}
              </div>

              {#if updateError}
                <div class="k-anim-dock rounded-2xl border border-red-500/35 bg-red-500/10 p-3 text-xs text-red-400">{updateError}</div>
              {:else if updateInfo}
                <div class="k-anim-dock space-y-1.5 rounded-2xl border border-black/8 bg-black/5 p-3 text-xs dark:border-white/10 dark:bg-white/5">
                  <div class="flex items-center justify-between">
                    <span class="font-medium {updateInfo.has_update ? 'text-[var(--accent)]' : 'text-emerald-500 dark:text-emerald-400'}">
                      {updateInfo.has_update ? appStore.t('settings.hasUpdate', { ver: updateInfo.latest_version }) : appStore.t('settings.isLatest', { ver: updateInfo.current_version })}
                    </span>
                    <a href={updateInfo.release_url} target="_blank" rel="noopener" class="text-[11px] text-[var(--accent)] hover:underline">{appStore.t('settings.viewRelease')}</a>
                  </div>
                  {#if updateInfo.notes}
                    <div class="max-h-28 overflow-y-auto whitespace-pre-wrap text-[11px] opacity-70">{updateInfo.notes}</div>
                  {/if}
                </div>
              {/if}
            </section>

            <section class="glass-panel space-y-2.5 rounded-3xl p-4 text-xs sm:p-5">
              <h2 class="text-sm font-semibold">{appStore.t('settings.ossTitle')}</h2>
              <div class="divide-y divide-black/5 dark:divide-white/8">
                {#each ossProjects as item}
                  <div class="flex flex-wrap items-center justify-between gap-2 py-2.5">
                    <div>
                      <div class="font-medium">{item.name}</div>
                      <div class="text-[11px] opacity-60">{item.role}</div>
                    </div>
                    <span class="k-pill h-5 rounded-full bg-black/5 px-2.5 text-[10px] opacity-75 dark:bg-white/10">{item.license}</span>
                  </div>
                {/each}
              </div>
            </section>

            <section class="glass-panel space-y-2 rounded-3xl p-4 text-xs sm:p-5">
              <h2 class="text-sm font-semibold">{appStore.t('settings.disclaimerTitle')}</h2>
              <div class="space-y-1.5 text-[11px] leading-relaxed opacity-70">
                <p>{appStore.t('settings.disclaimer1')}</p>
                <p>{appStore.t('settings.disclaimer2')}</p>
                <p>{appStore.t('settings.disclaimer3')}</p>
              </div>
            </section>
          {/if}
        </div>
      {/key}
    </div>
  {/if}
</div>

<!-- 宿主机逐级可视化目录选择器弹窗 -->
{#if hostDirPicker}
  <div
    use:portal
    use:backdropClose={() => (hostDirPicker = null)}
    class="k-anim-backdrop fixed inset-0 z-50 flex items-end justify-center bg-black/60 backdrop-blur-sm sm:items-center sm:p-4"
  >
    <div class="glass-float k-anim-sheet flex max-h-[82vh] w-full max-w-lg flex-col gap-3 rounded-t-3xl p-4 text-xs shadow-2xl sm:rounded-3xl sm:p-5">
      <div class="flex items-center justify-between gap-2">
        <span class="text-sm font-semibold">选择服务器目录</span>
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

      <div class="min-h-0 flex-1 divide-y divide-black/5 overflow-y-auto rounded-2xl border border-black/8 px-2 dark:divide-white/8 dark:border-white/10">
        {#if hostDirPicker.loading}
          <div class="py-8 text-center opacity-60">{appStore.t('app.loading')}</div>
        {:else if hostDirPicker.dirs.length === 0}
          <div class="py-8 text-center opacity-50">{appStore.t('archive.noSubdirs')}</div>
        {:else}
          {#each hostDirPicker.dirs as d}
            <button
              type="button"
              onclick={() => browseHostDir(d.path)}
              class="flex w-full items-center justify-between px-2.5 py-2.5 text-left hover:bg-black/5 dark:hover:bg-white/8"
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
        >选定当前目录</button>
      </div>
    </div>
  </div>
{/if}

{#if dlActionConfirm}
  <div
    use:portal
    role="dialog"
    aria-modal="true"
    tabindex="-1"
    onclick={() => (dlActionConfirm = null)}
    onkeydown={(e) => { if (e.key === 'Escape') dlActionConfirm = null; }}
    class="fixed inset-0 z-[95] flex items-center justify-center bg-black/55 p-4 backdrop-blur-xs"
  >
    <div
      role="presentation"
      onclick={(e) => e.stopPropagation()}
      onkeydown={(e) => e.stopPropagation()}
      class="glass-float k-anim-modal w-full max-w-sm space-y-4 rounded-3xl p-5 shadow-2xl"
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
        >取消</button>
        <button
          type="button"
          onclick={runConfirmedDlAction}
          class="k-pill k-tap h-8 rounded-full px-4 text-xs font-medium text-white shadow {dlActionConfirm.danger ? 'bg-red-600 hover:bg-red-500' : 'bg-[var(--accent)] hover:brightness-110'}"
        >{dlActionConfirm.confirmText}</button>
      </div>
    </div>
  </div>
{/if}
