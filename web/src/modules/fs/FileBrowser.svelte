<script module lang="ts">
  import type { Component } from 'svelte';
  const zhCollator = new Intl.Collator('zh-CN');
  const VIDEO_EXTS = new Set(['mp4', 'm4v', 'mkv', 'webm', 'mov', 'avi', 'flv', 'f4v', 'wmv', 'asf', 'ts', 'm2ts', 'mts', 'mpg', 'mpeg', 'mpe', 'vob', 'rmvb', 'rm', '3gp', '3g2', 'ogv', 'mxf', 'divx']);
  const AUDIO_EXTS = new Set(['flac', 'ape', 'ogg', 'm4a', 'mp3', 'wav', 'opus']);
  const IMAGE_EXTS = new Set(['jpg', 'jpeg', 'jpe', 'jfif', 'png', 'webp', 'gif', 'bmp', 'avif', 'heic', 'heif', 'tif', 'tiff', 'ico', 'svg']);
  const OFFICE_EXTS = new Set(['docx', 'doc', 'xlsx', 'xls', 'csv', 'tsv', 'pptx', 'ppt', 'odt', 'ods', 'odp', 'pdf']);
  const ARCHIVE_EXTS = new Set([
    'zip', '7z', 'rar', 'tar', 'gz', 'tgz', 'bz2', 'tbz2', 'xz', 'txz',
    'zst', 'tzst', 'lzma', 'iso', 'cab', 'wim', 'deb', 'rpm', 'cpio',
    'arj', 'lzh', 'lha', 'cbz', 'cbr', 'cb7', 'apk', 'jar', 'war', 'ear',
    'dmg', 'xar', 'msi', 'vhd', 'vhdx', 'udf', 'squashfs',
  ]);
  const TEXT_EXTS = new Set(['md', 'markdown', 'txt', 'json', 'yaml', 'yml', 'toml', 'ini', 'xml', 'html', 'css', 'sql', 'sh', 'rs', 'ts', 'js', 'py', 'conf', 'log', 'srt', 'ass', 'vtt']);
  let mediaPlayerPromise: Promise<Component<any>> | null = null;
  let archiveModalPromise: Promise<Component<any>> | null = null;
  const loadMediaPlayer = () =>
    (mediaPlayerPromise ??= import('../player/MediaPlayer.svelte')
      .then((m) => m.default)
      .catch((err) => {
        mediaPlayerPromise = null;
        throw err;
      }));
  const loadArchiveModal = () =>
    (archiveModalPromise ??= import('./ArchiveModal.svelte')
      .then((m) => m.default)
      .catch((err) => {
        archiveModalPromise = null;
        throw err;
      }));
</script>

<script lang="ts">
  import { onDestroy, onMount } from 'svelte';
  import { api, type FileEntry } from '../../shared/api/client';
  import { appStore, getEffectiveSiteIcon } from '../../shared/stores/app.svelte';
  import { uploadStore, extractDroppedItems } from '../../shared/stores/uploads.svelte';
  import { taskStore } from '../../shared/stores/tasks.svelte';
  import { backdropClose } from '../../shared/actions/backdrop';
  import { lazyThumb, abortPendingThumbs, resumePendingThumbs, evictThumbCache } from '../../shared/actions/thumb';
  import { portal } from '../../shared/actions/portal';
  import { copyText } from '../../shared/utils/clipboard';
  import { fileExt, formatBitrate, formatBytes, formatClock, formatDateTimeMinute } from '../../shared/utils/format';
  import { formatShortcut, hasPrimaryMod, isEditableTarget, isMacPlatform } from '../../shared/utils/shortcuts';
  import { createDndAutoScroller } from '../../shared/utils/useDndScrolling';
  import FileIcon from '../../shared/components/FileIcon.svelte';
  import TopMenuButton from '../../shared/components/TopMenuButton.svelte';
  import UserAvatar from '../../shared/components/UserAvatar.svelte';
  import ActivitySpinner from '../../shared/components/ActivitySpinner.svelte';
  import DragLayer from './DragLayer.svelte';

  type SortKey = 'name' | 'mtime' | 'size';

  let viewMode = $state<'grid' | 'list'>(
    typeof localStorage !== 'undefined' && localStorage.getItem('korafs_view') === 'list' ? 'list' : 'grid'
  );
  let sortBy = $state<SortKey>('name');
  let sortDesc = $state(false);
  let sortMenuOpen = $state(false);
  let addBtnEl = $state<HTMLButtonElement | null>(null);
  let addMenuPos = $state({ top: 52, right: 56 });
  let showHidden = $state(typeof localStorage !== 'undefined' && localStorage.getItem('korafs_show_hidden') === '1');
  const addMenuOpen = $derived(appStore.activePopover === 'add');

  let searchText = $state('');
  let searchHits = $state.raw<(FileEntry & { mount?: string })[] | null>(null);
  let searching = $state(false);
  let searchTimer: ReturnType<typeof setTimeout> | null = null;
  let searchSeq = 0;
  let searchAbort: AbortController | null = null;

  let notice = $state<{ text: string; kind: 'info' | 'err' } | null>(null);
  let noticeTimer: any = null;

  const moreActionOpen = $derived(appStore.activePopover === 'more');
  let uploadInput = $state<HTMLInputElement>();
  let desktopSearchInput = $state<HTMLInputElement>();
  let folderUploadInput = $state<HTMLInputElement>();
  const isAdmin = $derived(appStore.user?.role === 'admin');
  const isReadonly = $derived(Boolean(appStore.user?.readonly) && !isAdmin);

  async function handleLogout() {
    try { await api('/auth/logout', { method: 'POST' }); } catch {}
    searchText = '';
    searchHits = null;
    clipboard = null;
    selected = new Set();
    selectMode = false;
    playingPath = null;
    playingPlaylist = [];
    pendingFsRefreshWhilePlaying = false;
    archivePath = null;
    inlineRename = null;
    diskInfo = null;
    appStore.resetSession();
  }
  const canAccessHidden = $derived(isAdmin || (!isReadonly && Boolean(appStore.user?.allow_hidden)));
  const effectiveShowHidden = $derived(canAccessHidden && showHidden);
  let dragDepth = $state(0);
  const isDraggingOver = $derived(dragDepth > 0 && !isReadonly);

  // 主界面显式磁盘容量状态
  let diskInfo = $state<{ total_bytes: number; used_bytes: number; avail_bytes: number; used_percent: number } | null>(null);

  // 多选、框选范围与剪贴板状态
  let selectMode = $state(false);
  let selected = $state<Set<string>>(new Set());
  let lastSelectAnchor: string | null = null;
  let clipboard = $state<{ mode: 'copy' | 'move'; mount: string; paths: string[] } | null>(null);
  let longPressTimer: any = null;
  let longPressStart: { x: number; y: number } | null = null;
  let suppressNextClick = false;
  let ignoreWindowClickUntil = 0;

  // 鼠标拖拽框选范围 & 边缘自动滚屏
  let entriesSurfaceEl = $state<HTMLElement | null>(null);
  let isScrolled = $state(false);
  let marqueeStart: {
    x: number;
    y: number;
    startScrollTop: number;
    lastClientX: number;
    lastClientY: number;
    additive: boolean;
    base: Set<string>;
    itemRects: Array<{ path: string; left: number; right: number; top: number; bottom: number }>;
  } | null = null;
  let marqueeBox = $state<{ left: number; top: number; width: number; height: number } | null>(null);

  // 原地重命名状态（支持 IME 组合输入保护与主文件名智能选区）
  let inlineRename = $state<{
    path: string;
    mount: string;
    oldName: string;
    isDir: boolean;
    value: string;
    busy: boolean;
  } | null>(null);
  let inlineRenameComposing = false;
  let inlineRenameInputEl = $state<HTMLInputElement | null>(null);
  const isMac = isMacPlatform();

  const dndScroller = createDndAutoScroller(() => entriesSurfaceEl, {
    edgeSize: 72,
    maxSpeed: 22,
    onScrollTick: () => {
      if (marqueeStart) updateMarqueeSelection(marqueeStart.lastClientX, marqueeStart.lastClientY);
    },
  });


  // 右键 / 长按菜单 & PC 空白处右键菜单 & 磨砂输入弹窗
  let ctxMenu = $state<{ x: number; y: number; entry: FileEntry & { mount?: string } } | null>(null);
  let blankCtxMenu = $state<{ x: number; y: number } | null>(null);
  let lastPointerType = $state(
    typeof window !== 'undefined' &&
      typeof window.matchMedia === 'function' &&
      window.matchMedia('(pointer: coarse)').matches &&
      !window.matchMedia('(pointer: fine)').matches
      ? 'touch'
      : 'mouse',
  );
  const allowHtml5Drag = $derived(lastPointerType === 'mouse');
  $effect(() => {
    if (appStore.activePopover !== 'ctx' && ctxMenu) {
      ctxMenu = null;
    }
    if (appStore.activePopover !== 'blankctx' && blankCtxMenu) {
      blankCtxMenu = null;
    }
  });
  let inputModal = $state<{
    title: string;
    placeholder: string;
    value: string;
    confirmText: string;
    busy?: boolean;
    onConfirm: (val: string) => Promise<void> | void;
  } | null>(null);
  let deleteModal = $state<{ mount?: string; paths: string[]; busy: boolean } | null>(null);
  interface PropertiesData {
    kind: 'file' | 'dir' | 'multi';
    name?: string;
    path?: string;
    parent_dir: string;
    size: number;
    ext?: string;
    mime?: string;
    mtime?: number;
    ctime?: number | null;
    is_hidden?: boolean;
    file_count?: number;
    dir_count?: number;
    item_count?: number;
    selected_files?: number;
    selected_dirs?: number;
    names?: string[];
    all_hidden?: boolean;
    any_hidden?: boolean;
    truncated?: boolean;
    readonly: boolean;
    can_toggle_hidden: boolean;
    media?: {
      kind: 'video' | 'audio' | 'image';
      width?: number | null;
      height?: number | null;
      duration_sec?: number | null;
      bit_rate?: number | null;
      fps?: number | null;
      video_codec?: string | null;
      video_profile?: string | null;
      pix_fmt?: string | null;
      audio_codec?: string | null;
      audio_channels?: number | null;
      audio_sample_rate?: number | null;
      audio_tracks?: number;
      subtitle_tracks?: number;
      container?: string | null;
      image_format?: string | null;
      color_space?: string | null;
      frames?: number | null;
      camera?: string | null;
      date_taken?: string | null;
      title?: string | null;
      artist?: string | null;
      album?: string | null;
    } | null;
    doc?: {
      kind: 'pdf' | 'office' | 'text';
      pages?: number;
      format?: string;
      slides?: number;
      sheets?: number;
      entries?: number;
      lines?: number;
      chars?: number;
      encoding?: string;
    } | null;
    archive?: {
      format: string;
      entry_count: number;
      uncompressed_size: number;
      compression_ratio?: number | null;
      encrypted: boolean;
    } | null;
  }

  function fmtImageResolution(w?: number | null, h?: number | null): string {
    if (!w || !h) return '';
    const mp = (w * h) / 1_000_000;
    return mp >= 0.1 ? `${w} × ${h} (${mp >= 10 ? mp.toFixed(1) : mp.toFixed(2)} MP)` : `${w} × ${h}`;
  }

  function fmtDirMeta(entry: FileEntry): string {
    const countLabel = entry.item_count !== undefined && entry.item_count !== null
      ? appStore.t('fs.itemsCount', { n: entry.item_count })
      : appStore.t('fs.folderLabel');
    return `${countLabel} · ${fmtSize(entry.size)}`;
  }

  function fmtMediaDuration(sec?: number | null): string {
    if (!sec || !Number.isFinite(sec) || sec <= 0) return '';
    return formatClock(Math.round(sec));
  }

  const fmtBitrate = (bps?: number | null): string => formatBitrate(bps);

  function fmtAudioChannels(ch?: number | null): string {
    if (!ch || ch <= 0) return '';
    if (ch === 1) return '1.0';
    if (ch === 2) return '2.0';
    if (ch === 6) return '5.1';
    if (ch === 8) return '7.1';
    return `${ch}ch`;
  }
  let propsModal = $state<{
    mount: string;
    paths: string[];
    loading: boolean;
    togglingHidden: boolean;
    error: string | null;
    data: PropertiesData | null;
  } | null>(null);

  // 预览与分享配置弹窗
  interface RichShareResult {
    token: string;
    filename?: string;
    direct_url: string;
    expires_at?: number;
    is_dir?: boolean;
  }
  let shareModal = $state<{
    items: Array<{ mount: string; path: string; name: string; isDir: boolean; mime: string; size: number }>;
    ttlPreset: 1 | 7 | 30 | 0 | -1;
    customDays: number;
    loading: boolean;
    results: Array<{ token: string; name: string; isDir: boolean; mime: string; size: number; url: string; expiresAt: number }>;
    copiedKey: string | null;
  } | null>(null);
  let shareReqSeq = 0;
  let shareCopiedTimer: ReturnType<typeof setTimeout> | null = null;
  let playingPath = $state<string | null>(null);
  let playingPlaylist = $state<Array<{ mount: string; path: string; name: string }>>([]);
  let pendingFsRefreshWhilePlaying = false;
  let archivePath = $state<string | null>(null);

  type CompressFormat = 'zip' | '7z' | 'tar.gz' | 'tar.xz' | 'tar.bz2' | 'tar' | 'wim' | 'gz' | 'xz' | 'bz2';
  type CompressLevel = 'fast' | 'normal' | 'max';
  const ARCHIVE_STRIP_RE = /\.(tar\.gz|tar\.bz2|tar\.xz|tgz|tbz2|txz|zip|7z|tar|wim|gz|bz2|xz)$/i;
  let compressModal = $state<{
    mount: string;
    paths: string[];
    name: string;
    format: CompressFormat;
    level: CompressLevel;
    password: string;
    singleFile: boolean;
    busy: boolean;
  } | null>(null);
  type ConflictAction = 'overwrite' | 'rename' | 'skip';
  interface TransferItem { src_path: string; dst_path: string; name: string }
  // 纯内存冲突弹窗状态：页面刷新即自动销毁，绝不持久化或自动执行移动
  let conflictModal = $state<{
    mode: 'move' | 'copy';
    srcMount: string;
    dstMount: string;
    targetDir: string;
    items: TransferItem[];
    conflicts: string[];
    clearClipboard: boolean;
    busy: boolean;
  } | null>(null);
  $effect(() => {
    appStore.mediaPlaying = Boolean(playingPath);
  });

  $effect(() => {
    if (appStore.activeTab !== 'files') return;
    appStore.bottomBarActive = Boolean((selectMode && visibleSelectedPaths.length > 0) || (clipboard && !isReadonly));
  });

  const extOf = fileExt;
  const isVideo = (e: FileEntry) => e.mime.startsWith('video/') || VIDEO_EXTS.has(extOf(e.name));
  const isAudio = (e: FileEntry) => e.mime.startsWith('audio/') || AUDIO_EXTS.has(extOf(e.name));
  const isImage = (e: FileEntry) => e.mime.startsWith('image/') || IMAGE_EXTS.has(extOf(e.name));
  const isOffice = (e: FileEntry) => OFFICE_EXTS.has(extOf(e.name));
  const isArchive = (e: FileEntry) => ARCHIVE_EXTS.has(extOf(e.name));
  const isText = (e: FileEntry) => e.mime.startsWith('text/') || TEXT_EXTS.has(extOf(e.name));

  function showNotice(text: string, kind: 'info' | 'err' = 'info', duration = 3500) {
    notice = { text, kind };
    clearTimeout(noticeTimer);
    if (duration > 0) {
      noticeTimer = setTimeout(() => (notice = null), duration);
    }
  }

  function setViewMode(mode: 'grid' | 'list') {
    viewMode = mode;
    try { localStorage.setItem('korafs_view', mode); } catch {}
  }

  let renderLimit = $state(140);
  let renderChunkRaf: number | null = null;
  function cancelRenderChunkRaf() {
    if (renderChunkRaf !== null) {
      cancelAnimationFrame(renderChunkRaf);
      renderChunkRaf = null;
    }
  }
  function scheduleProgressiveRender(targetLen: number, immediate = false) {
    cancelRenderChunkRaf();
    if (immediate || targetLen <= 140) {
      renderLimit = Math.max(140, targetLen);
      return;
    }
    renderLimit = 140;
    const step = () => {
      renderChunkRaf = null;
      if (fsDestroyed) return;
      if (renderLimit >= targetLen) return;
      renderLimit = Math.min(targetLen, renderLimit + 220);
      if (renderLimit < targetLen) {
        renderChunkRaf = requestAnimationFrame(step);
      }
    };
    renderChunkRaf = requestAnimationFrame(step);
  }

  let sortedEntries = $derived.by(() => {
    const source = searchHits !== null ? searchHits : appStore.entries;
    return [...source].sort((a, b) => {
      if (a.is_dir !== b.is_dir) return a.is_dir ? -1 : 1;
      let cmp = 0;
      if (sortBy === 'size') cmp = a.size - b.size;
      else if (sortBy === 'mtime') cmp = a.mtime - b.mtime;
      else cmp = zhCollator.compare(a.name, b.name);
      return sortDesc ? -cmp : cmp;
    });
  });

  let visibleEntries = $derived(
    searchHits !== null || sortedEntries.length <= renderLimit
      ? sortedEntries
      : sortedEntries.slice(0, renderLimit)
  );

  let entryByPath = $derived.by(() => {
    const map = new Map<string, FileEntry & { mount?: string }>();
    const source = (searchHits !== null ? searchHits : appStore.entries) as (FileEntry & { mount?: string })[];
    for (let i = 0; i < source.length; i++) {
      map.set(source[i].path, source[i]);
    }
    return map;
  });


  let visibleSelectedPaths = $derived(sortedEntries.filter((e) => selected.has(e.path)).map((e) => e.path));
  let allSelected = $derived(sortedEntries.length > 0 && visibleSelectedPaths.length === sortedEntries.length);
  let breadcrumbs = $derived(appStore.currentPath ? appStore.currentPath.split('/').filter(Boolean) : []);
  let currentTitle = $derived(
    breadcrumbs.length > 0 ? breadcrumbs[breadcrumbs.length - 1] : appStore.t('fs.allFiles')
  );
  let sortSummary = $derived(
    `${sortBy === 'name' ? appStore.t('fs.colName') : sortBy === 'mtime' ? appStore.t('fs.sortTimeShort') : appStore.t('fs.sortSizeShort')} · ${sortDesc ? appStore.t('fs.sortDesc') : appStore.t('fs.sortAsc')}`
  );

  async function runSearch(immediate = false) {
    const q = searchText.trim();
    if (searchTimer) {
      clearTimeout(searchTimer);
      searchTimer = null;
    }
    searchAbort?.abort();
    searchAbort = null;
    if (!q) {
      searchSeq++;
      searchHits = null;
      searching = false;
      if (selected.size > 0) exitSelectMode();
      return;
    }
    const seq = ++searchSeq;
    const exec = async () => {
      searchTimer = null;
      const ctrl = new AbortController();
      searchAbort = ctrl;
      searching = true;
      try {
        const hits = await api<(FileEntry & { mount: string })[]>(
          `/fs/search?mount=${encodeURIComponent(appStore.currentMount)}&path=${encodeURIComponent(appStore.currentPath)}&q=${encodeURIComponent(q)}&limit=100&show_hidden=${effectiveShowHidden ? 'true' : 'false'}`,
          { signal: ctrl.signal }
        );
        if (seq !== searchSeq) return;
        searchHits = hits;
        if (selected.size > 0) {
          const live = new Set((searchHits ?? []).map((e) => e.path));
          const next = new Set([...selected].filter((p) => live.has(p)));
          if (next.size !== selected.size) selected = next;
          if (next.size === 0) selectMode = false;
        }
      } catch (e: unknown) {
        if (seq !== searchSeq || (e instanceof Error && e.name === 'AbortError')) return;
        searchHits = null;
      } finally {
        if (seq === searchSeq) {
          searching = false;
          if (searchAbort === ctrl) searchAbort = null;
        }
      }
    };
    if (immediate) await exec();
    else searchTimer = setTimeout(exec, 200);
  }

  function closeSearch() {
    if (searchTimer) {
      clearTimeout(searchTimer);
      searchTimer = null;
    }
    searchAbort?.abort();
    searchAbort = null;
    searchSeq++;
    searching = false;
    searchText = '';
    searchHits = null;
    if (selected.size > 0) exitSelectMode();
  }

  function goUp() {
    if (searchText || searchHits !== null) {
      closeSearch();
      return;
    }
    if (appStore.currentPath) {
      const segs = appStore.currentPath.split('/');
      segs.pop();
      loadDir(segs.join('/'));
    }
  }

  function entriesEqual(a: FileEntry[], b: FileEntry[]): boolean {
    if (a.length !== b.length) return false;
    for (let i = 0; i < a.length; i++) {
      const x = a[i];
      const y = b[i];
      if (x.path !== y.path || x.size !== y.size || x.mtime !== y.mtime || x.item_count !== y.item_count) {
        return false;
      }
    }
    return true;
  }

  function isEntryHidden(entry: Pick<FileEntry, 'name' | 'is_hidden'>): boolean {
    return Boolean(entry.is_hidden || entry.name.startsWith('.'));
  }

  async function toggleShowHidden() {
    if (!canAccessHidden) return;
    showHidden = !showHidden;
    try {
      localStorage.setItem('korafs_show_hidden', showHidden ? '1' : '0');
    } catch {}
    appStore.invalidateDirCache();
    if (searchHits !== null && searchText.trim()) {
      await runSearch(true);
    }
    await loadDir(appStore.currentPath, { force: true });
  }

  function computeToggledPath(relPath: string, hidden: boolean): string {
    const idx = relPath.lastIndexOf('/');
    const dir = idx >= 0 ? relPath.slice(0, idx + 1) : '';
    const base = idx >= 0 ? relPath.slice(idx + 1) : relPath;
    if (hidden) {
      return base.startsWith('.') ? relPath : `${dir}.${base}`;
    }
    const trimmed = base.replace(/^\.+/, '');
    return trimmed ? `${dir}${trimmed}` : relPath;
  }

  let propsSeq = 0;

  async function openProperties(paths: string[], mountOverride?: string) {
    if (paths.length === 0) return;
    closePopovers();
    appStore.pushNavLayer('fs-props');
    const seq = ++propsSeq;
    const mount = mountOverride || appStore.currentMount;
    propsModal = { mount, paths: [...paths], loading: true, togglingHidden: false, error: null, data: null };
    try {
      const data = await api<PropertiesData>('/fs/properties', {
        method: 'POST',
        body: JSON.stringify({ mount, paths }),
      });
      if (seq === propsSeq && !fsDestroyed && propsModal) {
        propsModal = { ...propsModal, loading: false, data };
      }
    } catch (e: unknown) {
      if (seq === propsSeq && !fsDestroyed && propsModal) {
        propsModal = { ...propsModal, loading: false, error: appStore.err(e) };
      }
    }
  }

  async function togglePropsHidden() {
    if (!propsModal || !propsModal.data || !propsModal.data.can_toggle_hidden || propsModal.togglingHidden) return;
    const curHidden = propsModal.data.kind === 'multi' ? Boolean(propsModal.data.all_hidden) : Boolean(propsModal.data.is_hidden);
    const nextHidden = !curHidden;
    const targetMount = propsModal.mount;
    const curSeq = ++propsSeq;
    const oldPaths = [...propsModal.paths];
    propsModal = { ...propsModal, togglingHidden: true };
    try {
      const res = await api<{ ok: boolean; updated: number }>('/fs/toggle-hidden', {
        method: 'POST',
        body: JSON.stringify({ mount: targetMount, paths: oldPaths, hidden: nextHidden }),
      });
      if (fsDestroyed || curSeq !== propsSeq) return;
      const nextPaths = oldPaths.map((rp) => computeToggledPath(rp, nextHidden));
      evictThumbCache(targetMount, [...oldPaths, ...nextPaths]);
      for (const rp of oldPaths) {
        appStore.invalidateDirCache(targetMount, parentDirOf(rp));
      }
      if (res.updated > 0) {
        showNotice(appStore.t(nextHidden ? 'fs.hiddenDone' : 'fs.unhiddenDone', { n: res.updated }));
      }
      await refreshCurrent();
      if (fsDestroyed || curSeq !== propsSeq) return;
      if (nextHidden && !effectiveShowHidden) {
        // 默认视图下隐藏后文件从当前列表消失，自动关闭弹窗避免指向已隐藏项
        propsModal = null;
        exitSelectMode();
        return;
      }
      const refreshed = await api<PropertiesData>('/fs/properties', {
        method: 'POST',
        body: JSON.stringify({ mount: targetMount, paths: nextPaths }),
      });
      if (!fsDestroyed && curSeq === propsSeq && propsModal) {
        propsModal = { ...propsModal, paths: nextPaths, togglingHidden: false, data: refreshed };
      }
    } catch (e: unknown) {
      if (fsDestroyed || curSeq !== propsSeq) return;
      showNotice(appStore.err(e), 'err');
      if (propsModal) {
        propsModal = { ...propsModal, togglingHidden: false };
      }
    }
  }

  async function refreshCurrent(silent = false) {
    appStore.invalidateDirCache(appStore.currentMount, appStore.currentPath);
    if (searchHits !== null && searchText.trim()) {
      await runSearch(true);
    }
    await loadDir(appStore.currentPath, { force: true, silent });
  }

  let dirLoading = $state(appStore.entries.length === 0);
  let dirInitialized = $state(appStore.entries.length > 0);
  let navAnimActive = $state(false);
  let navAnimPending = false;
  let navAnimTimer: ReturnType<typeof setTimeout> | null = null;
  let loadDirSeq = 0;
  let loadDirAbort: AbortController | null = null;

  function triggerNavAnim() {
    if (Date.now() < appStore.suppressNextNavAnimUntil) return;
    if (navAnimTimer) clearTimeout(navAnimTimer);
    navAnimActive = true;
    navAnimTimer = setTimeout(() => {
      navAnimTimer = null;
      navAnimActive = false;
    }, 260);
  }

  async function loadDir(path = appStore.currentPath, opts?: { force?: boolean; silent?: boolean }) {
    const seq = ++loadDirSeq;
    const prevPath = appStore.currentPath;
    const isSwitch = path !== prevPath;
    const silent = Boolean(opts?.silent) && !isSwitch;
    const mainEl = typeof document !== 'undefined' ? document.getElementById('korafs-main-scroll') : null;
    if (isSwitch && mainEl) {
      appStore.saveDirScroll(appStore.currentMount, prevPath, mainEl.scrollTop);
    }
    loadDirAbort?.abort();
    const ctrl = new AbortController();
    loadDirAbort = ctrl;
    if (isSwitch) inlineRename = null;
    if (!silent) exitSelectMode();

    const prevEntries = appStore.entries;
    const cached = !opts?.force ? appStore.getDirCache(appStore.currentMount, path) : null;
    if (isSwitch) {
      abortPendingThumbs();
      appStore.currentPath = path;
      if (cached) {
        // 命中目录缓存：零延迟秒开，不清空列表、不闪烁加载态，并恢复上次滚动位置
        navAnimPending = false;
        triggerNavAnim();
        appStore.entries = cached;
        dirLoading = false;
        const savedTop = appStore.getDirScroll(appStore.currentMount, path);
        scheduleProgressiveRender(cached.length, savedTop > 0);
        if (mainEl) {
          requestAnimationFrame(() => {
            mainEl.scrollTop = savedTop;
            isScrolled = savedTop > 4;
            resumePendingThumbs();
          });
        } else {
          requestAnimationFrame(() => resumePendingThumbs());
        }
      } else {
        if (navAnimTimer) {
          clearTimeout(navAnimTimer);
          navAnimTimer = null;
        }
        navAnimActive = false;
        navAnimPending = true;
        cancelRenderChunkRaf();
        appStore.entries = [];
        dirLoading = true;
        if (mainEl) mainEl.scrollTop = 0;
        isScrolled = false;
      }
    } else if (!cached && !silent) {
      dirLoading = true;
    }

    try {
      const nextEntries = await api<FileEntry[]>(
        `/fs/list?mount=${encodeURIComponent(appStore.currentMount)}&path=${encodeURIComponent(path)}&show_hidden=${effectiveShowHidden ? 'true' : 'false'}`,
        { signal: ctrl.signal }
      );
      if (seq !== loadDirSeq) return;
      appStore.setDirCache(appStore.currentMount, path, nextEntries);
      appStore.currentPath = path;
      const baseList = silent ? appStore.entries : cached;
      if (!baseList || !entriesEqual(baseList, nextEntries)) {
        appStore.entries = nextEntries;
        const savedTop = isSwitch ? appStore.getDirScroll(appStore.currentMount, path) : 0;
        scheduleProgressiveRender(nextEntries.length, !isSwitch || savedTop > 0);
      }
      if (navAnimPending) {
        navAnimPending = false;
        triggerNavAnim();
      }
      if (!playingPath && !appStore.mediaPlaying) {
        requestAnimationFrame(() => resumePendingThumbs(Boolean(opts?.force) && !silent));
      }
    } catch (err: unknown) {
      if (ctrl.signal.aborted || seq !== loadDirSeq) return;
      if (isSwitch && !cached) {
        appStore.currentPath = prevPath;
        if (prevEntries.length > 0) {
          appStore.entries = prevEntries;
          scheduleProgressiveRender(prevEntries.length, true);
        }
      }
      if (!cached && !silent) showNotice(appStore.err(err), 'err');
    } finally {
      if (seq === loadDirSeq) {
        dirLoading = false;
        dirInitialized = true;
      }
    }
  }

  function closePopovers() {
    ctxMenu = null;
    blankCtxMenu = null;
    sortMenuOpen = false;
    appStore.activePopover = 'none';
  }

  function openCtxMenu(x: number, y: number, entry: FileEntry & { mount?: string }) {
    blankCtxMenu = null;
    sortMenuOpen = false;
    ctxMenu = { x, y, entry };
    appStore.activePopover = 'ctx';
  }

  // 右键 / 长按菜单一次定位：先隐藏测量真实尺寸并结合 visualViewport 计算边界，避免移动端边缘先出现在上方再闪跳到下方
  function fitViewportMenu(node: HTMLElement, pos: { x: number; y: number }) {
    const place = (p: { x: number; y: number }) => {
      const margin = 10;
      const vv = window.visualViewport;
      const vw = vv ? vv.width : window.innerWidth;
      const vh = vv ? vv.height : window.innerHeight;
      const offL = vv ? vv.offsetLeft : 0;
      const offT = vv ? vv.offsetTop : 0;
      const w = node.offsetWidth || node.getBoundingClientRect().width || 196;
      const h = node.offsetHeight || node.getBoundingClientRect().height || 260;

      const minL = offL + margin;
      const maxL = Math.max(minL, offL + vw - w - margin);
      let left = p.x;
      if (left + w + margin > offL + vw) {
        left = p.x - w;
      }
      left = Math.max(minL, Math.min(left, maxL));

      const minT = offT + margin;
      const maxT = Math.max(minT, offT + vh - h - margin);
      let top = p.y;
      if (top + h + margin > offT + vh) {
        top = p.y - h;
      }
      top = Math.max(minT, Math.min(top, maxT));

      node.style.left = `${Math.round(left)}px`;
      node.style.top = `${Math.round(top)}px`;
      node.style.visibility = 'visible';
    };
    node.style.visibility = 'hidden';
    place(pos);
    return {
      update(nextPos: { x: number; y: number }) {
        place(nextPos);
      },
    };
  }

  function toggleSort(k: SortKey) {
    if (sortBy === k) sortDesc = !sortDesc;
    else {
      sortBy = k;
      sortDesc = k !== 'name';
    }
  }

  function onBlankContextMenu(e: MouseEvent) {
    if (lastPointerType === 'touch') { e.preventDefault(); return; }
    // 严格仅限 PC 鼠标端空白处右键，手机端触屏长按不触发
    if (lastPointerType !== 'mouse') return;
    if (typeof window !== 'undefined' && !window.matchMedia('(hover: hover) and (pointer: fine)').matches) return;
    const target = e.target as HTMLElement | null;
    if (target?.closest('[data-entry-path], input, textarea, a, select')) return;
    if (inputModal || deleteModal || shareModal || playingPath || archivePath) return;
    e.preventDefault();
    ctxMenu = null;
    sortMenuOpen = false;
    blankCtxMenu = { x: e.clientX, y: e.clientY };
    appStore.activePopover = 'blankctx';
  }

  function enterSelectMode() {
    if (selectMode) return;
    selectMode = true;
    appStore.pushNavLayer('fs-select');
  }

  function exitSelectMode() {
    selectMode = false;
    if (appStore.activePopover === 'more') appStore.activePopover = 'none';
    selected = new Set();
    lastSelectAnchor = null;
  }

  function toggleSelectAll() {
    if (allSelected) {
      selected = new Set();
    } else {
      selected = new Set(sortedEntries.map((e) => e.path));
    }
  }

  function toggleSelect(path: string, exitIfEmpty = false) {
    const next = new Set(selected);
    if (next.has(path)) next.delete(path);
    else next.add(path);
    selected = next;
    lastSelectAnchor = path;
    if (exitIfEmpty && next.size === 0) selectMode = false;
  }

  function selectRangeTo(path: string, additive = true) {
    const paths = sortedEntries.map((e) => e.path);
    const toIdx = paths.indexOf(path);
    if (toIdx < 0) return;
    const fromIdx = lastSelectAnchor ? paths.indexOf(lastSelectAnchor) : toIdx;
    const start = fromIdx < 0 ? toIdx : Math.min(fromIdx, toIdx);
    const end = fromIdx < 0 ? toIdx : Math.max(fromIdx, toIdx);
    const next = additive ? new Set(selected) : new Set<string>();
    for (let i = start; i <= end; i++) {
      next.add(paths[i]);
    }
    selected = next;
    enterSelectMode();
    if (!lastSelectAnchor) lastSelectAnchor = path;
  }

  function onCheckboxClick(e: MouseEvent, entry: FileEntry & { mount?: string }) {
    e.stopPropagation();
    closePopovers();
    if (e.shiftKey) {
      selectRangeTo(entry.path, true);
      return;
    }
    enterSelectMode();
    toggleSelect(entry.path, false);
  }

  let diskRefreshInFlight = false;
  let diskRefreshSeq = 0;
  let diskPollTimer: any = null;
  let diskSyncTrailingTimer: any = null;

  async function refreshDiskUsage(fromPoll = false) {
    if (fsDestroyed) return;
    if (fromPoll && diskRefreshInFlight) return;
    const reqMount = appStore.currentMount;
    const seq = ++diskRefreshSeq;
    diskRefreshInFlight = true;
    try {
      const res = await api<{ total_bytes: number; used_bytes: number; avail_bytes: number; used_percent: number }>(`/fs/disk?mount=${encodeURIComponent(reqMount)}`);
      if (!fsDestroyed && seq === diskRefreshSeq && reqMount === appStore.currentMount) {
        if (
          !diskInfo ||
          diskInfo.total_bytes !== res.total_bytes ||
          diskInfo.used_bytes !== res.used_bytes ||
          diskInfo.avail_bytes !== res.avail_bytes ||
          diskInfo.used_percent !== res.used_percent
        ) {
          diskInfo = res;
        }
        lastDiskSyncAt = Date.now();
      }
    } catch {} finally {
      if (seq === diskRefreshSeq) {
        diskRefreshInFlight = false;
      }
    }
  }

  function scheduleDiskUsageSync(minGapMs = 1800) {
    if (fsDestroyed || appStore.activeTab !== 'files') return;
    const elapsed = Date.now() - lastDiskSyncAt;
    if (elapsed >= minGapMs) {
      clearTimeout(diskSyncTrailingTimer);
      diskSyncTrailingTimer = null;
      void refreshDiskUsage();
      return;
    }
    if (!diskSyncTrailingTimer) {
      diskSyncTrailingTimer = setTimeout(() => {
        diskSyncTrailingTimer = null;
        if (!fsDestroyed && appStore.activeTab === 'files' && (typeof document === 'undefined' || document.visibilityState === 'visible')) {
          void refreshDiskUsage();
        }
      }, Math.max(200, minGapMs - elapsed));
    }
  }

  function openDocumentTab(mountName: string, relPath: string) {
    appStore.pushNavLayer('doc');
    appStore.activeDocument = { mount: mountName, path: relPath };
  }

  function executeOpenEntry(entry: FileEntry & { mount?: string }) {
    resetDragState();
    const targetMount = entry.mount || appStore.currentMount;
    if (entry.mount && entry.mount !== appStore.currentMount) {
      appStore.currentMount = entry.mount;
    }
    if (entry.is_dir) {
      appStore.pushNavLayer('dir');
      closeSearch();
      return loadDir(entry.path);
    }
    if (isVideo(entry) || isAudio(entry)) {
      appStore.pushNavLayer('player');
      playingPlaylist = sortedEntries
        .filter((it) => !it.is_dir && (isVideo(it) || isAudio(it)))
        .map((it) => ({ mount: (it as any).mount || appStore.currentMount, path: it.path, name: it.name }));
      playingPath = entry.path;
    } else if (isArchive(entry)) {
      appStore.pushNavLayer('archive');
      archivePath = entry.path;
    } else if (isImage(entry)) {
      appStore.pushNavLayer('image');
      const imgList = sortedEntries
        .filter((it) => !it.is_dir && isImage(it))
        .map((it) => ({ mount: (it as any).mount || appStore.currentMount, path: it.path, name: it.name }));
      const idx = imgList.findIndex((it) => it.path === entry.path && it.mount === targetMount);
      appStore.activeImage = {
        mount: targetMount,
        path: entry.path,
        name: entry.name,
        list: imgList.length > 0 ? imgList : [{ mount: targetMount, path: entry.path, name: entry.name }],
        index: idx >= 0 ? idx : 0,
      };
    } else if (isOffice(entry) || isText(entry)) {
      openDocumentTab(targetMount, entry.path);
    } else {
      downloadBrowserFiles([entry.path]);
    }
  }

  function openEntry(entry: FileEntry & { mount?: string }, e?: MouseEvent) {
    if (suppressNextClick) {
      suppressNextClick = false;
      e?.stopPropagation();
      return;
    }
    if (e?.shiftKey) {
      e.preventDefault();
      e.stopPropagation();
      selectRangeTo(entry.path, true);
      return;
    }
    if (e && (e.ctrlKey || e.metaKey)) {
      e.preventDefault();
      e.stopPropagation();
      enterSelectMode();
      toggleSelect(entry.path, true);
      return;
    }
    if (selectMode) {
      toggleSelect(entry.path, false);
      return;
    }
    if (appStore.activePopover !== 'none') {
      closePopovers();
      return;
    }
    executeOpenEntry(entry);
  }

  function startLongPress(entry: FileEntry & { mount?: string }, e: PointerEvent) {
    if (e.pointerType === 'mouse') return;
    cancelLongPress();
    suppressNextClick = false;
    longPressStart = { x: e.clientX, y: e.clientY };
    longPressTimer = setTimeout(() => {
      longPressTimer = null;
      longPressStart = null;
      suppressNextClick = true;
      ignoreWindowClickUntil = Date.now() + 500;
      setTimeout(() => {
        suppressNextClick = false;
      }, 600);
      closePopovers();
      enterSelectMode();
      const next = new Set(selected);
      next.add(entry.path);
      selected = next;
      if (navigator.vibrate) navigator.vibrate(20);
    }, 420);
  }

  function moveLongPress(e: PointerEvent) {
    if (!longPressStart) return;
    if (Math.hypot(e.clientX - longPressStart.x, e.clientY - longPressStart.y) > 8) {
      cancelLongPress();
    }
  }

  function cancelLongPress() {
    clearTimeout(longPressTimer);
    longPressTimer = null;
    longPressStart = null;
  }

  function onContextMenu(e: MouseEvent, entry: FileEntry & { mount?: string }) {
    e.preventDefault();
    e.stopPropagation();
    if (lastPointerType === 'touch') return;
    openCtxMenu(e.clientX, e.clientY, entry);
  }

  function onSurfaceClick(e: MouseEvent) {
    if (Date.now() < ignoreWindowClickUntil || suppressNextClick) return;
    if (!selectMode && selected.size === 0) return;
    const target = e.target as HTMLElement | null;
    if (!target) return;
    if (target.closest('.glass-toolbar, .glass-float, [data-entry-path], button, input, a, textarea, select, [role="menu"], [role="dialog"]')) return;
    exitSelectMode();
  }

  function onSurfacePointerDown(e: PointerEvent) {
    if (e.pointerType !== 'mouse' || e.button !== 0) return;
    if ((e.target as HTMLElement)?.closest('.glass-toolbar, [data-entry-path], button, input, a, textarea, select')) return;
    if (inlineRename || inputModal || deleteModal || shareModal || playingPath || archivePath || conflictModal || compressModal) return;
    suppressNextClick = false;
    const startScrollTop = entriesSurfaceEl?.scrollTop || 0;
    const itemRects: Array<{ path: string; left: number; right: number; top: number; bottom: number }> = [];
    if (entriesSurfaceEl) {
      const nodes = entriesSurfaceEl.querySelectorAll<HTMLElement>('[data-entry-path]');
      for (const el of nodes) {
        const p = el.dataset.entryPath;
        if (!p) continue;
        const r = el.getBoundingClientRect();
        itemRects.push({
          path: p,
          left: r.left,
          right: r.right,
          top: r.top + startScrollTop,
          bottom: r.bottom + startScrollTop,
        });
      }
    }
    marqueeStart = {
      x: e.clientX,
      y: e.clientY,
      startScrollTop,
      lastClientX: e.clientX,
      lastClientY: e.clientY,
      additive: e.ctrlKey || e.metaKey || e.shiftKey,
      base: new Set(selected),
      itemRects,
    };
  }

  function updateMarqueeSelection(clientX: number, clientY: number) {
    if (!marqueeStart) return;
    const curScrollTop = entriesSurfaceEl?.scrollTop || 0;
    const scrollDelta = curScrollTop - marqueeStart.startScrollTop;
    const anchorY = marqueeStart.y - scrollDelta;
    const dx = clientX - marqueeStart.x;
    const dy = clientY - anchorY;
    if (!marqueeBox && Math.hypot(dx, dy) < 6) return;

    const left = Math.min(marqueeStart.x, clientX);
    const top = Math.min(anchorY, clientY);
    const width = Math.abs(dx);
    const height = Math.abs(dy);
    marqueeBox = { left, top, width, height };
    enterSelectMode();

    const right = left + width;
    const bottom = top + height;
    const docTop = top + curScrollTop;
    const docBottom = bottom + curScrollTop;
    const next = marqueeStart.additive ? new Set(marqueeStart.base) : new Set<string>();
    for (const r of marqueeStart.itemRects) {
      if (r.right >= left && r.left <= right && r.bottom >= docTop && r.top <= docBottom) {
        next.add(r.path);
      }
    }
    selected = next;
  }

  let marqueeRafId: number | null = null;
  function cancelMarqueeRaf() {
    if (marqueeRafId !== null) {
      cancelAnimationFrame(marqueeRafId);
      marqueeRafId = null;
    }
  }

  function onWindowPointerMove(e: PointerEvent) {
    if (e.pointerType === 'mouse' && lastPointerType !== 'mouse') {
      lastPointerType = 'mouse';
    }
    if (!marqueeStart) return;
    marqueeStart.lastClientX = e.clientX;
    marqueeStart.lastClientY = e.clientY;
    if (marqueeRafId === null) {
      marqueeRafId = requestAnimationFrame(() => {
        marqueeRafId = null;
        if (!marqueeStart) return;
        updateMarqueeSelection(marqueeStart.lastClientX, marqueeStart.lastClientY);
        if (marqueeBox) {
          dndScroller.updatePointer(marqueeStart.lastClientX, marqueeStart.lastClientY);
        }
      });
    }
  }

  function finishMarqueeSelection() {
    cancelMarqueeRaf();
    dndScroller.stop();
    if (!marqueeStart) return;
    const hadBox = marqueeBox !== null;
    marqueeStart = null;
    marqueeBox = null;
    if (hadBox) {
      suppressNextClick = true;
      ignoreWindowClickUntil = Date.now() + 250;
      setTimeout(() => {
        suppressNextClick = false;
      }, 250);
      if (selected.size === 0) {
        selectMode = false;
      }
    }
  }

  function onWindowPointerUp() {
    if (internalDragging || dragVisual.active) {
      resetDragState();
    }
    finishMarqueeSelection();
  }

  function resolveMountForPath(path: string, explicitMount?: string): string {
    if (explicitMount) return explicitMount;
    if (searchHits !== null) {
      const hit = entryByPath.get(path);
      if (hit?.mount) return hit.mount;
    }
    return appStore.currentMount;
  }

  function stageClipboard(mode: 'copy' | 'move', paths: string[], explicitMount?: string) {
    const mount = paths.length > 0 ? resolveMountForPath(paths[0], explicitMount) : (explicitMount || appStore.currentMount);
    clipboard = { mode, mount, paths };
    exitSelectMode();
    closePopovers();
  }

  function parentDirOf(p: string): string {
    const idx = p.lastIndexOf('/');
    return idx >= 0 ? p.slice(0, idx) : '';
  }

  async function executeTransfer(
    mode: 'move' | 'copy',
    srcMount: string,
    dstMount: string,
    items: TransferItem[],
    conflict: ConflictAction,
    clearClipboard: boolean,
  ) {
    let resTaskId: string | undefined;
    let resMode: string | undefined;
    if (items.length > 1) {
      const batchRes = await api<{ task_id?: string; mode?: string }>('/fs/transfer-batch', {
        method: 'POST',
        body: JSON.stringify({
          mode,
          src_mount: srcMount,
          dst_mount: dstMount,
          items: items.map((it) => ({ src_path: it.src_path, dst_path: it.dst_path })),
          conflict,
        }),
      });
      resTaskId = batchRes?.task_id;
      resMode = batchRes?.mode;
    } else if (items.length === 1) {
      const ep = mode === 'copy' ? '/fs/copy' : '/fs/move';
      const item = items[0];
      const singleRes = await api<{ task_id?: string; mode?: string }>(ep, {
        method: 'POST',
        body: JSON.stringify({
          src_mount: srcMount,
          src_path: item.src_path,
          dst_mount: dstMount,
          dst_path: item.dst_path,
          conflict,
        }),
      });
      resTaskId = singleRes?.task_id;
      resMode = singleRes?.mode;
    }
    if (mode === 'move') {
      const movedSrcs = new Set(items.map((it) => it.src_path));
      if (srcMount === appStore.currentMount) {
        appStore.entries = appStore.entries.filter((e) => !movedSrcs.has(e.path));
      }
      evictThumbCache(srcMount, items.map((it) => it.src_path));
    }
    if (conflict === 'overwrite') {
      evictThumbCache(dstMount, items.map((it) => it.dst_path));
    }
    if (clearClipboard) clipboard = null;
    exitSelectMode();
    if (resTaskId) {
      taskStore.trackSessionTask(resTaskId);
      void Promise.allSettled([refreshCurrent(), taskStore.sync(), refreshDiskUsage()]);
    } else {
      if (resMode !== 'skipped' && resMode !== 'noop') {
        showNotice(appStore.t(mode === 'copy' ? 'fs.copied' : 'fs.moved'));
      }
      void Promise.allSettled([refreshCurrent(), refreshDiskUsage()]);
    }
  }

  async function requestTransferWithConflictCheck(
    mode: 'move' | 'copy',
    srcMount: string,
    dstMount: string,
    targetDir: string,
    paths: string[],
    clearClipboard: boolean,
  ) {
    if (isReadonly || paths.length === 0) return;
    const items: TransferItem[] = [];
    for (const src_path of paths) {
      const name = src_path.split('/').pop();
      if (!name) continue;
      if (mode === 'move' && srcMount === dstMount) {
        if (parentDirOf(src_path) === targetDir) continue;
        if (targetDir === src_path || targetDir.startsWith(`${src_path}/`)) {
          showNotice(appStore.t('fs.moveSelfErr'), 'err');
          return;
        }
      }
      const dst_path = targetDir ? `${targetDir}/${name}` : name;
      items.push({ src_path, dst_path, name });
    }
    if (items.length === 0) return;

    try {
      let targetEntries: FileEntry[];
      if (
        dstMount === appStore.currentMount &&
        targetDir === appStore.currentPath &&
        searchHits === null &&
        (!canAccessHidden || effectiveShowHidden)
      ) {
        targetEntries = appStore.entries;
      } else {
        const hiddenQs = canAccessHidden ? '&show_hidden=true' : '';
        targetEntries = await api<FileEntry[]>(
          `/fs/list?mount=${encodeURIComponent(dstMount)}&path=${encodeURIComponent(targetDir)}${hiddenQs}`,
        );
      }
      const existingNames = new Set(targetEntries.map((e) => e.name));
      const conflicts = items.filter((it) => existingNames.has(it.name)).map((it) => it.name);
      if (conflicts.length > 0) {
        appStore.pushNavLayer('fs-conflict');
        conflictModal = {
          mode,
          srcMount,
          dstMount,
          targetDir,
          items,
          conflicts,
          clearClipboard,
          busy: false,
        };
        return;
      }
      await executeTransfer(mode, srcMount, dstMount, items, 'overwrite', clearClipboard);
    } catch (err: unknown) {
      showNotice(appStore.err(err), 'err');
    }
  }

  async function resolveConflictModal(action: ConflictAction) {
    if (!conflictModal || conflictModal.busy) return;
    const snap = conflictModal;
    conflictModal = { ...snap, busy: true };
    try {
      await executeTransfer(snap.mode, snap.srcMount, snap.dstMount, snap.items, action, snap.clearClipboard);
      conflictModal = null;
    } catch (err: unknown) {
      if (conflictModal) conflictModal = { ...conflictModal, busy: false };
      showNotice(appStore.err(err), 'err');
    }
  }

  let transferBusy = $state(false);

  async function pasteHere() {
    if (!clipboard || transferBusy) return;
    transferBusy = true;
    try {
      await requestTransferWithConflictCheck(
        clipboard.mode,
        clipboard.mount,
        appStore.currentMount,
        appStore.currentPath,
        clipboard.paths,
        true,
      );
    } finally {
      transferBusy = false;
    }
  }

  function askDelete(paths: string[], explicitMount?: string) {
    closePopovers();
    appStore.pushNavLayer('fs-delete');
    deleteModal = { mount: explicitMount, paths, busy: false };
  }

  async function confirmDelete() {
    if (!deleteModal) return;
    deleteModal.busy = true;
    try {
      const paths = [...deleteModal.paths];
      const byMount = new Map<string, string[]>();
      for (const p of paths) {
        const m = resolveMountForPath(p, deleteModal.mount);
        const list = byMount.get(m) ?? [];
        list.push(p);
        byMount.set(m, list);
      }
      const taskIds: string[] = [];
      for (const [m, group] of byMount) {
        const delRes = await api<{ ok: boolean; task_id?: string }>('/fs/delete-batch', {
          method: 'POST',
          body: JSON.stringify({ mount: m, paths: group }),
        });
        if (delRes?.task_id) taskIds.push(delRes.task_id);
        if (m === appStore.currentMount) {
          const delSet = new Set(group);
          appStore.entries = appStore.entries.filter((e) => !delSet.has(e.path));
        }
        evictThumbCache(m, group);
      }
      deleteModal = null;
      exitSelectMode();
      if (taskIds.length > 0) {
        for (const tid of taskIds) taskStore.trackSessionTask(tid);
        void Promise.allSettled([refreshCurrent(), taskStore.sync(), refreshDiskUsage()]);
      } else {
        showNotice(appStore.t('fs.deleted'));
        void Promise.allSettled([refreshCurrent(), refreshDiskUsage()]);
      }
    } catch (err: unknown) {
      showNotice(appStore.err(err), 'err');
      if (deleteModal) deleteModal.busy = false;
    }
  }

  function batchCompress(paths: string[], explicitMount?: string) {
    closePopovers();
    appStore.pushNavLayer('fs-compress');
    const mount = paths.length > 0 ? resolveMountForPath(paths[0], explicitMount) : (explicitMount || appStore.currentMount);
    const baseName = paths.length === 1 ? (paths[0].split('/').pop() || 'archive') : 'archive';
    const singleEntry = paths.length === 1 ? entryByPath.get(paths[0]) : null;
    const singleFile = Boolean(singleEntry && !singleEntry.is_dir);
    compressModal = {
      mount,
      paths,
      name: `${baseName}.zip`,
      format: 'zip',
      level: 'fast',
      password: '',
      singleFile,
      busy: false,
    };
  }

  async function submitCompressModal(e: Event) {
    e.preventDefault();
    if (!compressModal || compressModal.busy) return;
    let outName = compressModal.name.trim();
    if (!outName) return;
    const extWanted = `.${compressModal.format}`;
    if (!outName.toLowerCase().endsWith(extWanted)) {
      outName = outName.replace(ARCHIVE_STRIP_RE, '') + extWanted;
    }
    compressModal = { ...compressModal, busy: true };
    try {
      const { mount, paths, format, level, password } = compressModal;
      const outDir = searchHits !== null ? parentDirOf(paths[0] || '') : appStore.currentPath;
      const output_path = outDir ? `${outDir}/${outName}` : outName;
      const canEncrypt = format === 'zip' || format === '7z';
      const res = await api<{ task_id: string }>('/fs/archive/compress', {
        method: 'POST',
        body: JSON.stringify({
          mount,
          sources: paths,
          output_path,
          format,
          level,
          password: canEncrypt ? (password || null) : null,
        }),
      });
      compressModal = null;
      exitSelectMode();
      if (res?.task_id) taskStore.trackSessionTask(res.task_id);
      const list = await taskStore.sync();
      const job = list.find((j) => j.id === res.task_id);
      if (job && job.status === 'done') {
        await refreshCurrent();
        refreshDiskUsage();
      }
    } catch (err: unknown) {
      if (compressModal) compressModal = { ...compressModal, busy: false };
      showNotice(appStore.err(err), 'err');
    }
  }

  // 每次挂载生成的纯内存拖拽会话令牌：页面刷新后旧令牌自动失效，绝不触发意外移动
  const dragSessionId = `${Date.now().toString(36)}_${Math.random().toString(36).slice(2, 10)}`;
  let internalDragging = false;
  let internalDropHandled = false;
  let dragOutPaths: string[] = [];
  let dragPayload = $state<{ sessionId: string; mount: string; paths: string[] } | null>(null);
  let dropHoverTarget = $state<string | null>(null);
  let dropHoverLabel = $state<string | null>(null);
  let dragVisual = $state<{
    active: boolean;
    x: number;
    y: number;
    primaryName: string;
    primaryIsDir: boolean;
    primaryMime: string;
    count: number;
  }>({ active: false, x: 0, y: 0, primaryName: '', primaryIsDir: false, primaryMime: '', count: 1 });
  let transparentDragImg: HTMLCanvasElement | null = null;

  function getTransparentDragImage(): HTMLCanvasElement | null {
    if (typeof document === 'undefined') return null;
    if (!transparentDragImg) {
      const c = document.createElement('canvas');
      c.width = 1;
      c.height = 1;
      transparentDragImg = c;
    }
    return transparentDragImg;
  }

  const hasBlockingOverlayForDrag = $derived(
    appStore.activeTab !== 'files' ||
      Boolean(
        playingPath ||
          archivePath ||
          appStore.activeImage ||
          appStore.activeDocument ||
          inputModal ||
          deleteModal ||
          shareModal ||
          propsModal ||
          compressModal ||
          conflictModal,
      ),
  );

  function resetDragState() {
    dndScroller.stop();
    dragOutPaths = [];
    dragPayload = null;
    dropHoverTarget = null;
    dropHoverLabel = null;
    internalDragging = false;
    internalDropHandled = false;
    if (dragVisual.active || dragVisual.primaryName || dragVisual.x !== 0 || dragVisual.y !== 0) {
      dragVisual = {
        active: false,
        x: 0,
        y: 0,
        primaryName: '',
        primaryIsDir: false,
        primaryMime: '',
        count: 1,
      };
    }
  }

  $effect(() => {
    if ((hasBlockingOverlayForDrag || !allowHtml5Drag) && (internalDragging || dragVisual.active)) {
      resetDragState();
    }
  });

  function onEntryDragStart(e: DragEvent, entry: FileEntry) {
    if (!e.dataTransfer || inlineRename || !allowHtml5Drag || hasBlockingOverlayForDrag) {
      e.preventDefault();
      resetDragState();
      return;
    }
    internalDragging = true;
    internalDropHandled = false;
    marqueeStart = null;
    marqueeBox = null;
    const dragPaths = selected.has(entry.path) && visibleSelectedPaths.length > 0 ? visibleSelectedPaths : [entry.path];
    dragOutPaths = dragPaths;
    dragPayload = isReadonly
      ? null
      : {
          sessionId: dragSessionId,
          mount: (entry as any).mount || appStore.currentMount,
          paths: dragPaths,
        };
    dragVisual = {
      active: true,
      x: e.clientX,
      y: e.clientY,
      primaryName: entry.name,
      primaryIsDir: entry.is_dir,
      primaryMime: entry.mime,
      count: dragPaths.length,
    };
    e.dataTransfer.effectAllowed = isReadonly ? 'copy' : 'copyMove';
    try {
      e.dataTransfer.setData('application/x-korafs-drag', JSON.stringify({ sessionId: dragSessionId, count: dragPaths.length }));
      // 不设置 DownloadURL，避免 Edge 在 HTTP 下拦截报“无法下载，已阻止”；改为拖出窗口松手即触发下载
      e.dataTransfer.setData('text/plain', dragPaths.length > 1 ? appStore.t('fs.dragItems', { name: entry.name, n: dragPaths.length }) : entry.name);
      const blank = getTransparentDragImage();
      if (blank) {
        e.dataTransfer.setDragImage(blank, 0, 0);
      }
    } catch {}
  }

  function onWindowDragOver(e: DragEvent) {
    if (internalDragging) {
      if (e.clientX > 0 || e.clientY > 0) {
        dragVisual.x = e.clientX;
        dragVisual.y = e.clientY;
        dndScroller.updatePointer(e.clientX, e.clientY);
      }
    } else if (isDraggingOver) {
      dndScroller.updatePointer(e.clientX, e.clientY);
    }
  }

  function onEntryDragEnd(e: DragEvent) {
    const outPaths = dragOutPaths;
    const handledInternally = internalDropHandled;
    resetDragState();
    if (outPaths.length === 0 || handledInternally) return;
    if (e.clientX === 0 && e.clientY === 0) return;
    const droppedOutside =
      e.clientX < 0 ||
      e.clientY < 0 ||
      e.clientX >= window.innerWidth ||
      e.clientY >= window.innerHeight;
    if (droppedOutside) {
      void downloadBrowserFiles(outPaths);
    }
  }

  function canDropIntoDir(targetDir: string): boolean {
    if (isReadonly || !dragPayload || dragPayload.sessionId !== dragSessionId) return false;
    if (dragPayload.mount !== appStore.currentMount) return false;
    let movable = false;
    for (const p of dragPayload.paths) {
      if (targetDir === p || targetDir.startsWith(`${p}/`)) return false;
      if (parentDirOf(p) !== targetDir) movable = true;
    }
    return movable;
  }

  function onDirDragOver(e: DragEvent, targetDir: string, hoverKey: string, label?: string) {
    if (!canDropIntoDir(targetDir)) return;
    e.preventDefault();
    e.stopPropagation();
    if (e.dataTransfer) e.dataTransfer.dropEffect = 'move';
    dropHoverTarget = hoverKey;
    dropHoverLabel = label || (targetDir ? targetDir.split('/').pop() || targetDir : appStore.t('fs.allFiles'));
    if (e.clientX > 0 || e.clientY > 0) {
      dragVisual.x = e.clientX;
      dragVisual.y = e.clientY;
      dndScroller.updatePointer(e.clientX, e.clientY);
    }
  }

  function onDirDragLeave(e: DragEvent, hoverKey: string) {
    if (dropHoverTarget !== hoverKey) return;
    const cur = e.currentTarget as HTMLElement | null;
    const rel = e.relatedTarget as Node | null;
    if (cur && rel && cur.contains(rel)) return;
    dropHoverTarget = null;
    dropHoverLabel = null;
  }

  function onDirDrop(e: DragEvent, targetDir: string) {
    dndScroller.stop();
    if (!canDropIntoDir(targetDir) || !dragPayload) return;
    e.preventDefault();
    e.stopPropagation();
    const snap = dragPayload;
    resetDragState();
    internalDropHandled = true;
    void requestTransferWithConflictCheck('move', snap.mount, appStore.currentMount, targetDir, snap.paths, false);
  }

  async function downloadBrowserFiles(paths: string[]) {
    closePopovers();
    if (paths.length === 0) return;
    exitSelectMode();
    for (let idx = 0; idx < paths.length; idx++) {
      const p = paths[idx];
      const hit = entryByPath.get(p);
      const m = hit?.mount || appStore.currentMount;
      const baseName = p.split('/').pop() || 'download';
      const fname = hit?.is_dir ? `${baseName}.zip` : baseName;
      try {
        const res = await api<{ ticket: string; url: string }>('/fs/direct-ticket', {
          method: 'POST',
          body: JSON.stringify({ mount: m, path: p }),
        });
        const trigger = () => {
          const a = document.createElement('a');
          a.href = res.url;
          a.download = fname;
          a.rel = 'noopener';
          document.body.appendChild(a);
          a.click();
          a.remove();
        };
        if (idx === 0) trigger();
        else setTimeout(trigger, idx * 240);
      } catch (err: unknown) {
        showNotice(appStore.err(err), 'err');
      }
    }
  }

  const fmtShareExpiry = (expiresAt: number) => {
    if (!expiresAt || expiresAt <= 0) return appStore.t('share.permanentTag');
    return appStore.t('share.expiresAt', { time: formatDateTimeMinute(expiresAt) });
  };

  function triggerShareDownload(urls: string[]) {
    urls.forEach((url, idx) => {
      const trigger = () => {
        const a = document.createElement('a');
        a.href = url;
        a.rel = 'noopener';
        a.style.display = 'none';
        document.body.appendChild(a);
        a.click();
        a.remove();
      };
      if (idx === 0) trigger();
      else setTimeout(trigger, idx * 240);
    });
  }

  async function copyShareLink(text: string, key: string) {
    const ok = await copyText(text);
    showNotice(ok ? appStore.t('fs.shareLinkCopied') : appStore.t('common.copyFailed'), ok ? 'info' : 'err');
    if (ok && shareModal) {
      shareModal.copiedKey = key;
      if (shareCopiedTimer) clearTimeout(shareCopiedTimer);
      shareCopiedTimer = setTimeout(() => {
        if (shareModal && shareModal.copiedKey === key) shareModal.copiedKey = null;
      }, 1800);
    }
  }

  async function refreshShareModalLinks() {
    if (!shareModal) return;
    const reqId = ++shareReqSeq;
    const prevTokens = shareModal.results.map((r) => r.token).filter(Boolean);
    shareModal.loading = true;
    shareModal.copiedKey = null;
    const ttlDays =
      shareModal.ttlPreset === -1
        ? Math.max(1, Math.min(3650, Math.round(Number(shareModal.customDays) || 7)))
        : shareModal.ttlPreset;
    const ttlHours = ttlDays > 0 ? ttlDays * 24 : 0;
    const items = shareModal.items;
    const results: Array<{ token: string; name: string; isDir: boolean; mime: string; size: number; url: string; expiresAt: number }> = [];

    // 按挂载点分组：同挂载点多文件/文件夹自动合并为单个流式 ZIP 压缩包分享链接
    const groups = new Map<string, typeof items>();
    for (const item of items) {
      const list = groups.get(item.mount) ?? [];
      list.push(item);
      groups.set(item.mount, list);
    }

    for (const [mount, group] of groups) {
      const payload =
        group.length >= 2
          ? { mount, paths: group.map((g) => g.path), ttl_hours: ttlHours }
          : { mount, path: group[0].path, ttl_hours: ttlHours };
      const res = await api<RichShareResult>('/shares', {
        method: 'POST',
        body: JSON.stringify(payload),
      }).catch(() => null);
      if (reqId !== shareReqSeq || !shareModal) {
        if (res?.token) {
          void api(`/shares/${encodeURIComponent(res.token)}`, { method: 'DELETE' }).catch(() => {});
        }
        for (const r of results) {
          if (r.token) void api(`/shares/${encodeURIComponent(r.token)}`, { method: 'DELETE' }).catch(() => {});
        }
        return;
      }
      if (res) {
        const isMulti = group.length >= 2;
        results.push({
          token: res.token || '',
          name: res.filename || (isMulti ? `${group[0].name}.zip` : group[0].name),
          isDir: isMulti ? true : Boolean(res.is_dir ?? group[0].isDir),
          mime: isMulti ? 'application/zip' : group[0].mime,
          size: isMulti ? group.reduce((sum, g) => sum + (g.size || 0), 0) : group[0].size,
          url: res.direct_url,
          expiresAt: res.expires_at ?? 0,
        });
      }
    }
    if (reqId !== shareReqSeq || !shareModal) {
      for (const r of results) {
        if (r.token) void api(`/shares/${encodeURIComponent(r.token)}`, { method: 'DELETE' }).catch(() => {});
      }
      return;
    }
    shareModal.loading = false;
    if (results.length === 0) {
      shareModal = null;
      showNotice(appStore.t('fs.shareFail'), 'err');
      return;
    }
    shareModal.results = results;
    if (prevTokens.length > 0) {
      const newTokens = new Set(results.map((r) => r.token));
      for (const oldTok of prevTokens) {
        if (oldTok && !newTokens.has(oldTok)) {
          void api(`/shares/${encodeURIComponent(oldTok)}`, { method: 'DELETE' }).catch(() => {});
        }
      }
    }
  }

  async function batchShare(paths: string[]) {
    closePopovers();
    if (paths.length === 0) {
      showNotice(appStore.t('fs.shareSelectFirst'), 'err');
      return;
    }
    const items = paths.map((p) => {
      const hit = entryByPath.get(p);
      const fallbackName = p.split('/').filter(Boolean).pop() || p;
      return {
        mount: hit?.mount || appStore.currentMount,
        path: p,
        name: hit?.name || fallbackName,
        isDir: Boolean(hit?.is_dir),
        mime: hit?.mime || '',
        size: hit?.size || 0,
      };
    });
    exitSelectMode();
    appStore.pushNavLayer('fs-share');
    shareModal = {
      items,
      ttlPreset: 7,
      customDays: 14,
      loading: true,
      results: [],
      copiedKey: null,
    };
    await refreshShareModalLinks();
  }

  function createFile() {
    closePopovers();
    appStore.pushNavLayer('fs-input');
    inputModal = {
      title: appStore.t('fs.newFile'),
      placeholder: appStore.t('fs.newFilePlaceholder'),
      value: '',
      confirmText: appStore.t('common.create'),
      onConfirm: async (val) => {
        const name = val.trim();
        if (!name) return;
        const path = appStore.currentPath ? `${appStore.currentPath}/${name}` : name;
        await api('/fs/text', { method: 'PUT', body: JSON.stringify({ mount: appStore.currentMount, path, content: '' }) });
        await refreshCurrent();
        showNotice(appStore.t('fs.createdNotice', { name }));
      },
    };
  }

  function createFolder() {
    closePopovers();
    appStore.pushNavLayer('fs-input');
    inputModal = {
      title: appStore.t('fs.newFolder'),
      placeholder: appStore.t('fs.newFolderPlaceholder'),
      value: '',
      confirmText: appStore.t('common.create'),
      onConfirm: async (val) => {
        const name = val.trim();
        if (!name) return;
        const path = appStore.currentPath ? `${appStore.currentPath}/${name}` : name;
        await api('/fs/mkdir', { method: 'POST', body: JSON.stringify({ mount: appStore.currentMount, path }) });
        await refreshCurrent();
      },
    };
  }

  /**
   * 原地重命名默认选区计算（对齐 Cloudreve useInlineRename 边界规则）：
   * 1) 文件夹（即使含点如 v1.1.1）全选；
   * 2) 隐藏文件（以 `.` 开头，如 .env / .gitignore / .env.local）全选；
   * 3) 普通文件仅选中最后一个 `.` 之前的主文件名（不选后缀）。
   */
  function getRenameSelectionRange(name: string, isDir: boolean): [number, number] {
    if (isDir || name.startsWith('.')) return [0, name.length];
    const dot = name.lastIndexOf('.');
    if (dot > 0 && dot < name.length - 1) return [0, dot];
    return [0, name.length];
  }

  function applyRenameSelection(node: HTMLInputElement, isDir: boolean) {
    const [start, end] = getRenameSelectionRange(node.value, isDir);
    node.setSelectionRange(start, end);
  }

  function focusRenameInput(node: HTMLInputElement, isDir: boolean) {
    requestAnimationFrame(() => {
      node.focus();
      node.scrollIntoView({ block: 'nearest' });
      applyRenameSelection(node, isDir);
    });
  }

  function renamePath(oldPath: string, explicitMount?: string) {
    closePopovers();
    const targetMount = resolveMountForPath(oldPath, explicitMount);
    const oldName = oldPath.split('/').pop() || '';
    const hit = entryByPath.get(oldPath);
    if (hit) {
      inlineRenameComposing = false;
      inlineRename = {
        path: oldPath,
        mount: targetMount,
        oldName,
        isDir: hit.is_dir,
        value: oldName,
        busy: false,
      };
      return;
    }
    appStore.pushNavLayer('fs-input');
    inputModal = {
      title: appStore.t('common.rename'),
      placeholder: appStore.t('fs.renamePlaceholder'),
      value: oldName,
      confirmText: appStore.t('common.confirm'),
      onConfirm: async (val) => {
        const newName = val.trim();
        if (!newName || newName === oldName) return;
        const dir = oldPath.includes('/') ? oldPath.slice(0, oldPath.lastIndexOf('/')) : '';
        const to = dir ? `${dir}/${newName}` : newName;
        await api('/fs/rename', { method: 'POST', body: JSON.stringify({ mount: targetMount, from: oldPath, to }) });
        evictThumbCache(targetMount, [oldPath, to]);
        exitSelectMode();
        await refreshCurrent();
      },
    };
  }

  function cancelInlineRename() {
    inlineRenameComposing = false;
    inlineRename = null;
  }

  async function commitInlineRename() {
    const cur = inlineRename;
    if (!cur || cur.busy || inlineRenameComposing) return;
    const newName = cur.value.trim();
    if (!newName || newName === cur.oldName) {
      inlineRename = null;
      return;
    }
    if (newName === '.' || newName === '..' || /[/\\\0]/.test(newName)) {
      showNotice(appStore.t('fs.inlineRenameInvalid'), 'err');
      requestAnimationFrame(() => inlineRenameInputEl?.focus());
      return;
    }
    inlineRename = { ...cur, busy: true };
    const dir = cur.path.includes('/') ? cur.path.slice(0, cur.path.lastIndexOf('/')) : '';
    const to = dir ? `${dir}/${newName}` : newName;
    try {
      await api('/fs/rename', { method: 'POST', body: JSON.stringify({ mount: cur.mount, from: cur.path, to }) });
      evictThumbCache(cur.mount, [cur.path, to]);
      if (selected.has(cur.path)) {
        const next = new Set(selected);
        next.delete(cur.path);
        next.add(to);
        selected = next;
      }
      if (inlineRename?.path === cur.path) inlineRename = null;
      await refreshCurrent(true);
    } catch (err: unknown) {
      showNotice(appStore.err(err) || appStore.t('common.actionFailed'), 'err');
      if (inlineRename?.path === cur.path) {
        inlineRename = { ...inlineRename, busy: false };
        requestAnimationFrame(() => {
          if (inlineRenameInputEl) {
            inlineRenameInputEl.focus();
            applyRenameSelection(inlineRenameInputEl, cur.isDir);
          }
        });
      }
    }
  }

  function inferClipboardExt(mime: string): string {
    const low = (mime || '').toLowerCase().split(';')[0].trim();
    const map: Record<string, string> = {
      'image/png': 'png',
      'image/jpeg': 'jpg',
      'image/webp': 'webp',
      'image/gif': 'gif',
      'image/avif': 'avif',
      'image/bmp': 'bmp',
      'image/svg+xml': 'svg',
      'text/plain': 'txt',
      'text/markdown': 'md',
      'application/pdf': 'pdf',
      'application/json': 'json',
      'video/mp4': 'mp4',
      'audio/mpeg': 'mp3',
    };
    return map[low] || 'bin';
  }

  function buildClipboardUploadItems(files: File[]): Array<{ file: File; relPath: string }> {
    const now = new Date();
    const stamp = `${now.getFullYear()}${String(now.getMonth() + 1).padStart(2, '0')}${String(now.getDate()).padStart(2, '0')}_${String(now.getHours()).padStart(2, '0')}${String(now.getMinutes()).padStart(2, '0')}${String(now.getSeconds()).padStart(2, '0')}`;
    const usedNames = new Set<string>();
    const items: Array<{ file: File; relPath: string }> = [];

    for (let i = 0; i < files.length; i++) {
      const f = files[i];
      const rawName = (f.name || '').trim();
      const genericScreenshot =
        !rawName ||
        /^(image|blob|paste|pasted|screenshot)(\.[a-z0-9]{1,5})?$/i.test(rawName);
      let finalName = rawName;
      if (genericScreenshot) {
        const ext = (rawName.includes('.') ? rawName.split('.').pop() : '') || inferClipboardExt(f.type);
        const suffix = files.length > 1 ? `_${i + 1}` : '';
        finalName = `clipboard_${stamp}${suffix}.${ext}`;
      }
      if (usedNames.has(finalName)) {
        const dot = finalName.lastIndexOf('.');
        const stem = dot > 0 ? finalName.slice(0, dot) : finalName;
        const ext = dot > 0 ? finalName.slice(dot) : '';
        let n = 2;
        while (usedNames.has(`${stem}_${n}${ext}`)) n += 1;
        finalName = `${stem}_${n}${ext}`;
      }
      usedNames.add(finalName);
      const namedFile = finalName === f.name ? f : new File([f], finalName, { type: f.type, lastModified: f.lastModified || Date.now() });
      items.push({ file: namedFile, relPath: finalName });
    }
    return items;
  }

  /**
   * 剪贴板上传与站内粘贴协同处理器：
   * 优先识别系统剪贴板中的外部文件/截图直接发起上传；若无外部文件，则回退执行站内文件复制/移动粘贴，互不冲突。
   */
  function onWindowPaste(e: ClipboardEvent) {
    if (
      appStore.activeTab !== 'files' ||
      appStore.activeImage ||
      appStore.welcomeNoticeOpen ||
      uploadStore.conflictJob ||
      playingPath ||
      archivePath ||
      inlineRename
    ) {
      return;
    }
    if (hasModalOverlay()) return;
    if (isEditableTarget(e.target) || isEditableTarget(document.activeElement)) return;

    const cd = e.clipboardData;
    const pastedFiles: File[] = [];
    if (cd?.files && cd.files.length > 0) {
      for (const f of Array.from(cd.files)) pastedFiles.push(f);
    } else if (cd?.items && cd.items.length > 0) {
      for (const item of Array.from(cd.items)) {
        if (item.kind === 'file') {
          const f = item.getAsFile();
          if (f) pastedFiles.push(f);
        }
      }
    }

    if (pastedFiles.length > 0) {
      e.preventDefault();
      if (isReadonly) {
        showNotice(appStore.t('fs.clipboardReadonly'), 'err');
        return;
      }
      const items = buildClipboardUploadItems(pastedFiles);
      if (items.length === 0) return;
      showNotice(appStore.t('fs.clipboardUploadStart', { n: items.length }));
      void uploadStore.enqueue(appStore.currentMount, appStore.currentPath, items);
      return;
    }

    if (!isReadonly && clipboard) {
      e.preventDefault();
      pasteHere();
    }
  }

  async function onUpload(e: Event) {
    const input = e.currentTarget as HTMLInputElement;
    const files = Array.from(input.files || []);
    const items = files.map((file) => ({
      file,
      relPath: (file as any).webkitRelativePath || file.name,
    }));
    input.value = '';
    if (items.length === 0) return;
    await uploadStore.enqueue(appStore.currentMount, appStore.currentPath, items);
  }

  function hasModalOverlay(): boolean {
    return Boolean(inputModal || deleteModal || shareModal || propsModal || compressModal || conflictModal);
  }

  function hasBlockingOverlay(): boolean {
    return Boolean(playingPath || archivePath || appStore.activeImage || hasModalOverlay());
  }

  function onDragEnter(e: DragEvent) {
    if (internalDragging || isReadonly || hasBlockingOverlay() || !e.dataTransfer?.types?.includes('Files')) return;
    e.preventDefault();
    dragDepth += 1;
  }

  function onDragOver(e: DragEvent) {
    if (internalDragging || isReadonly || hasBlockingOverlay() || !e.dataTransfer?.types?.includes('Files')) return;
    e.preventDefault();
    e.dataTransfer.dropEffect = 'copy';
    dndScroller.updatePointer(e.clientX, e.clientY);
  }

  function onDragLeave(e: DragEvent) {
    if (internalDragging || isReadonly) return;
    e.preventDefault();
    dragDepth = Math.max(0, dragDepth - 1);
    if (dragDepth === 0) dndScroller.stop();
  }

  async function onDropFiles(e: DragEvent) {
    dragDepth = 0;
    if (internalDragging) {
      resetDragState();
      return;
    }
    dndScroller.stop();
    if (isReadonly || !e.dataTransfer) return;
    e.preventDefault();
    const mount = appStore.currentMount;
    const baseDir = appStore.currentPath;
    let firstBatch = true;
    await extractDroppedItems(e.dataTransfer, (batch) => {
      const reset = firstBatch;
      firstBatch = false;
      void uploadStore.enqueue(mount, baseDir, batch, reset);
    });
  }

  const fmtSize = formatBytes;

  const fmtTime = (sec: number) => {
    if (!sec) return '';
    const d = new Date(sec * 1000);
    const mm = String(d.getMonth() + 1).padStart(2, '0');
    const dd = String(d.getDate()).padStart(2, '0');
    const hh = String(d.getHours()).padStart(2, '0');
    const mi = String(d.getMinutes()).padStart(2, '0');
    return `${mm}-${dd} ${hh}:${mi}`;
  };

  async function submitInputModal(e: Event) {
    e.preventDefault();
    if (!inputModal || inputModal.busy) return;
    const modal = inputModal;
    inputModal = { ...modal, busy: true };
    try {
      await modal.onConfirm(modal.value);
      if (inputModal?.onConfirm === modal.onConfirm) {
        inputModal = null;
      }
    } catch (err: unknown) {
      if (inputModal?.onConfirm === modal.onConfirm) {
        inputModal = { ...inputModal, busy: false };
      }
      showNotice(appStore.err(err) || appStore.t('common.actionFailed'), 'err');
    }
  }

  let unsubUploadComplete: (() => void) | null = null;
  let unsubTaskComplete: (() => void) | null = null;

  function closePlayer() {
    playingPath = null;
    playingPlaylist = [];
    if (pendingFsRefreshWhilePlaying) {
      pendingFsRefreshWhilePlaying = false;
      void refreshCurrent(true);
    }
  }

  const fileBackHandler = () => {
    if (inlineRename && !inlineRename.busy) { cancelInlineRename(); return true; }
    if (ctxMenu || appStore.activePopover !== 'none') { closePopovers(); return true; }
    if (playingPath) { closePlayer(); return true; }
    if (archivePath) { archivePath = null; return true; }
    if (propsModal) { propsModal = null; return true; }
    if (shareModal) { shareModal = null; return true; }
    if (deleteModal && !deleteModal.busy) { deleteModal = null; return true; }
    if (conflictModal && !conflictModal.busy) { conflictModal = null; return true; }
    if (compressModal) { compressModal = null; return true; }
    if (inputModal && !inputModal.busy) { inputModal = null; return true; }
    if (selectMode || selected.size > 0) { exitSelectMode(); return true; }
    if (searchText || searchHits !== null) { closeSearch(); return true; }
    if (appStore.currentPath) { goUp(); return true; }
    return false;
  };

  function registerFileBackHandler() {
    appStore.backHandler = fileBackHandler;
  }

  let fsEventSource: EventSource | null = null;
  let fsEventRefreshTimer: any = null;
  let fsEventReconnectTimer: any = null;
  let lastDiskSyncAt = 0;
  let fsDestroyed = false;

  function scheduleLiveFsRefresh() {
    if (fsDestroyed || appStore.activeTab !== 'files') return;
    if (playingPath || appStore.mediaPlaying) {
      pendingFsRefreshWhilePlaying = true;
      return;
    }
    if (typeof document !== 'undefined' && document.visibilityState === 'hidden') return;
    clearTimeout(fsEventRefreshTimer);
    if (navAnimTimer) {
      clearTimeout(navAnimTimer);
      navAnimTimer = null;
      navAnimActive = false;
    }
    navAnimPending = false;
    fsEventRefreshTimer = setTimeout(() => {
      if (fsDestroyed || appStore.activeTab !== 'files') return;
      void refreshCurrent(true);
      scheduleDiskUsageSync(1800);
    }, 220);
  }

  function handleFsEventPayload(raw: string) {
    const payload = (raw || '').trim();
    if (!payload) return;
    if (payload === '*') {
      appStore.invalidateDirCache();
      scheduleLiveFsRefresh();
      return;
    }
    const idx = payload.indexOf(':');
    const evMount = idx >= 0 ? payload.slice(0, idx) : payload;
    const evDir = idx >= 0 ? payload.slice(idx + 1).replace(/^\/+|\/+$/g, '') : '';
    if (evMount) {
      appStore.invalidateDirCache(evMount, evDir);
    }
    if (evMount !== appStore.currentMount) return;
    const curDir = (appStore.currentPath || '').replace(/^\/+|\/+$/g, '');
    // 当前目录本身、其直接父目录或子目录发生变更（子目录变动会影响当前目录中文件夹项数与大小）均触发静默刷新
    const related =
      evDir === curDir ||
      curDir === '' ||
      evDir === '' ||
      evDir.startsWith(curDir + '/') ||
      curDir.startsWith(evDir + '/');
    if (related) {
      scheduleLiveFsRefresh();
    }
  }

  let fsEventRetries = 0;
  let fsEventGen = 0;

  function connectFsEvents() {
    if (fsDestroyed || !appStore.user || typeof EventSource === 'undefined') return;
    const gen = ++fsEventGen;
    try { fsEventSource?.close(); } catch {}
    const es = new EventSource('/api/v1/fs/events', { withCredentials: true });
    fsEventSource = es;
    es.onopen = () => {
      if (gen !== fsEventGen || fsDestroyed) return;
      fsEventRetries = 0;
    };
    es.addEventListener('fs', (ev: MessageEvent) => {
      if (gen !== fsEventGen || fsDestroyed) return;
      fsEventRetries = 0;
      handleFsEventPayload(String(ev.data || ''));
    });
    es.onerror = () => {
      if (gen !== fsEventGen) return;
      try { es.close(); } catch {}
      if (fsEventSource === es) fsEventSource = null;
      if (fsDestroyed || !appStore.user) return;
      clearTimeout(fsEventReconnectTimer);
      void fetch('/api/v1/auth/me', { credentials: 'include', cache: 'no-store' })
        .then((res) => {
          if (gen !== fsEventGen || fsDestroyed) return;
          if (res.status === 401) {
            appStore.resetSession();
            return;
          }
          if (appStore.user) {
            const delay = Math.min(30_000, 3000 * 2 ** Math.min(fsEventRetries, 4));
            fsEventRetries += 1;
            fsEventReconnectTimer = setTimeout(() => connectFsEvents(), delay);
          }
        })
        .catch(() => {
          if (gen === fsEventGen && !fsDestroyed && appStore.user) {
            const delay = Math.min(30_000, 3000 * 2 ** Math.min(fsEventRetries, 4));
            fsEventRetries += 1;
            fsEventReconnectTimer = setTimeout(() => connectFsEvents(), delay);
          }
        });
    };
  }

  $effect(() => {
    if (!appStore.user) {
      clearTimeout(fsEventReconnectTimer);
      try { fsEventSource?.close(); } catch {}
      fsEventSource = null;
    }
  });

  function ensureFsEventsAlive() {
    if (fsDestroyed || !appStore.user || typeof EventSource === 'undefined') return;
    if (!fsEventSource || fsEventSource.readyState === EventSource.CLOSED) {
      fsEventRetries = 0;
      clearTimeout(fsEventReconnectTimer);
      connectFsEvents();
    }
  }

  function onDocVisibilityChange() {
    if (typeof document !== 'undefined' && document.visibilityState !== 'visible') {
      if (internalDragging || dragVisual.active) resetDragState();
      return;
    }
    ensureFsEventsAlive();
    if (typeof document !== 'undefined' && document.visibilityState === 'visible' && appStore.activeTab === 'files') {
      scheduleLiveFsRefresh();
    }
  }

  function onFsPageShow(e: PageTransitionEvent) {
    if (!e.persisted) return;
    ensureFsEventsAlive();
    if (appStore.activeTab === 'files') {
      scheduleLiveFsRefresh();
    }
  }

  let prevTabForLiveSync = appStore.activeTab;
  $effect(() => {
    const tab = appStore.activeTab;
    if (tab === 'files') {
      registerFileBackHandler();
      if (prevTabForLiveSync !== 'files') {
        scheduleLiveFsRefresh();
      }
    }
    prevTabForLiveSync = tab;
  });

  onMount(async () => {
    registerFileBackHandler();
    connectFsEvents();
    if (typeof document !== 'undefined') {
      document.addEventListener('visibilitychange', onDocVisibilityChange);
    }
    if (typeof window !== 'undefined') {
      window.addEventListener('pageshow', onFsPageShow);
    }
    diskPollTimer = setInterval(() => {
      if (fsDestroyed || appStore.activeTab !== 'files') return;
      if (playingPath || appStore.activeImage || appStore.activeDocument) return;
      if (typeof document !== 'undefined' && document.visibilityState !== 'visible') return;
      void refreshDiskUsage(true);
    }, 20000);

    unsubUploadComplete = uploadStore.onComplete(() => {
      refreshCurrent(true);
      refreshDiskUsage();
    });
    unsubTaskComplete = taskStore.onComplete(() => {
      refreshCurrent();
      refreshDiskUsage();
    });

    const initialMount = appStore.currentMount;
    const initialPath = appStore.currentPath || '';
    const mountsPromise = api<{ name: string; path?: string; readonly: boolean }[]>('/mounts').catch(() => [{ name: 'root', path: '', readonly: false }]);
    const dirPromise = loadDir(initialPath).catch(() => loadDir(''));
    void refreshDiskUsage();
    const taskPromise = !isReadonly ? taskStore.sync() : Promise.resolve([]);
    const [mounts] = await Promise.all([mountsPromise, dirPromise, taskPromise]);
    if (fsDestroyed) return;
    if (mounts.length && !mounts.some((m) => m.name === appStore.currentMount)) {
      appStore.currentMount = mounts[0].name;
      if (appStore.currentMount !== initialMount) {
        await loadDir(appStore.currentPath || '').catch(() => loadDir(''));
        void refreshDiskUsage();
      }
    }
  });

  onDestroy(() => {
    fsDestroyed = true;
    resetDragState();
    clearTimeout(fsEventRefreshTimer);
    clearTimeout(fsEventReconnectTimer);
    clearInterval(diskPollTimer);
    clearTimeout(diskSyncTrailingTimer);
    try { fsEventSource?.close(); } catch {}
    fsEventSource = null;
    if (typeof document !== 'undefined') {
      document.removeEventListener('visibilitychange', onDocVisibilityChange);
    }
    if (typeof window !== 'undefined') {
      window.removeEventListener('pageshow', onFsPageShow);
    }
    abortPendingThumbs();
    unsubUploadComplete?.();
    unsubTaskComplete?.();
    appStore.mediaPlaying = false;
    appStore.bottomBarActive = false;
    if (appStore.backHandler === fileBackHandler) appStore.backHandler = null;
    dndScroller.stop();
    clearTimeout(noticeTimer);
    clearTimeout(searchTimer);
    clearTimeout(longPressTimer);
    clearTimeout(navAnimTimer);
    if (shareCopiedTimer) clearTimeout(shareCopiedTimer);
    cancelRenderChunkRaf();
    cancelMarqueeRaf();
    try { loadDirAbort?.abort(); } catch {}
    try { searchAbort?.abort(); } catch {}
  });
</script>

<svelte:window
  onclick={() => {
    if (internalDragging || dragVisual.active) resetDragState();
    if (appStore.activeTab !== 'files') return;
    if (Date.now() < ignoreWindowClickUntil) return;
    closePopovers();
  }}
  ontouchstart={() => {
    lastPointerType = 'touch';
    if (internalDragging || dragVisual.active) resetDragState();
  }}
  onpointerdown={(e) => {
    lastPointerType = e.pointerType || 'mouse';
    if (internalDragging || dragVisual.active) resetDragState();
  }}
  onpointermove={onWindowPointerMove}
  onpointerup={onWindowPointerUp}
  onpointercancel={finishMarqueeSelection}
  onblur={finishMarqueeSelection}
  ondragover={onWindowDragOver}
  ondragend={onEntryDragEnd}
  onpaste={onWindowPaste}
  onkeydown={(e) => {
    if (e.key === 'Escape' && (internalDragging || dragVisual.active)) {
      resetDragState();
    }
    if (appStore.activeTab !== 'files' || appStore.activeImage || appStore.welcomeNoticeOpen || appStore.taskSheetOpen || uploadStore.conflictJob || playingPath || archivePath) return;
    const typing = isEditableTarget(e.target);
    const hasOverlay = hasModalOverlay();
    if (e.key === 'Escape') {
      if (inlineRename && !inlineRename.busy) cancelInlineRename();
      else if (conflictModal && !conflictModal.busy) conflictModal = null;
      else if (inputModal && !inputModal.busy) inputModal = null;
      else if (deleteModal && !deleteModal.busy) deleteModal = null;
      else if (shareModal) shareModal = null;
      else if (propsModal) propsModal = null;
      else if (compressModal && !compressModal.busy) compressModal = null;
      else if (appStore.activePopover !== 'none') closePopovers();
      else if (searchText || searchHits !== null) closeSearch();
      else if (selectMode) exitSelectMode();
      return;
    }
    if (typing || hasOverlay || inlineRename) return;

    const mod = hasPrimaryMod(e);
    const keyLow = e.key.toLowerCase();

    if (e.key === 'F5') {
      e.preventDefault();
      refreshCurrent();
    } else if (mod && !e.shiftKey && keyLow === 'a' && sortedEntries.length > 0) {
      e.preventDefault();
      enterSelectMode();
      selected = new Set(sortedEntries.map((it) => it.path));
    } else if ((mod && keyLow === 'k') || (mod && e.shiftKey && keyLow === 'f')) {
      e.preventDefault();
      desktopSearchInput?.focus();
      desktopSearchInput?.select();
    } else if (e.key === '/' && !e.ctrlKey && !e.metaKey && !e.altKey) {
      e.preventDefault();
      desktopSearchInput?.focus();
    } else if (!isReadonly && mod && e.shiftKey && keyLow === 'n') {
      e.preventDefault();
      createFolder();
    } else if (canAccessHidden && mod && e.shiftKey && (e.key === '.' || e.code === 'Period')) {
      e.preventDefault();
      void toggleShowHidden();
    } else if (mod && !e.shiftKey && keyLow === 'i' && visibleSelectedPaths.length > 0) {
      e.preventDefault();
      void openProperties([...visibleSelectedPaths]);
    } else if (
      !isReadonly &&
      visibleSelectedPaths.length > 0 &&
      (e.key === 'Delete' || (isMac && e.metaKey && e.key === 'Backspace'))
    ) {
      e.preventDefault();
      askDelete([...visibleSelectedPaths]);
    } else if (
      !isReadonly &&
      visibleSelectedPaths.length === 1 &&
      (e.key === 'F2' || (isMac && e.key === 'Enter' && !e.metaKey && !e.ctrlKey && !e.altKey && !e.shiftKey))
    ) {
      e.preventDefault();
      renamePath(visibleSelectedPaths[0]);
    } else if (
      visibleSelectedPaths.length === 1 &&
      ((mod && !e.shiftKey && keyLow === 'o') ||
        (isMac && e.metaKey && e.key === 'ArrowDown') ||
        (!isMac && e.key === 'Enter' && !e.metaKey && !e.ctrlKey && !e.altKey && !e.shiftKey))
    ) {
      const targetEntry = sortedEntries.find((it) => it.path === visibleSelectedPaths[0]);
      if (targetEntry) {
        e.preventDefault();
        executeOpenEntry(targetEntry);
      }
    } else if (
      e.key === ' ' &&
      !e.metaKey &&
      !e.ctrlKey &&
      !e.altKey &&
      !e.shiftKey &&
      visibleSelectedPaths.length === 1 &&
      !((e.target as HTMLElement | null)?.closest('button, a'))
    ) {
      const targetEntry = sortedEntries.find((it) => it.path === visibleSelectedPaths[0]);
      if (targetEntry && !targetEntry.is_dir) {
        e.preventDefault();
        executeOpenEntry(targetEntry);
      }
    } else if (!isReadonly && mod && !e.shiftKey && keyLow === 'c' && visibleSelectedPaths.length > 0) {
      e.preventDefault();
      stageClipboard('copy', [...visibleSelectedPaths]);
    } else if (!isReadonly && mod && !e.shiftKey && keyLow === 'x' && visibleSelectedPaths.length > 0) {
      e.preventDefault();
      stageClipboard('move', [...visibleSelectedPaths]);
    } else if (
      appStore.currentPath &&
      ((e.key === 'Backspace' && !e.metaKey && !e.ctrlKey && !e.altKey) ||
        (isMac && e.metaKey && e.key === 'ArrowUp') ||
        (isMac && e.metaKey && e.key === '[') ||
        (e.altKey && e.key === 'ArrowLeft'))
    ) {
      e.preventDefault();
      goUp();
    }
  }}
/>

<!-- svelte-ignore a11y_no_static_element_interactions -->
<div
  oncontextmenu={onBlankContextMenu}
  ondragenter={onDragEnter}
  ondragover={onDragOver}
  ondragleave={onDragLeave}
  ondrop={onDropFiles}
  class="relative mx-auto flex h-full min-h-0 w-full max-w-[1920px] flex-1 flex-col overflow-hidden"
>
  {#if isDraggingOver}
    <div class="pointer-events-none fixed inset-3 z-[60] flex flex-col items-center justify-center gap-2 rounded-xl border-2 border-dashed border-[var(--accent)] bg-black/55 text-white backdrop-blur-xs">
      <div class="text-base font-semibold">{appStore.t('upload.dropTitle')}</div>
    </div>
  {/if}
  {#if notice && appStore.activeTab === 'files'}
    <div
      use:portal
      class="k-toast k-anim-rise pointer-events-none fixed left-1/2 z-[125] -translate-x-1/2 {notice.kind === 'err' ? 'k-toast-err' : 'k-toast-ok'}"
      style="top: calc(0.85rem + env(safe-area-inset-top, 0px));"
    >
      {notice.text}
    </div>
  {/if}



  <!-- 空目录 / 文件网格 / 列表（吸顶毛玻璃菜单栏置于滚动容器内部，多文件滑动时可从顶栏后方柔和透出轮廓） -->
  <!-- svelte-ignore a11y_no_static_element_interactions -->
  <!-- svelte-ignore a11y_click_events_have_key_events -->
  <div
    id="korafs-main-scroll"
    bind:this={entriesSurfaceEl}
    onscroll={(e) => { isScrolled = e.currentTarget.scrollTop > 4; }}
    onclick={onSurfaceClick}
    onpointerdown={onSurfacePointerDown}
    style="-webkit-touch-callout: none;"
    class="relative min-h-0 min-w-0 max-w-full flex-1 select-none overflow-x-hidden overflow-y-auto overscroll-x-none overscroll-y-contain"
  >
  <div class="glass-toolbar sticky top-0 z-30 flex w-full min-w-0 max-w-full flex-col gap-1.5 px-3 pt-[calc(0.625rem+env(safe-area-inset-top,0px))] pb-2 sm:gap-2 sm:px-6 sm:pt-[calc(0.75rem+env(safe-area-inset-top,0px))] sm:pb-2.5 lg:px-10 2xl:px-12 {isScrolled ? 'is-scrolled' : ''}">
  {#if selectMode}
    <div class="k-files-surface flex h-11 items-center justify-between px-1 text-sm">
      <button onclick={exitSelectMode} class="k-pill k-tap h-8 rounded-full px-2 opacity-80 hover:opacity-100">{appStore.t('common.cancel')}</button>
      <span class="font-semibold tabular-nums">{appStore.t('fs.selectedCount', { n: visibleSelectedPaths.length })}</span>
      <button onclick={toggleSelectAll} class="k-pill k-tap h-8 rounded-full px-2 font-medium text-[var(--accent)]">
        {allSelected ? appStore.t('common.unselectAll') : appStore.t('common.selectAll')}
      </button>
    </div>
  {:else}
    <div class="relative flex h-11 min-w-0 max-w-full items-center justify-between gap-2">
      <div class="k-files-surface flex min-w-0 flex-1 items-center gap-2">
        {#if appStore.currentPath}
          <button
            onclick={goUp}
            class="k-tap -ml-1 flex h-9 w-9 shrink-0 items-center justify-center rounded-full hover:bg-black/8 dark:hover:bg-white/10"
            title={appStore.t('fs.parentDir')}
          >
            <svg viewBox="0 0 24 24" width="21" height="21" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M19 12H5M12 19l-7-7 7-7" /></svg>
          </button>
        {:else}
          <div class="-ml-1 flex h-9 w-9 shrink-0 items-center justify-center">
            <img src={getEffectiveSiteIcon(appStore.ui)} alt="logo" class="h-7 w-7 object-contain drop-shadow-[0_2px_6px_rgba(0,0,0,0.18)]" />
          </div>
        {/if}
        <div class="min-w-0">
          <div class="truncate text-[17px] font-semibold leading-tight tracking-tight">{currentTitle}</div>
          <div class="text-[11px] opacity-50 tabular-nums">{appStore.t('fs.totalItems', { n: sortedEntries.length })}</div>
        </div>
      </div>

      <!-- 右上角动作栏：PC 端展示搜索、主操作与视图切换；移动端保持轻量化单排图标 -->
      <div class="relative flex shrink-0 items-center gap-1.5">
        <div class="k-files-surface relative hidden items-center md:flex">
          <svg viewBox="0 0 24 24" width="14" height="14" fill="none" stroke="currentColor" stroke-width="2" class="pointer-events-none absolute left-3 opacity-45">
            <circle cx="11" cy="11" r="7" />
            <path d="M20 20l-3.5-3.5" stroke-linecap="round" />
          </svg>
          <input
            bind:this={desktopSearchInput}
            bind:value={searchText}
            oninput={() => runSearch(false)}
            onkeydown={(e) => { if (e.key === 'Enter') runSearch(true); }}
            placeholder={appStore.t('fs.searchInDir', { title: currentTitle })}
            class="k-input h-8 w-44 rounded-lg py-1 pr-7 pl-8 text-xs lg:w-60"
          />
          {#if searchText}
            <button
              onclick={closeSearch}
              class="k-pill k-tap absolute right-1.5 h-5 w-5 rounded-full text-[11px] opacity-55 hover:opacity-100"
            >✕</button>
          {/if}
        </div>

        <div class="glass-panel k-files-surface hidden h-8 items-center rounded-lg p-0.5 md:inline-flex">
          <button
            onclick={() => setViewMode('grid')}
            class="k-tap flex h-7 w-7 items-center justify-center rounded-md {viewMode === 'grid' ? 'bg-black/8 dark:bg-white/14' : 'opacity-55 hover:opacity-100'}"
            title={appStore.t('fs.gridView')}
          >
            <svg viewBox="0 0 24 24" width="15" height="15" fill="currentColor"><rect x="3" y="3" width="7.5" height="7.5" rx="1.5"/><rect x="13.5" y="3" width="7.5" height="7.5" rx="1.5"/><rect x="3" y="13.5" width="7.5" height="7.5" rx="1.5"/><rect x="13.5" y="13.5" width="7.5" height="7.5" rx="1.5"/></svg>
          </button>
          <button
            onclick={() => setViewMode('list')}
            class="k-tap flex h-7 w-7 items-center justify-center rounded-md {viewMode === 'list' ? 'bg-black/8 dark:bg-white/14' : 'opacity-55 hover:opacity-100'}"
            title={appStore.t('fs.listView')}
          >
            <svg viewBox="0 0 24 24" width="15" height="15" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round"><path d="M4 6h16M4 12h16M4 18h16"/></svg>
          </button>
        </div>

        {#if !isReadonly}
          <button
            type="button"
            onclick={() => { closePopovers(); appStore.activeTab = 'downloads'; }}
            class="k-tap k-files-surface flex h-9 w-9 items-center justify-center rounded-full hover:bg-black/8 dark:hover:bg-white/10"
            title={appStore.t('fs.offlineDownload')}
            aria-label={appStore.t('fs.offlineDownload')}
          >
            <svg viewBox="0 0 24 24" width="19" height="19" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round">
              <path d="M21 15v4a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-4" />
              <polyline points="7 10 12 15 17 10" />
              <line x1="12" y1="15" x2="12" y2="3" />
            </svg>
          </button>

          <div class="relative">
            <button
              bind:this={addBtnEl}
              onclick={(e) => {
                e.stopPropagation();
                sortMenuOpen = false;
                if (!addMenuOpen && addBtnEl) {
                  const r = addBtnEl.getBoundingClientRect();
                  addMenuPos = { top: Math.round(r.bottom + 6), right: Math.max(8, Math.round(window.innerWidth - r.right)) };
                }
                appStore.activePopover = addMenuOpen ? 'none' : 'add';
              }}
              class="k-tap k-files-surface flex h-9 w-9 items-center justify-center rounded-full hover:bg-black/8 dark:hover:bg-white/10"
              title={appStore.t('fs.newOrUpload')}
            >
              <svg viewBox="0 0 24 24" width="21" height="21" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round"><path d="M12 5v14M5 12h14" /></svg>
            </button>
            {#if addMenuOpen && appStore.activeTab === 'files'}
              <div use:portal role="menu" tabindex="-1" onclick={(e) => e.stopPropagation()} onkeydown={(e) => { if (e.key === 'Escape') { e.preventDefault(); closePopovers(); } e.stopPropagation(); }} style="top: {addMenuPos.top}px; right: {addMenuPos.right}px;" class="glass-float k-anim-menu fixed z-[65] w-44 divide-y divide-black/6 overflow-hidden rounded-2xl text-[14px] shadow-lg dark:divide-white/8">
                <button onclick={() => { closePopovers(); uploadInput?.click(); }} class="w-full px-4 py-2.5 text-left transition hover:bg-black/5 dark:hover:bg-white/8">{appStore.t('fs.uploadFile')}</button>
                <button onclick={() => { closePopovers(); folderUploadInput?.click(); }} class="w-full px-4 py-2.5 text-left transition hover:bg-black/5 dark:hover:bg-white/8">{appStore.t('fs.uploadFolder')}</button>
                <button onclick={createFile} class="w-full px-4 py-2.5 text-left transition hover:bg-black/5 dark:hover:bg-white/8">{appStore.t('fs.newFile')}</button>
                <button onclick={createFolder} class="w-full px-4 py-2.5 text-left transition hover:bg-black/5 dark:hover:bg-white/8">{appStore.t('fs.newFolder')}</button>
              </div>
            {/if}
          </div>
        {/if}

        <div class="k-files-surface"><TopMenuButton onOpenChange={(isOpen) => { if (!isOpen) sortMenuOpen = false; }}>
          {#snippet children(close)}
            {#if appStore.user}
              <div class="flex w-full items-center justify-between gap-2 px-3.5 py-2.5 select-none">
                <div class="flex min-w-0 items-center gap-2.5">
                  <UserAvatar role={appStore.user.role} size="xs" />
                  <div class="min-w-0">
                    <div class="truncate text-[13px] font-medium text-[var(--text-primary)]">{appStore.user.username}</div>
                    <div class="text-[10.5px] opacity-55">{isAdmin ? appStore.t('common.admin') : appStore.t('common.member')}</div>
                  </div>
                </div>
                <button
                  type="button"
                  onclick={() => { close(); void handleLogout(); }}
                  class="k-tap flex h-7 w-7 shrink-0 items-center justify-center rounded-md text-[var(--text-secondary)] transition hover:bg-red-500/12 hover:text-[var(--status-danger)]"
                  title={appStore.t('settings.logoutBtn')}
                  aria-label={appStore.t('settings.logoutBtn')}
                >
                  <svg viewBox="0 0 24 24" width="15" height="15" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round">
                    <path d="M9 21H5a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h4" />
                    <polyline points="16 17 21 12 16 7" />
                    <line x1="21" y1="12" x2="9" y2="12" />
                  </svg>
                </button>
              </div>
            {/if}

            <div class="md:hidden">
              <button
                onclick={() => { setViewMode('grid'); close(); }}
                class="flex w-full items-center justify-between px-4 py-2.5 text-left transition hover:bg-black/5 dark:hover:bg-white/8 {viewMode === 'grid' ? 'font-medium' : ''}"
              >
                <span class="flex items-center gap-2.5">
                  <svg viewBox="0 0 24 24" width="15" height="15" fill="currentColor" class="opacity-70"><rect x="3" y="3" width="7.5" height="7.5" rx="1.5"/><rect x="13.5" y="3" width="7.5" height="7.5" rx="1.5"/><rect x="3" y="13.5" width="7.5" height="7.5" rx="1.5"/><rect x="13.5" y="13.5" width="7.5" height="7.5" rx="1.5"/></svg>
                  <span>{appStore.t('fs.gridView')}</span>
                </span>
                {#if viewMode === 'grid'}
                  <svg viewBox="0 0 24 24" width="16" height="16" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round"><path d="M5 13l4 4L19 7" /></svg>
                {/if}
              </button>
              <button
                onclick={() => { setViewMode('list'); close(); }}
                class="flex w-full items-center justify-between border-t border-black/6 px-4 py-2.5 text-left transition hover:bg-black/5 dark:border-white/8 dark:hover:bg-white/8 {viewMode === 'list' ? 'font-medium' : ''}"
              >
                <span class="flex items-center gap-2.5">
                  <svg viewBox="0 0 24 24" width="15" height="15" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" class="opacity-70"><path d="M4 6h16M4 12h16M4 18h16"/></svg>
                  <span>{appStore.t('fs.listView')}</span>
                </span>
                {#if viewMode === 'list'}
                  <svg viewBox="0 0 24 24" width="16" height="16" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round"><path d="M5 13l4 4L19 7" /></svg>
                {/if}
              </button>
            </div>

            <div class="relative">
              <button
                onclick={(e) => {
                  e.stopPropagation();
                  sortMenuOpen = !sortMenuOpen;
                }}
                class="flex w-full items-center justify-between px-4 py-2.5 text-left transition hover:bg-black/5 dark:hover:bg-white/8"
              >
                <span class="flex items-center gap-2.5">
                  <svg viewBox="0 0 24 24" width="16" height="16" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round" class="opacity-70"><path d="M3 6h18M6 12h12M10 18h4"/></svg>
                  <span>
                    <span class="block leading-tight">{appStore.t('fs.sort')}</span>
                    <span class="block text-[11px] opacity-55">{sortSummary}</span>
                  </span>
                </span>
                <svg viewBox="0 0 24 24" width="15" height="15" fill="none" stroke="currentColor" stroke-width="1.8" class="opacity-55 transition-transform {sortMenuOpen ? 'rotate-180' : ''}"><path d="M6 9l6 6 6-6" stroke-linecap="round" stroke-linejoin="round" /></svg>
              </button>

              {#if sortMenuOpen}
                <div class="border-t border-black/6 bg-black/[0.03] px-2 py-1.5 text-xs dark:border-white/8 dark:bg-white/[0.03]">
                  {#each [['name', appStore.t('fs.colName')], ['mtime', appStore.t('fs.sortMtime')], ['size', appStore.t('fs.sortSize')]] as [k, lbl]}
                    <button
                      onclick={() => {
                        toggleSort(k as SortKey);
                        sortMenuOpen = false;
                        close();
                      }}
                      class="flex w-full items-center justify-between rounded-lg px-2.5 py-1.5 text-left hover:bg-black/6 dark:hover:bg-white/10 {sortBy === k ? 'font-medium' : 'opacity-75'}"
                    >
                      <span>{lbl}</span>
                      <span>{sortBy === k ? (sortDesc ? `${appStore.t('fs.sortDesc')} ↓` : `${appStore.t('fs.sortAsc')} ↑`) : ''}</span>
                    </button>
                  {/each}
                </div>
              {/if}
            </div>

            <div>
              <button
                onclick={() => { refreshCurrent(); close(); }}
                class="flex w-full items-center gap-2.5 px-4 py-2.5 text-left transition hover:bg-black/5 dark:hover:bg-white/8"
              >
                <svg viewBox="0 0 24 24" width="16" height="16" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round" class="opacity-70"><path d="M21 12a9 9 0 1 1-2.64-6.36L21 8"/><path d="M21 3v5h-5"/></svg>
                <span>{appStore.t('common.refresh')}</span>
              </button>
              <button
                onclick={() => { if (selectMode) exitSelectMode(); else enterSelectMode(); close(); }}
                class="flex w-full items-center justify-between border-t border-black/6 px-4 py-2.5 text-left transition hover:bg-black/5 dark:border-white/8 dark:hover:bg-white/8 {selectMode ? 'font-medium' : ''}"
              >
                <span class="flex items-center gap-2.5">
                  <svg viewBox="0 0 24 24" width="16" height="16" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round" class="opacity-70"><rect x="3" y="3" width="18" height="18" rx="4"/><path d="M8 12l2.5 2.5L16 9"/></svg>
                  <span>{selectMode ? appStore.t('fs.exitSelect') : appStore.t('fs.select')}</span>
                </span>
                {#if selectMode}
                  <svg viewBox="0 0 24 24" width="16" height="16" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round"><path d="M5 13l4 4L19 7" /></svg>
                {/if}
              </button>
              {#if canAccessHidden}
                <button
                  onclick={() => { toggleShowHidden(); close(); }}
                  class="flex w-full items-center justify-between border-t border-black/6 px-4 py-2.5 text-left transition hover:bg-black/5 dark:border-white/8 dark:hover:bg-white/8 {effectiveShowHidden ? 'font-medium' : ''}"
                >
                  <span class="flex items-center gap-2.5">
                    <svg viewBox="0 0 24 24" width="16" height="16" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round" class="opacity-70"><path d="M2 12s3.5-7 10-7 10 7 10 7-3.5 7-10 7-10-7-10-7Z"/><circle cx="12" cy="12" r="3"/></svg>
                    <span>{appStore.t('fs.showHidden')}</span>
                  </span>
                  {#if effectiveShowHidden}
                    <svg viewBox="0 0 24 24" width="16" height="16" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round"><path d="M5 13l4 4L19 7" /></svg>
                  {/if}
                </button>
              {/if}
            </div>

            <div>
              <button
                type="button"
                onclick={() => { close(); appStore.activeTab = 'settings'; }}
                class="flex w-full items-center gap-2.5 px-4 py-2.5 text-left transition hover:bg-black/5 dark:hover:bg-white/8"
              >
                <svg viewBox="0 0 24 24" width="16" height="16" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round" class="opacity-70">
                  <circle cx="12" cy="12" r="3" />
                  <path d="M19.4 15a1.65 1.65 0 0 0 .33 1.82l.06.06a2 2 0 1 1-2.83 2.83l-.06-.06a1.65 1.65 0 0 0-1.82-.33 1.65 1.65 0 0 0-1 1.51V21a2 2 0 0 1-4 0v-.09A1.65 1.65 0 0 0 9 19.4a1.65 1.65 0 0 0-1.82.33l-.06.06a2 2 0 1 1-2.83-2.83l.06-.06a1.65 1.65 0 0 0 .33-1.82 1.65 1.65 0 0 0-1.51-1H3a2 2 0 0 1 0-4h.09A1.65 1.65 0 0 0 4.6 9a1.65 1.65 0 0 0-.33-1.82l-.06-.06a2 2 0 1 1 2.83-2.83l.06.06a1.65 1.65 0 0 0 1.82.33H9a1.65 1.65 0 0 0 1-1.51V3a2 2 0 0 1 4 0v.09a1.65 1.65 0 0 0 1 1.51 1.65 1.65 0 0 0 1.82-.33l.06-.06a2 2 0 1 1 2.83 2.83l-.06.06a1.65 1.65 0 0 0-.33 1.82V9a1.65 1.65 0 0 0 1.51 1H21a2 2 0 0 1 0 4h-.09a1.65 1.65 0 0 0-1.51 1z" />
                </svg>
                <span>{appStore.t('nav.settings')}</span>
              </button>
            </div>
          {/snippet}
        </TopMenuButton></div>

        <input bind:this={uploadInput} type="file" multiple class="hidden" onchange={onUpload} />
        <input bind:this={folderUploadInput} type="file" webkitdirectory multiple class="hidden" onchange={onUpload} />
      </div>
    </div>
  {/if}

  <!-- 移动端顶部常驻搜索栏（多选模式下保持挂载以固定顶栏高度，防止文件列表上跳并保留搜索上下文） -->
  <div class="relative flex items-center md:hidden">
    <span class="k-files-surface pointer-events-none absolute left-3.5 z-10 flex items-center">
      <svg viewBox="0 0 24 24" width="15" height="15" fill="none" stroke="currentColor" stroke-width="2" class="opacity-45">
        <circle cx="11" cy="11" r="7" />
        <path d="M20 20l-3.5-3.5" stroke-linecap="round" />
      </svg>
    </span>
    <input
      bind:value={searchText}
      oninput={() => runSearch(false)}
      onkeydown={(e) => { if (e.key === 'Enter') runSearch(true); }}
      placeholder={appStore.t('fs.searchInDir', { title: currentTitle })}
      class="glass-panel k-files-surface h-9 w-full rounded-full py-1.5 pr-8 pl-9 text-xs transition-colors focus:border-[var(--accent)] focus:outline-none"
    />
    {#if searchText}
      <span class="k-files-surface absolute right-2 z-10 flex items-center">
        <button
          onclick={closeSearch}
          class="k-pill k-tap h-6 w-6 rounded-full text-xs opacity-55 hover:opacity-100"
        >✕</button>
      </span>
    {/if}
  </div>

  <!-- 逐级目录面包屑（仅在子目录显示，根目录避免与标题重复） -->
  {#if breadcrumbs.length > 0}
  <div class="no-scrollbar k-files-surface flex w-full min-w-0 max-w-full items-center gap-0.5 overflow-x-auto pt-0.5 pb-0.5 text-[12.5px]">
    <button
      data-drop-dir=""
      onclick={() => { closeSearch(); loadDir(''); }}
      ondragover={(e) => onDirDragOver(e, '', '__ROOT__', appStore.t('fs.allFiles'))}
      ondragleave={(e) => onDirDragLeave(e, '__ROOT__')}
      ondrop={(e) => onDirDrop(e, '')}
      class="k-tap -ml-1.5 inline-flex h-6 shrink-0 items-center rounded-md px-1.5 leading-none transition {dropHoverTarget === '__ROOT__' ? 'bg-[var(--accent-15)] text-[var(--accent)] ring-1.5 ring-[var(--accent)] opacity-100' : 'opacity-55 hover:bg-black/[0.05] hover:opacity-95 dark:hover:bg-white/[0.07]'}"
    >{appStore.t('fs.allFiles')}</button>
    {#each breadcrumbs as seg, i}
      {@const segDir = breadcrumbs.slice(0, i + 1).join('/')}
      <svg viewBox="0 0 24 24" width="12" height="12" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" class="shrink-0 opacity-30"><path d="m9 6 6 6-6 6" /></svg>
      <button
        data-drop-dir={segDir}
        onclick={() => { closeSearch(); loadDir(segDir); }}
        ondragover={(e) => onDirDragOver(e, segDir, segDir, seg)}
        ondragleave={(e) => onDirDragLeave(e, segDir)}
        ondrop={(e) => onDirDrop(e, segDir)}
        class="k-tap inline-flex h-6 shrink-0 items-center rounded-md px-1.5 leading-none transition {dropHoverTarget === segDir ? 'bg-[var(--accent-15)] text-[var(--accent)] ring-1.5 ring-[var(--accent)] opacity-100' : i === breadcrumbs.length - 1 ? 'font-medium opacity-95' : 'opacity-55 hover:bg-black/[0.05] hover:opacity-95 dark:hover:bg-white/[0.07]'}"
      >{seg}</button>
    {/each}
  </div>
  {/if}
  </div>

  {#if dirLoading}
    <div class="k-loading-bar" aria-hidden="true"></div>
  {/if}

  {#key `${appStore.currentMount}:${appStore.currentPath}`}
  <div class="w-full min-w-0 max-w-full px-3 pt-3 sm:px-6 sm:pt-3.5 lg:px-10 2xl:px-12 {(selectMode && visibleSelectedPaths.length > 0) || (clipboard && !isReadonly) ? 'pb-28 md:pb-24' : 'pb-16'}">
  {#if sortedEntries.length === 0}
    {#if !dirInitialized || dirLoading || searching}
      <div class="pointer-events-none fixed inset-0 z-10 flex items-center justify-center">
        <ActivitySpinner class="h-7 w-7 opacity-75" label={searching ? appStore.t('fs.searchingDir') : appStore.t('fs.loadingDir')} />
      </div>
    {:else}
      <div class="k-files-surface flex flex-col items-center justify-center gap-3 py-28 text-center text-xs {navAnimActive ? 'k-dir-enter' : ''}">
        <div class="opacity-50">{searchHits !== null ? appStore.t('fs.noSearchMatch') : appStore.t('fs.noFiles')}</div>
        {#if searchHits !== null}
          <button
            type="button"
            onclick={closeSearch}
            class="k-pill k-tap h-8 rounded-full bg-black/6 px-4 font-medium hover:bg-black/10 dark:bg-white/10 dark:hover:bg-white/15"
          >{appStore.t('common.clear')}</button>
        {:else if !isReadonly}
          <div class="flex items-center gap-2">
            <button
              type="button"
              onclick={() => uploadInput?.click()}
              class="k-btn-primary k-tap h-8 px-4 text-xs"
            >{appStore.t('fs.uploadFile')}</button>
            <button
              type="button"
              onclick={createFolder}
              class="k-pill k-tap h-8 rounded-full bg-black/6 px-4 font-medium hover:bg-black/10 dark:bg-white/10 dark:hover:bg-white/15"
            >{appStore.t('fs.newFolder')}</button>
          </div>
        {/if}
      </div>
    {/if}
  {:else if viewMode === 'grid'}
    <!-- 宫格视图（高分屏自适应 8~11 列紧凑桌面布局） -->
    <div class="k-files-surface grid w-full min-w-0 grid-cols-3 gap-x-2 gap-y-3.5 pt-1 select-none min-[480px]:grid-cols-4 sm:grid-cols-[repeat(auto-fill,minmax(118px,1fr))] sm:gap-x-3 sm:gap-y-4 xl:grid-cols-[repeat(auto-fill,minmax(128px,1fr))] 2xl:grid-cols-[repeat(auto-fill,minmax(136px,1fr))] {navAnimActive ? 'k-dir-enter' : ''}">
      {#each visibleEntries as entry (entry.path)}
        <div
          role="button"
          tabindex="0"
          data-entry-path={entry.path}
          draggable={allowHtml5Drag && inlineRename?.path !== entry.path}
          ondragstart={(e) => onEntryDragStart(e, entry)}
          ondragover={(e) => { if (entry.is_dir) onDirDragOver(e, entry.path, entry.path, entry.name); }}
          ondragleave={(e) => { if (entry.is_dir) onDirDragLeave(e, entry.path); }}
          ondrop={(e) => { if (entry.is_dir) onDirDrop(e, entry.path); }}
          class="k-cv-card k-tap group relative flex min-w-0 cursor-pointer flex-col items-center overflow-hidden rounded-xl p-2 text-center transition-colors {isEntryHidden(entry) ? 'opacity-65' : ''} {dropHoverTarget === entry.path ? 'bg-[var(--accent-15)] ring-2 ring-[var(--accent)]' : selected.has(entry.path) ? 'bg-[var(--accent-14)] ring-1.5 ring-[var(--accent)]' : 'hover:bg-black/[0.04] dark:hover:bg-white/[0.05]'}"
          onclick={(e) => { if (inlineRename?.path === entry.path) return; openEntry(entry, e); }}
          onkeydown={(e) => {
            if (inlineRename?.path === entry.path) return;
            if (e.key === 'Enter' && isMac && !isReadonly && selected.has(entry.path) && visibleSelectedPaths.length === 1) {
              e.preventDefault();
              e.stopPropagation();
              renamePath(entry.path);
              return;
            }
            if (e.key === 'Enter' || e.key === ' ') {
              e.preventDefault();
              e.stopPropagation();
              openEntry(entry, e as unknown as MouseEvent);
            }
          }}
          onpointerdown={(e) => startLongPress(entry, e)}
          onpointermove={moveLongPress}
          onpointerup={cancelLongPress}
          onpointercancel={cancelLongPress}
          onpointerleave={cancelLongPress}
          oncontextmenu={(e) => onContextMenu(e, entry)}
        >
          <button
            type="button"
            onclick={(e) => onCheckboxClick(e, entry)}
            class="absolute top-1.5 right-1.5 z-10 flex h-5 w-5 items-center justify-center rounded-md border transition {selected.has(entry.path) ? 'border-[var(--accent)] bg-[var(--accent)] text-white opacity-100' : selectMode ? 'border-black/25 bg-white/75 opacity-100 dark:border-white/30 dark:bg-black/45' : 'border-black/25 bg-white/75 opacity-0 pointer-events-none md:group-hover:pointer-events-auto md:group-hover:opacity-100 dark:border-white/30 dark:bg-black/45'}"
            title={appStore.t('fs.selectTip')}
            aria-label={appStore.t('fs.checkAria')}
          >
            {#if selected.has(entry.path)}
              <svg viewBox="0 0 24 24" width="12" height="12" fill="none" stroke="currentColor" stroke-width="3" stroke-linecap="round" stroke-linejoin="round"><path d="M5 13l4 4L19 7" /></svg>
            {/if}
          </button>
          {#if !selectMode}
            <button
              type="button"
              onpointerdown={(e) => e.stopPropagation()}
              onclick={(e) => {
                e.stopPropagation();
                const r = (e.currentTarget as HTMLElement).getBoundingClientRect();
                openCtxMenu(r.right, r.bottom + 4, entry);
              }}
              class="k-tap absolute top-1 right-1 z-10 flex h-6 w-6 items-center justify-center rounded-md text-[var(--text-muted)] opacity-75 hover:bg-[var(--surface-hover)] hover:opacity-100 md:hidden"
              title={appStore.t('common.more')}
              aria-label={appStore.t('common.more')}
            >
              <svg viewBox="0 0 24 24" width="14" height="14" fill="currentColor"><circle cx="12" cy="5.5" r="1.7"/><circle cx="12" cy="12" r="1.7"/><circle cx="12" cy="18.5" r="1.7"/></svg>
            </button>
          {/if}

          {#if !entry.is_dir && (isImage(entry) || isVideo(entry))}
            <div class="relative flex h-15 w-15 items-center justify-center overflow-hidden rounded-xl sm:h-16 sm:w-16">
              <FileIcon isDir={false} name={entry.name} mime={entry.mime} pack={appStore.ui.icon_pack} size="lg" />
              <img
                draggable="false"
                use:lazyThumb={`/api/v1/fs/thumb?mount=${encodeURIComponent((entry as any).mount || appStore.currentMount)}&path=${encodeURIComponent(entry.path)}&w=360`}
                onerror={(e) => { (e.currentTarget as HTMLImageElement).dataset.thumbState = 'error'; }}
                alt=""
                class="absolute inset-0 h-full w-full rounded-xl bg-black/15 object-cover"
              />
              {#if isVideo(entry)}
                <span class="k-video-play-badge pointer-events-none absolute inset-0 z-[2] m-auto flex h-6.5 w-6.5 items-center justify-center rounded-full bg-black/22 text-white/80 shadow-[0_2px_8px_rgba(0,0,0,0.22)] backdrop-blur-[5px] ring-1 ring-white/22 group-hover:bg-black/32 group-hover:text-white/95 sm:h-7 sm:w-7" aria-hidden="true">
                  <svg viewBox="0 0 24 24" class="h-full w-full" fill="currentColor"><path d="M 9.20 8.60 Q 9.20 7.15 10.46 7.88 L 16.34 11.28 Q 17.60 12.00 16.34 12.72 L 10.46 16.12 Q 9.20 16.85 9.20 15.40 Z" /></svg>
                </span>
              {/if}
            </div>
          {:else}
            <div class="flex h-15 w-15 items-center justify-center sm:h-16 sm:w-16">
              <FileIcon isDir={entry.is_dir} name={entry.name} mime={entry.mime} pack={appStore.ui.icon_pack} size="lg" />
            </div>
          {/if}

          {#if inlineRename && inlineRename.path === entry.path}
            <input
              type="text"
              bind:this={inlineRenameInputEl}
              bind:value={inlineRename.value}
              use:focusRenameInput={entry.is_dir}
              disabled={inlineRename.busy}
              aria-label={appStore.t('common.rename')}
              onclick={(e) => e.stopPropagation()}
              ondblclick={(e) => e.stopPropagation()}
              onpointerdown={(e) => e.stopPropagation()}
              onmousedown={(e) => e.stopPropagation()}
              oncontextmenu={(e) => e.stopPropagation()}
              oncompositionstart={() => { inlineRenameComposing = true; }}
              oncompositionend={() => { inlineRenameComposing = false; }}
              onkeydown={(e) => {
                e.stopPropagation();
                if (e.key === 'Escape') {
                  e.preventDefault();
                  cancelInlineRename();
                } else if (e.key === 'Enter' && !e.isComposing && !inlineRenameComposing) {
                  e.preventDefault();
                  void commitInlineRename();
                }
              }}
              onblur={() => {
                if (!inlineRenameComposing) void commitInlineRename();
              }}
              class="mt-1.5 h-[18px] w-full rounded-md border border-[var(--accent)] bg-[var(--surface-card)] px-1.5 py-0 text-center text-[12px] font-medium leading-none shadow-sm outline-none ring-2 ring-[var(--accent-25)] select-text disabled:opacity-60"
            />
          {:else}
            <div class="mt-1.5 line-clamp-2 w-full text-[12.5px] font-medium leading-snug [overflow-wrap:anywhere]">{entry.name}</div>
          {/if}
          <div class="mt-0.5 text-[11px] opacity-45 tabular-nums">
            {#if entry.is_dir}
              {fmtDirMeta(entry)}
            {:else}
              {fmtSize(entry.size)}
            {/if}
          </div>
        </div>
      {/each}
    </div>
  {:else}
    <!-- 列表视图：PC 端显示桌面级可点击排序表头与悬停快捷动作，移动端保持双行简洁卡片 -->
    <div class="glass-panel k-files-surface w-full min-w-0 max-w-full divide-y divide-black/6 overflow-hidden rounded-xl select-none dark:divide-white/8 {navAnimActive ? 'k-dir-enter' : ''}">
      <div class="hidden items-center gap-3 bg-black/[0.02] px-3.5 py-2 text-[11.5px] font-medium opacity-60 md:grid md:grid-cols-[minmax(0,1fr)_150px_160px_96px] dark:bg-white/[0.02]">
        <button onclick={() => toggleSort('name')} class="flex items-center gap-1 pl-7 text-left hover:opacity-100">
          <span>{appStore.t('fs.colName')}</span>
          {#if sortBy === 'name'}<span>{sortDesc ? '↓' : '↑'}</span>{/if}
        </button>
        <button onclick={() => toggleSort('mtime')} class="flex items-center gap-1 text-left hover:opacity-100">
          <span>{appStore.t('fs.sortMtime')}</span>
          {#if sortBy === 'mtime'}<span>{sortDesc ? '↓' : '↑'}</span>{/if}
        </button>
        <button onclick={() => toggleSort('size')} class="flex items-center justify-end gap-1 text-right hover:opacity-100">
          <span>{appStore.t('fs.sortSizeShort')}</span>
          {#if sortBy === 'size'}<span>{sortDesc ? '↓' : '↑'}</span>{/if}
        </button>
        <span class="text-right pr-1">{appStore.t('fs.colActions')}</span>
      </div>
      {#each visibleEntries as entry (entry.path)}
        <div
          role="button"
          tabindex="0"
          data-entry-path={entry.path}
          draggable={allowHtml5Drag && inlineRename?.path !== entry.path}
          ondragstart={(e) => onEntryDragStart(e, entry)}
          ondragover={(e) => { if (entry.is_dir) onDirDragOver(e, entry.path, entry.path, entry.name); }}
          ondragleave={(e) => { if (entry.is_dir) onDirDragLeave(e, entry.path); }}
          ondrop={(e) => { if (entry.is_dir) onDirDrop(e, entry.path); }}
          class="k-cv-row k-tap group flex cursor-pointer items-center gap-3 px-3.5 py-2 transition-colors md:grid md:grid-cols-[minmax(0,1fr)_150px_160px_96px] {isEntryHidden(entry) ? 'opacity-65' : ''} {dropHoverTarget === entry.path ? 'bg-[var(--accent-15)] ring-2 ring-inset ring-[var(--accent)]' : selected.has(entry.path) ? 'bg-[var(--accent-12)]' : 'hover:bg-black/[0.03] dark:hover:bg-white/[0.05]'}"
          onclick={(e) => { if (inlineRename?.path === entry.path) return; openEntry(entry, e); }}
          onkeydown={(e) => {
            if (inlineRename?.path === entry.path) return;
            if (e.key === 'Enter' && isMac && !isReadonly && selected.has(entry.path) && visibleSelectedPaths.length === 1) {
              e.preventDefault();
              e.stopPropagation();
              renamePath(entry.path);
              return;
            }
            if (e.key === 'Enter' || e.key === ' ') {
              e.preventDefault();
              e.stopPropagation();
              openEntry(entry, e as unknown as MouseEvent);
            }
          }}
          onpointerdown={(e) => startLongPress(entry, e)}
          onpointermove={moveLongPress}
          onpointerup={cancelLongPress}
          onpointercancel={cancelLongPress}
          onpointerleave={cancelLongPress}
          oncontextmenu={(e) => onContextMenu(e, entry)}
        >
          <div class="flex min-w-0 flex-1 items-center gap-3">
            <button
              type="button"
              onclick={(e) => onCheckboxClick(e, entry)}
              class="hidden h-4.5 w-4.5 shrink-0 items-center justify-center rounded border transition md:flex {selected.has(entry.path) ? 'border-[var(--accent)] bg-[var(--accent)] text-white' : selectMode ? 'border-black/25 dark:border-white/30' : 'border-black/25 md:opacity-0 md:group-hover:opacity-100 dark:border-white/30'}"
              title={appStore.t('fs.selectTip')}
              aria-label={appStore.t('fs.checkAria')}
            >
              {#if selected.has(entry.path)}
                <svg viewBox="0 0 24 24" width="11" height="11" fill="none" stroke="currentColor" stroke-width="3" stroke-linecap="round" stroke-linejoin="round"><path d="M5 13l4 4L19 7" /></svg>
              {/if}
            </button>
            <div class="relative flex h-9 w-11 shrink-0 items-center justify-center">
              {#if !entry.is_dir && (isImage(entry) || isVideo(entry))}
                <div class="relative flex h-9 w-11 shrink-0 items-center justify-center overflow-hidden rounded-lg">
                  <FileIcon isDir={false} name={entry.name} mime={entry.mime} pack={appStore.ui.icon_pack} size="sm" />
                  <img draggable="false" use:lazyThumb={`/api/v1/fs/thumb?mount=${encodeURIComponent((entry as any).mount || appStore.currentMount)}&path=${encodeURIComponent(entry.path)}&w=360`} onerror={(e) => { (e.currentTarget as HTMLImageElement).dataset.thumbState = 'error'; }} alt="" class="absolute inset-0 h-full w-full rounded-lg bg-black/15 object-cover" />
                  {#if isVideo(entry)}
                    <span class="k-video-play-badge pointer-events-none absolute inset-0 z-[2] m-auto flex h-5 w-5 items-center justify-center rounded-full bg-black/24 text-white/80 shadow-[0_1px_4px_rgba(0,0,0,0.2)] backdrop-blur-[4px] ring-1 ring-white/22" aria-hidden="true">
                      <svg viewBox="0 0 24 24" class="h-full w-full" fill="currentColor"><path d="M 9.20 8.60 Q 9.20 7.15 10.46 7.88 L 16.34 11.28 Q 17.60 12.00 16.34 12.72 L 10.46 16.12 Q 9.20 16.85 9.20 15.40 Z" /></svg>
                    </span>
                  {/if}
                </div>
              {:else}
                <FileIcon isDir={entry.is_dir} name={entry.name} mime={entry.mime} pack={appStore.ui.icon_pack} size="sm" />
              {/if}
              {#if selectMode}
                <button
                  type="button"
                  onclick={(e) => onCheckboxClick(e, entry)}
                  class="absolute -top-1 -left-1 z-[4] flex h-4.5 w-4.5 items-center justify-center rounded border shadow-xs transition md:hidden {selected.has(entry.path) ? 'border-[var(--accent)] bg-[var(--accent)] text-white' : 'border-black/30 bg-[var(--surface-elevated)] dark:border-white/35'}"
                  aria-label={appStore.t('fs.checkAria')}
                >
                  {#if selected.has(entry.path)}
                    <svg viewBox="0 0 24 24" width="11" height="11" fill="none" stroke="currentColor" stroke-width="3" stroke-linecap="round" stroke-linejoin="round"><path d="M5 13l4 4L19 7" /></svg>
                  {/if}
                </button>
              {/if}
            </div>
            <div class="min-w-0 flex-1">
              {#if inlineRename && inlineRename.path === entry.path}
                <input
                  type="text"
                  bind:this={inlineRenameInputEl}
                  bind:value={inlineRename.value}
                  use:focusRenameInput={entry.is_dir}
                  disabled={inlineRename.busy}
                  aria-label={appStore.t('common.rename')}
                  onclick={(e) => e.stopPropagation()}
                  ondblclick={(e) => e.stopPropagation()}
                  onpointerdown={(e) => e.stopPropagation()}
                  onmousedown={(e) => e.stopPropagation()}
                  oncontextmenu={(e) => e.stopPropagation()}
                  oncompositionstart={() => { inlineRenameComposing = true; }}
                  oncompositionend={() => { inlineRenameComposing = false; }}
                  onkeydown={(e) => {
                    e.stopPropagation();
                    if (e.key === 'Escape') {
                      e.preventDefault();
                      cancelInlineRename();
                    } else if (e.key === 'Enter' && !e.isComposing && !inlineRenameComposing) {
                      e.preventDefault();
                      void commitInlineRename();
                    }
                  }}
                  onblur={() => {
                    if (!inlineRenameComposing) void commitInlineRename();
                  }}
                  class="h-[20px] w-full max-w-md rounded-md border border-[var(--accent)] bg-[var(--surface-card)] px-2 py-0 text-[13px] font-medium leading-none shadow-sm outline-none ring-2 ring-[var(--accent-25)] select-text disabled:opacity-60"
                />
              {:else}
                <div class="truncate text-[13.5px] font-medium">{entry.name}</div>
              {/if}
              <div class="truncate text-[11px] opacity-50 tabular-nums md:hidden">
                {entry.is_dir ? fmtDirMeta(entry) : fmtSize(entry.size)}
                {#if entry.mtime}
                  · {fmtTime(entry.mtime)}
                {/if}
                {#if searchHits !== null && entry.path !== entry.name}
                  · {entry.path}
                {/if}
              </div>
              {#if searchHits !== null && entry.path !== entry.name}
                <div class="hidden truncate text-[11px] opacity-45 md:block">{entry.path}</div>
              {/if}
            </div>
          </div>

          <div class="hidden truncate text-xs opacity-55 tabular-nums md:block">
            {entry.mtime ? fmtTime(entry.mtime) : '—'}
          </div>
          <div class="hidden truncate text-right text-xs opacity-60 tabular-nums md:block">
            {entry.is_dir ? fmtDirMeta(entry) : fmtSize(entry.size)}
          </div>
          <button
            type="button"
            onpointerdown={(e) => e.stopPropagation()}
            onclick={(e) => {
              e.stopPropagation();
              const r = (e.currentTarget as HTMLElement).getBoundingClientRect();
              openCtxMenu(r.right, r.bottom + 4, entry);
            }}
            class="k-tap flex h-8 w-8 shrink-0 items-center justify-center rounded-md text-[var(--text-muted)] hover:bg-[var(--surface-hover)] hover:text-[var(--text-primary)] md:hidden {selectMode ? 'invisible pointer-events-none' : ''}"
            title={appStore.t('common.more')}
            aria-label={appStore.t('common.more')}
          >
            <svg viewBox="0 0 24 24" width="16" height="16" fill="currentColor"><circle cx="12" cy="5.5" r="1.6"/><circle cx="12" cy="12" r="1.6"/><circle cx="12" cy="18.5" r="1.6"/></svg>
          </button>
          <div
            role="presentation"
            class="hidden items-center justify-end gap-1 opacity-0 transition group-hover:opacity-100 md:flex"
            onclick={(e) => e.stopPropagation()}
            onkeydown={(e) => e.stopPropagation()}
          >
            <button
              onclick={() => downloadBrowserFiles([entry.path])}
              class="k-tap flex h-7 w-7 items-center justify-center rounded-md hover:bg-black/8 dark:hover:bg-white/12"
              title={appStore.t('office.download')}
            >
              <svg viewBox="0 0 24 24" width="14" height="14" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M21 15v4a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-4M7 10l5 5 5-5M12 15V3"/></svg>
            </button>
            <button
              onclick={() => batchShare([entry.path])}
              class="k-tap flex h-7 w-7 items-center justify-center rounded-md hover:bg-black/8 dark:hover:bg-white/12"
              title={appStore.t('common.share')}
            >
              <svg viewBox="0 0 24 24" width="14" height="14" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><circle cx="18" cy="5" r="3"/><circle cx="6" cy="12" r="3"/><circle cx="18" cy="19" r="3"/><path d="M8.59 13.51l6.83 3.98M15.41 6.51l-6.82 3.98"/></svg>
            </button>
            {#if !isReadonly}
              <button
                onclick={() => askDelete([entry.path])}
                class="k-tap flex h-7 w-7 items-center justify-center rounded-md text-red-500 hover:bg-red-500/12"
                title={appStore.t('common.delete')}
              >
                <svg viewBox="0 0 24 24" width="14" height="14" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M3 6h18M8 6V4a2 2 0 0 1 2-2h4a2 2 0 0 1 2 2v2m3 0v14a2 2 0 0 1-2 2H7a2 2 0 0 1-2-2V6h14z"/></svg>
              </button>
            {/if}
          </div>
        </div>
      {/each}
    </div>
  {/if}

  </div>
  {/key}
  </div>
</div>

<!-- 精致主题融入式右下角环形存储胶囊（半透明玻璃质感 + 细环进度 + 列表底部留白不遮挡） -->
{#if appStore.activeTab === 'files' && !playingPath && !appStore.activeImage && uploadStore.jobs.length === 0 && taskStore.visibleJobs.length === 0 && diskInfo && diskInfo.total_bytes > 0 && !(selectMode && visibleSelectedPaths.length > 0) && !(clipboard && !isReadonly)}
  {@const diskPct = Math.min(100, Math.max(0, Math.round(diskInfo.used_percent || 0)))}
  {@const diskColor = diskPct >= 90 ? '#ef4444' : diskPct >= 80 ? '#f97316' : diskPct >= 60 ? '#eab308' : 'var(--accent)'}
  {@const freeBytes = Math.max(0, diskInfo.total_bytes - diskInfo.used_bytes)}
  {@const ringR = 6.5}
  {@const ringC = 2 * Math.PI * ringR}
  <div
    data-disk-usage="true"
    title={`${fmtSize(diskInfo.used_bytes)} / ${fmtSize(diskInfo.total_bytes)} (${diskPct}%) · ${appStore.lang === 'en' ? 'Free' : '可用'} ${fmtSize(freeBytes)}`}
    class="glass-panel k-kb-hide pointer-events-none fixed z-10 flex items-center gap-2 rounded-lg px-2.5 py-1.5 text-[10.5px] leading-none tabular-nums opacity-85 transition-opacity duration-150 select-none bottom-[calc(0.85rem+env(safe-area-inset-bottom,0px))]"
    style="right: calc(0.85rem + env(safe-area-inset-right, 0px));"
  >
    <svg viewBox="0 0 18 18" width="16" height="16" class="-rotate-90 shrink-0">
      <circle cx="9" cy="9" r={ringR} fill="none" stroke="currentColor" stroke-opacity="0.14" stroke-width="2.2" />
      <circle
        cx="9"
        cy="9"
        r={ringR}
        fill="none"
        stroke={diskColor}
        stroke-width="2.2"
        stroke-linecap="round"
        stroke-dasharray={ringC}
        stroke-dashoffset={ringC * (1 - Math.max(3, diskPct) / 100)}
      />
    </svg>
    <span class="whitespace-nowrap font-medium opacity-85">{fmtSize(diskInfo.used_bytes)}</span>
    <span class="opacity-35">/</span>
    <span class="whitespace-nowrap opacity-60">{fmtSize(diskInfo.total_bytes)}</span>
    <span class="hidden rounded-full bg-black/6 px-1.5 py-0.5 text-[9.5px] font-semibold opacity-75 sm:inline dark:bg-white/10">{diskPct}%</span>
  </div>
{/if}

<!-- 桌面鼠标框选半透明选框 -->
{#if marqueeBox}
  <div
    class="pointer-events-none fixed z-30 rounded-lg border-[1.5px] border-[var(--accent)] bg-[var(--accent-15)]"
    style="left: {marqueeBox.left}px; top: {marqueeBox.top}px; width: {marqueeBox.width}px; height: {marqueeBox.height}px;"
  ></div>
{/if}

<!-- 底部多选浮岛 -->
{#if selectMode && visibleSelectedPaths.length > 0}
  <div class="k-kb-hide fixed inset-x-3 sm:inset-x-4 z-[46] mx-auto max-w-md transition-opacity duration-150 bottom-[calc(1rem+env(safe-area-inset-bottom,0px))]">
    {#if moreActionOpen && !isReadonly}
      <div role="menu" tabindex="-1" onclick={(e) => e.stopPropagation()} onkeydown={(e) => { if (e.key === 'Escape') { e.preventDefault(); closePopovers(); } e.stopPropagation(); }} class="glass-float k-anim-menu mb-2 ml-auto w-44 divide-y divide-black/6 overflow-hidden rounded-2xl text-xs dark:divide-white/8">
        {#if visibleSelectedPaths.length === 1}
          <button onclick={() => { closePopovers(); renamePath(visibleSelectedPaths[0]); }} class="w-full px-4 py-2.5 text-left transition hover:bg-black/5 dark:hover:bg-white/8">{appStore.t('common.rename')}</button>
        {/if}
        <button onclick={() => { closePopovers(); stageClipboard('copy', [...visibleSelectedPaths]); }} class="w-full px-4 py-2.5 text-left transition hover:bg-black/5 dark:hover:bg-white/8">{appStore.t('fs.copyTo')}</button>
        <button onclick={() => { closePopovers(); stageClipboard('move', [...visibleSelectedPaths]); }} class="w-full px-4 py-2.5 text-left transition hover:bg-black/5 dark:hover:bg-white/8">{appStore.t('fs.moveTo')}</button>
        <button onclick={() => { closePopovers(); batchCompress([...visibleSelectedPaths]); }} class="w-full px-4 py-2.5 text-left transition hover:bg-black/5 dark:hover:bg-white/8">{appStore.t('fs.compressZip')}</button>
        <button onclick={() => openProperties([...visibleSelectedPaths])} class="w-full px-4 py-2.5 text-left transition hover:bg-black/5 dark:hover:bg-white/8">{appStore.t('fs.properties')}</button>
      </div>
    {/if}
    <div class="glass-float k-anim-rise flex h-12 items-center justify-around rounded-full px-1.5 sm:px-2 text-xs font-medium">
      <button
        type="button"
        onclick={exitSelectMode}
        class="k-tap hidden h-8 w-8 shrink-0 items-center justify-center rounded-full opacity-65 hover:bg-black/8 hover:opacity-100 md:flex dark:hover:bg-white/10"
        title={appStore.t('common.cancel')}
        aria-label={appStore.t('common.cancel')}
      >
        <svg viewBox="0 0 24 24" width="15" height="15" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round"><path d="M18 6L6 18M6 6l12 12"/></svg>
      </button>
      <button onclick={() => downloadBrowserFiles([...visibleSelectedPaths])} class="k-pill k-tap h-8 rounded-full px-2.5 sm:px-3 hover:bg-black/8 dark:hover:bg-white/10">{appStore.t('office.download')}</button>
      <button onclick={() => batchShare([...visibleSelectedPaths])} class="k-pill k-tap h-8 rounded-full px-2.5 sm:px-3 hover:bg-black/8 dark:hover:bg-white/10">{appStore.t('common.share')}</button>
      {#if !isReadonly}
        <button onclick={() => askDelete([...visibleSelectedPaths])} class="k-pill k-tap h-8 rounded-full px-2.5 sm:px-3 text-red-500 hover:bg-red-500/10">{appStore.t('common.delete')}</button>
        <button onclick={(e) => { e.stopPropagation(); appStore.activePopover = moreActionOpen ? 'none' : 'more'; }} class="k-pill k-tap h-8 rounded-full px-2.5 sm:px-3 hover:bg-black/8 dark:hover:bg-white/10">{appStore.t('common.more')}</button>
      {:else}
        <button onclick={() => openProperties([...visibleSelectedPaths])} class="k-pill k-tap h-8 rounded-full px-2.5 sm:px-3 hover:bg-black/8 dark:hover:bg-white/10">{appStore.t('fs.properties')}</button>
      {/if}
    </div>
  </div>
{/if}

<!-- 底部粘贴胶囊 -->
{#if clipboard && !isReadonly && !(selectMode && visibleSelectedPaths.length > 0)}
  <div class="glass-float k-anim-rise k-kb-hide fixed inset-x-4 z-40 mx-auto flex h-12 max-w-md items-center justify-between gap-2 rounded-xl pr-2 pl-4 text-xs transition-opacity duration-150 bottom-[calc(1rem+env(safe-area-inset-bottom,0px))]">
    <span class="truncate font-medium">{clipboard.mode === 'copy' ? appStore.t('fs.pendingCopy', { n: clipboard.paths.length }) : appStore.t('fs.pendingMove', { n: clipboard.paths.length })}</span>
    <div class="flex shrink-0 items-center gap-1">
      <button onclick={() => createFolder()} class="k-pill k-tap h-8 rounded-full px-2.5 hover:bg-black/8 dark:hover:bg-white/10">{appStore.t('fs.newDir')}</button>
      <button onclick={() => (clipboard = null)} class="k-pill k-tap h-8 rounded-full px-2.5 opacity-70 hover:opacity-100">{appStore.t('common.cancel')}</button>
      <button onclick={pasteHere} class="k-pill k-tap h-8 rounded-full bg-[var(--accent)] px-4 font-medium text-white shadow">{appStore.t('common.paste')}</button>
    </div>
  </div>
{/if}

<!-- PC 右键 / 手机长按菜单（一次定位无闪烁，含「选择」入口） -->
{#if ctxMenu && appStore.activeTab === 'files'}
  {@const ctxTargets = selected.has(ctxMenu.entry.path) && visibleSelectedPaths.length > 1 ? [...visibleSelectedPaths] : [ctxMenu.entry.path]}
  <div
    role="menu"
    tabindex="-1"
    use:portal
    use:fitViewportMenu={{ x: ctxMenu.x, y: ctxMenu.y }}
    onclick={(e) => e.stopPropagation()}
    onkeydown={(e) => { if (e.key === 'Escape') { e.preventDefault(); closePopovers(); } e.stopPropagation(); }}
    style="visibility: hidden;"
    class="glass-float k-anim-menu fixed z-50 max-h-[calc(100dvh-16px)] w-48 divide-y divide-black/6 overflow-y-auto rounded-2xl py-1 text-[13px] shadow-lg dark:divide-white/8"
  >
    <div class="py-0.5">
      <button
        class="flex w-full items-center gap-2.5 px-3.5 py-2.5 text-left transition hover:bg-black/5 sm:py-2 dark:hover:bg-white/8"
        onclick={() => { const it = ctxMenu!.entry; closePopovers(); executeOpenEntry(it); }}
      >
        <svg viewBox="0 0 24 24" width="15" height="15" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round" class="opacity-70"><path d="M18 13v6a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V8a2 2 0 0 1 2-2h6"/><path d="M15 3h6v6"/><path d="M10 14L21 3"/></svg>
        <span>{ctxMenu.entry.is_dir ? appStore.t('fs.open') : appStore.t('fs.openPreview')}</span>
      </button>
      <button
        class="flex w-full items-center gap-2.5 px-3.5 py-2.5 text-left transition hover:bg-black/5 sm:py-2 dark:hover:bg-white/8"
        onclick={() => {
          const path = ctxMenu!.entry.path;
          closePopovers();
          enterSelectMode();
          const next = new Set(selected);
          next.add(path);
          selected = next;
        }}
      >
        <svg viewBox="0 0 24 24" width="15" height="15" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round" class="opacity-70"><rect x="3" y="3" width="18" height="18" rx="4"/><path d="M8.5 12.5l2.5 2.5 5-5"/></svg>
        <span>{appStore.t('fs.select')}</span>
      </button>
      <button
        class="flex w-full items-center gap-2.5 px-3.5 py-2.5 text-left transition hover:bg-black/5 sm:py-2 dark:hover:bg-white/8"
        onclick={() => downloadBrowserFiles(ctxTargets)}
      >
        <svg viewBox="0 0 24 24" width="15" height="15" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round" class="opacity-70"><path d="M21 15v4a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-4M7 10l5 5 5-5M12 15V3"/></svg>
        <span>{appStore.t('office.download')}</span>
      </button>
      <button
        class="flex w-full items-center gap-2.5 px-3.5 py-2.5 text-left transition hover:bg-black/5 sm:py-2 dark:hover:bg-white/8"
        onclick={() => batchShare(ctxTargets)}
      >
        <svg viewBox="0 0 24 24" width="15" height="15" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round" class="opacity-70"><circle cx="18" cy="5" r="3"/><circle cx="6" cy="12" r="3"/><circle cx="18" cy="19" r="3"/><path d="M8.59 13.51l6.83 3.98M15.41 6.51l-6.82 3.98"/></svg>
        <span>{appStore.t('common.share')}</span>
      </button>
    </div>
    {#if !isReadonly}
      <div class="py-0.5">
        {#if ctxTargets.length === 1}
          <button
            class="flex w-full items-center justify-between gap-2 px-3.5 py-2.5 text-left transition hover:bg-black/5 sm:py-2 dark:hover:bg-white/8"
            onclick={() => renamePath(ctxMenu!.entry.path, ctxMenu!.entry.mount)}
          >
            <span class="flex items-center gap-2.5">
              <svg viewBox="0 0 24 24" width="15" height="15" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round" class="opacity-70"><path d="M12 20h9"/><path d="M16.5 3.5a2.12 2.12 0 1 1 3 3L7 19l-4 1 1-4Z"/></svg>
              <span>{appStore.t('common.rename')}</span>
            </span>
            <span class="hidden font-mono text-[10.5px] opacity-40 sm:inline">{formatShortcut('rename', isMac)}</span>
          </button>
        {/if}
        <button
          class="flex w-full items-center justify-between gap-2 px-3.5 py-2.5 text-left transition hover:bg-black/5 sm:py-2 dark:hover:bg-white/8"
          onclick={() => stageClipboard('copy', ctxTargets, ctxMenu?.entry.mount)}
        >
          <span class="flex items-center gap-2.5">
            <svg viewBox="0 0 24 24" width="15" height="15" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round" class="opacity-70"><rect x="9" y="9" width="13" height="13" rx="2"/><path d="M5 15H4a2 2 0 0 1-2-2V4a2 2 0 0 1 2-2h9a2 2 0 0 1 2 2v1"/></svg>
            <span>{appStore.t('common.copy')}</span>
          </span>
          <span class="hidden font-mono text-[10.5px] opacity-40 sm:inline">{formatShortcut('copy', isMac)}</span>
        </button>
        <button
          class="flex w-full items-center justify-between gap-2 px-3.5 py-2.5 text-left transition hover:bg-black/5 sm:py-2 dark:hover:bg-white/8"
          onclick={() => stageClipboard('move', ctxTargets, ctxMenu?.entry.mount)}
        >
          <span class="flex items-center gap-2.5">
            <svg viewBox="0 0 24 24" width="15" height="15" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round" class="opacity-70"><path d="M5 12h14M13 5l7 7-7 7"/></svg>
            <span>{appStore.t('common.move')}</span>
          </span>
          <span class="hidden font-mono text-[10.5px] opacity-40 sm:inline">{formatShortcut('cut', isMac)}</span>
        </button>
        <button
          class="flex w-full items-center gap-2.5 px-3.5 py-2.5 text-left transition hover:bg-black/5 sm:py-2 dark:hover:bg-white/8"
          onclick={() => batchCompress(ctxTargets, ctxMenu?.entry.mount)}
        >
          <svg viewBox="0 0 24 24" width="15" height="15" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round" class="opacity-70"><path d="M21 8v13H3V8"/><path d="M1 3h22v5H1z"/><path d="M10 12h4"/></svg>
          <span>{appStore.t('fs.compressZip')}</span>
        </button>
      </div>
      <div class="py-0.5">
        <button
          class="flex w-full items-center justify-between gap-2 px-3.5 py-2.5 text-left text-red-500 transition hover:bg-red-500/10 sm:py-2"
          onclick={() => askDelete(ctxTargets, ctxMenu?.entry.mount)}
        >
          <span class="flex items-center gap-2.5">
            <svg viewBox="0 0 24 24" width="15" height="15" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round"><path d="M3 6h18"/><path d="M8 6V4h8v2"/><path d="M19 6l-1 14a2 2 0 0 1-2 2H8a2 2 0 0 1-2-2L5 6"/></svg>
            <span>{appStore.t('common.delete')}</span>
          </span>
          <span class="hidden font-mono text-[10.5px] opacity-60 sm:inline">{formatShortcut('delete', isMac)}</span>
        </button>
      </div>
    {/if}
    <div class="py-0.5">
      <button
        data-ctx-action="properties"
        class="flex w-full items-center justify-between gap-2 px-3.5 py-2.5 text-left transition hover:bg-black/5 sm:py-2 dark:hover:bg-white/8"
        onclick={() => openProperties(ctxTargets, ctxMenu?.entry.mount)}
      >
        <span class="flex items-center gap-2.5">
          <svg viewBox="0 0 24 24" width="15" height="15" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round" class="opacity-70"><circle cx="12" cy="12" r="10"/><path d="M12 16v-4"/><path d="M12 8h.01"/></svg>
          <span>{appStore.t('fs.properties')}</span>
        </span>
        <span class="hidden font-mono text-[10.5px] opacity-40 sm:inline">{formatShortcut('properties', isMac)}</span>
      </button>
    </div>
  </div>
{/if}

<!-- PC 桌面端空白处右键菜单（简洁桌面资源管理器风格，触屏长按不触发） -->
{#if blankCtxMenu && appStore.activeTab === 'files'}
  <!-- svelte-ignore a11y_no_static_element_interactions -->
  <!-- svelte-ignore a11y_click_events_have_key_events -->
  <div
    use:portal
    use:fitViewportMenu={{ x: blankCtxMenu.x, y: blankCtxMenu.y }}
    onclick={(e) => e.stopPropagation()}
    oncontextmenu={(e) => e.preventDefault()}
    class="glass-float k-anim-menu fixed z-[65] max-h-[calc(100dvh-16px)] w-56 divide-y divide-black/6 overflow-y-auto rounded-2xl py-1 text-[12.5px] shadow-lg dark:divide-white/8"
  >
    <div class="py-0.5">
      <button
        class="flex w-full items-center justify-between px-3.5 py-2 text-left transition hover:bg-black/5 dark:hover:bg-white/8"
        onclick={() => { closePopovers(); refreshCurrent(); }}
      >
        <span class="flex items-center gap-2">
          <svg viewBox="0 0 24 24" width="14" height="14" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round" class="opacity-70"><path d="M21 12a9 9 0 1 1-2.64-6.36L21 8"/><path d="M21 3v5h-5"/></svg>
          <span>{appStore.t('common.refresh')}</span>
        </span>
        <span class="text-[11px] opacity-40">F5</span>
      </button>
      {#if appStore.currentPath}
        <button
          class="flex w-full items-center justify-between px-3.5 py-2 text-left transition hover:bg-black/5 dark:hover:bg-white/8"
          onclick={() => { closePopovers(); goUp(); }}
        >
          <span class="flex items-center gap-2">
            <svg viewBox="0 0 24 24" width="14" height="14" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round" class="opacity-70"><path d="M19 12H5M12 19l-7-7 7-7"/></svg>
            <span>{appStore.t('fs.parentDir')}</span>
          </span>
          <span class="font-mono text-[10.5px] opacity-40">{formatShortcut('parent', isMac)}</span>
        </button>
      {/if}
    </div>

    {#if !isReadonly}
      <div class="py-0.5">
        {#if clipboard}
          <button
            class="flex w-full items-center justify-between gap-2 px-3.5 py-2 text-left font-medium text-[var(--accent)] transition hover:bg-black/5 dark:hover:bg-white/8"
            onclick={() => { closePopovers(); pasteHere(); }}
          >
            <span class="flex items-center gap-2">
              <svg viewBox="0 0 24 24" width="14" height="14" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round"><path d="M16 4h2a2 2 0 0 1 2 2v14a2 2 0 0 1-2 2H6a2 2 0 0 1-2-2V6a2 2 0 0 1 2-2h2"/><rect x="8" y="2" width="8" height="4" rx="1"/></svg>
              <span>{appStore.t('fs.pasteCount', { n: clipboard.paths.length })}</span>
            </span>
            <span class="font-mono text-[10.5px] opacity-60">{formatShortcut('paste', isMac)}</span>
          </button>
        {/if}
        <button class="flex w-full items-center gap-2 px-3.5 py-2 text-left transition hover:bg-black/5 dark:hover:bg-white/8" onclick={() => { closePopovers(); uploadInput?.click(); }}>
          <svg viewBox="0 0 24 24" width="14" height="14" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round" class="opacity-70"><path d="M21 15v4a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-4M17 8l-5-5-5 5M12 3v12"/></svg>
          <span>{appStore.t('fs.uploadFile')}</span>
        </button>
        <button class="flex w-full items-center gap-2 px-3.5 py-2 text-left transition hover:bg-black/5 dark:hover:bg-white/8" onclick={() => { closePopovers(); folderUploadInput?.click(); }}>
          <svg viewBox="0 0 24 24" width="14" height="14" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round" class="opacity-70"><path d="M3 7a2 2 0 0 1 2-2h4l2 2h8a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V7z"/><path d="M12 16v-5M9.5 13.5L12 11l2.5 2.5"/></svg>
          <span>{appStore.t('fs.uploadFolder')}</span>
        </button>
        <button class="flex w-full items-center gap-2 px-3.5 py-2 text-left transition hover:bg-black/5 dark:hover:bg-white/8" onclick={createFile}>
          <svg viewBox="0 0 24 24" width="14" height="14" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round" class="opacity-70"><path d="M14 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V8z"/><path d="M14 2v6h6M12 12v6M9 15h6"/></svg>
          <span>{appStore.t('fs.newFile')}</span>
        </button>
        <button class="flex w-full items-center justify-between gap-2 px-3.5 py-2 text-left transition hover:bg-black/5 dark:hover:bg-white/8" onclick={createFolder}>
          <span class="flex items-center gap-2">
            <svg viewBox="0 0 24 24" width="14" height="14" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round" class="opacity-70"><path d="M3 7a2 2 0 0 1 2-2h4l2 2h8a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V7z"/><path d="M12 11v6M9 14h6"/></svg>
            <span>{appStore.t('fs.newFolder')}</span>
          </span>
          <span class="font-mono text-[10.5px] opacity-40">{formatShortcut('newFolder', isMac)}</span>
        </button>
      </div>
    {/if}

    <div class="space-y-1.5 px-3 py-2">
      <div class="grid grid-cols-2 gap-1 rounded-lg bg-black/5 p-0.5 text-[11.5px] dark:bg-white/8">
        <button
          class="rounded-md py-1 text-center transition {viewMode === 'grid' ? 'bg-[var(--surface-card)] font-medium shadow-xs' : 'opacity-65 hover:opacity-100'}"
          onclick={() => { setViewMode('grid'); closePopovers(); }}
        >{appStore.t('fs.gridView')}</button>
        <button
          class="rounded-md py-1 text-center transition {viewMode === 'list' ? 'bg-[var(--surface-card)] font-medium shadow-xs' : 'opacity-65 hover:opacity-100'}"
          onclick={() => { setViewMode('list'); closePopovers(); }}
        >{appStore.t('fs.listView')}</button>
      </div>
      <div class="grid grid-cols-3 gap-1 text-[11px]">
        {#each [['name', appStore.t('fs.colName')], ['mtime', appStore.t('fs.sortTimeShort')], ['size', appStore.t('fs.sortSizeShort')]] as [k, lbl]}
          <button
            class="rounded-md py-1 text-center transition {sortBy === k ? 'bg-[var(--accent-15)] font-medium text-[var(--accent)]' : 'bg-black/5 opacity-75 hover:opacity-100 dark:bg-white/8'}"
            onclick={() => { toggleSort(k as SortKey); closePopovers(); }}
          >{lbl}{sortBy === k ? (sortDesc ? '↓' : '↑') : ''}</button>
        {/each}
      </div>
    </div>

    {#if sortedEntries.length > 0}
      <div class="py-0.5">
        <button
          class="flex w-full items-center justify-between px-3.5 py-2 text-left transition hover:bg-black/5 dark:hover:bg-white/8"
          onclick={() => {
            closePopovers();
            enterSelectMode();
            selected = new Set(sortedEntries.map((it) => it.path));
          }}
        >
          <span>{appStore.t('common.selectAll')}</span>
          <span class="font-mono text-[10.5px] opacity-40">{formatShortcut('selectAll', isMac)}</span>
        </button>
      </div>
    {/if}
  </div>
{/if}

<!-- 输入弹窗（防拖出误关） -->
{#if inputModal && appStore.activeTab === 'files'}
  <div use:portal use:backdropClose={() => { if (!inputModal?.busy) inputModal = null; }} class="k-anim-backdrop fixed inset-0 z-50 flex items-center justify-center bg-black/55 p-4">
    <form
      onsubmit={submitInputModal}
      class="glass-float k-anim-sheet w-full max-w-sm space-y-3.5 rounded-xl p-5 text-xs shadow-lg"
    >
      <div class="flex items-center justify-between gap-2">
        <span class="text-[15px] font-semibold">{inputModal.title}</span>
        <button
          type="button"
          disabled={inputModal.busy}
          onclick={() => (inputModal = null)}
          class="k-tap flex h-8 w-8 shrink-0 items-center justify-center rounded-full bg-black/6 hover:bg-black/10 disabled:opacity-40 dark:bg-white/10 dark:hover:bg-white/15"
          title={appStore.t('common.close')}
          aria-label={appStore.t('common.close')}
        >
          <svg viewBox="0 0 24 24" width="16" height="16" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round"><path d="M18 6L6 18M6 6l12 12" /></svg>
        </button>
      </div>
      <!-- svelte-ignore a11y_autofocus -->
      <input
        autofocus
        disabled={inputModal.busy}
        bind:value={inputModal.value}
        placeholder={inputModal.placeholder}
        class="k-input w-full rounded-xl px-3 py-2 text-sm disabled:opacity-60"
      />
      <div class="flex justify-end gap-2">
        <button type="button" disabled={inputModal.busy} onclick={() => (inputModal = null)} class="k-pill k-tap h-8 rounded-full px-4 opacity-70 hover:opacity-100 disabled:opacity-40">{appStore.t('common.cancel')}</button>
        <button type="submit" disabled={inputModal.busy} class="k-pill k-tap h-8 rounded-full bg-[var(--accent)] px-4 font-medium text-white shadow disabled:opacity-50">{inputModal.confirmText}</button>
      </div>
    </form>
  </div>
{/if}

<!-- 文件 / 文件夹 / 多选属性弹窗（含隐藏开关，仅授权读写账号与管理员可见） -->
{#if propsModal && appStore.activeTab === 'files'}
  <div use:portal use:backdropClose={() => (propsModal = null)} class="k-anim-backdrop fixed inset-0 z-50 flex items-center justify-center bg-black/55 p-4">
    <div class="glass-float k-anim-sheet max-h-[88dvh] w-full max-w-md space-y-4 overflow-y-auto rounded-xl p-5 text-xs shadow-lg">
      <div class="flex items-center justify-between gap-2">
        <span class="truncate text-[15px] font-semibold">{appStore.t('fs.properties')}</span>
        <button
          type="button"
          onclick={() => (propsModal = null)}
          class="k-tap flex h-8 w-8 shrink-0 items-center justify-center rounded-full bg-black/6 hover:bg-black/10 dark:bg-white/10 dark:hover:bg-white/15"
          title={appStore.t('common.close')}
          aria-label={appStore.t('common.close')}
        >
          <svg viewBox="0 0 24 24" width="16" height="16" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round"><path d="M18 6L6 18M6 6l12 12" /></svg>
        </button>
      </div>

      {#if propsModal.loading}
        <div class="flex min-h-[220px] items-center justify-center opacity-65">{appStore.t('fs.propsLoading')}</div>
      {:else if propsModal.error}
        <div class="rounded-2xl bg-red-500/10 p-3 text-red-500">{propsModal.error}</div>
      {:else if propsModal.data}
        {@const info = propsModal.data}
        <!-- 顶部名称与图标概览 -->
        <div class="flex items-center gap-3 rounded-2xl bg-black/[0.03] p-3 dark:bg-white/[0.04]">
          {#if info.kind === 'multi'}
            <div class="flex h-11 w-11 shrink-0 items-center justify-center rounded-xl bg-[var(--accent-15)] text-[var(--accent)]">
              <svg viewBox="0 0 24 24" width="22" height="22" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round"><rect x="3" y="3" width="8" height="8" rx="2"/><rect x="13" y="3" width="8" height="8" rx="2"/><rect x="3" y="13" width="8" height="8" rx="2"/><rect x="13" y="13" width="8" height="8" rx="2"/></svg>
            </div>
            <div class="min-w-0 flex-1">
              <div class="truncate text-sm font-semibold">{appStore.t('fs.propsSelectedDetail', { n: info.item_count ?? 0, files: info.selected_files ?? 0, dirs: info.selected_dirs ?? 0 })}</div>
              {#if info.names && info.names.length > 0}
                <div class="mt-0.5 truncate text-[11px] opacity-60">{info.names.join(', ')}{(info.item_count ?? 0) > info.names.length ? ' ...' : ''}</div>
              {/if}
            </div>
          {:else}
            <FileIcon isDir={info.kind === 'dir'} name={info.name || ''} mime={info.mime || ''} pack={appStore.ui.icon_pack} size="md" />
            <div class="min-w-0 flex-1">
              <div class="break-all text-sm font-semibold">{info.name}</div>
              <div class="mt-0.5 text-[11px] opacity-60">
                {info.kind === 'dir' ? appStore.t('fs.propsTypeFolder') : (info.ext ? `${info.ext.toUpperCase()} · ${info.mime}` : (info.mime || appStore.t('fs.propsTypeFile')))}
              </div>
            </div>
          {/if}
        </div>

        <!-- 详细属性键值对 -->
        <div class="divide-y divide-black/6 rounded-2xl border border-black/8 dark:divide-white/8 dark:border-white/10">
          <div class="flex items-center justify-between gap-3 px-3.5 py-2.5">
            <span class="shrink-0 opacity-60">{appStore.t('fs.propsType')}</span>
            <span class="truncate text-right font-medium">
              {info.kind === 'dir' ? appStore.t('fs.propsTypeFolder') : info.kind === 'multi' ? appStore.t('fs.propsTypeMulti') : (info.ext ? `${info.ext.toUpperCase()} ${appStore.t('fs.propsTypeFile')}` : appStore.t('fs.propsTypeFile'))}
            </span>
          </div>
          <div class="flex items-center justify-between gap-3 px-3.5 py-2.5">
            <span class="shrink-0 opacity-60">{appStore.t('fs.propsLocation')}</span>
            <span class="truncate text-right font-mono text-[11.5px] opacity-85" title={info.parent_dir}>{info.parent_dir}</span>
          </div>
          <div class="flex items-center justify-between gap-3 px-3.5 py-2.5">
            <span class="shrink-0 opacity-60">{info.kind === 'file' ? appStore.t('fs.propsSize') : appStore.t('fs.propsTotalSize')}</span>
            <span class="text-right font-medium tabular-nums">
              {fmtSize(info.size)}{info.truncated ? '+' : ''}
              <span class="ml-1 text-[11px] font-normal opacity-55">({info.size.toLocaleString()} B)</span>
            </span>
          </div>
          {#if info.kind === 'dir' || info.kind === 'multi'}
            <div class="flex items-center justify-between gap-3 px-3.5 py-2.5">
              <span class="shrink-0 opacity-60">{appStore.t('fs.propsContains')}</span>
              <span class="text-right font-medium tabular-nums">
                {appStore.t('fs.propsContainsDetail', { files: info.file_count ?? 0, dirs: info.dir_count ?? 0 })}{info.truncated ? '+' : ''}
              </span>
            </div>
          {/if}
          {#if info.mtime}
            <div class="flex items-center justify-between gap-3 px-3.5 py-2.5">
              <span class="shrink-0 opacity-60">{appStore.t('fs.propsModified')}</span>
              <span class="text-right tabular-nums opacity-85">{fmtTime(info.mtime)}</span>
            </div>
          {/if}
          {#if info.ctime}
            <div class="flex items-center justify-between gap-3 px-3.5 py-2.5">
              <span class="shrink-0 opacity-60">{appStore.t('fs.propsCreated')}</span>
              <span class="text-right tabular-nums opacity-85">{fmtTime(info.ctime)}</span>
            </div>
          {/if}
          <div class="flex items-center justify-between gap-3 px-3.5 py-2.5">
            <span class="shrink-0 opacity-60">{appStore.t('fs.propsPerm')}</span>
            <span class="text-right font-medium">{info.readonly ? appStore.t('settings.permReadonly') : appStore.t('settings.permReadWrite')}</span>
          </div>
        </div>

        {#if info.kind === 'file' && info.media}
          {@const m = info.media}
          {#if m.kind === 'image'}
            <div class="space-y-1.5" data-props-section="image">
              <div class="px-1 text-[11px] font-medium opacity-55">{appStore.t('fs.propsSectionImage')}</div>
              <div class="divide-y divide-black/6 rounded-2xl border border-black/8 dark:divide-white/8 dark:border-white/10">
                {#if m.width && m.height}
                  <div class="flex items-center justify-between gap-3 px-3.5 py-2.5">
                    <span class="shrink-0 opacity-60">{appStore.t('fs.propsResolution')}</span>
                    <span class="text-right font-medium tabular-nums">{fmtImageResolution(m.width, m.height)}</span>
                  </div>
                {/if}
                {#if m.image_format}
                  <div class="flex items-center justify-between gap-3 px-3.5 py-2.5">
                    <span class="shrink-0 opacity-60">{appStore.t('fs.propsImageFormat')}</span>
                    <span class="text-right font-medium">{m.image_format}</span>
                  </div>
                {/if}
                {#if m.color_space}
                  <div class="flex items-center justify-between gap-3 px-3.5 py-2.5">
                    <span class="shrink-0 opacity-60">{appStore.t('fs.propsColorSpace')}</span>
                    <span class="truncate text-right font-medium">{m.color_space}</span>
                  </div>
                {/if}
                {#if m.frames && m.frames > 1}
                  <div class="flex items-center justify-between gap-3 px-3.5 py-2.5">
                    <span class="shrink-0 opacity-60">{appStore.t('fs.propsFrames')}</span>
                    <span class="text-right font-medium tabular-nums">{m.frames}</span>
                  </div>
                {/if}
                {#if m.camera}
                  <div class="flex items-center justify-between gap-3 px-3.5 py-2.5">
                    <span class="shrink-0 opacity-60">{appStore.t('fs.propsCamera')}</span>
                    <span class="truncate text-right font-medium">{m.camera}</span>
                  </div>
                {/if}
                {#if m.date_taken}
                  <div class="flex items-center justify-between gap-3 px-3.5 py-2.5">
                    <span class="shrink-0 opacity-60">{appStore.t('fs.propsDateTaken')}</span>
                    <span class="truncate text-right tabular-nums opacity-85">{m.date_taken}</span>
                  </div>
                {/if}
              </div>
            </div>
          {:else if m.kind === 'audio'}
            <div class="space-y-1.5" data-props-section="audio">
              <div class="px-1 text-[11px] font-medium opacity-55">{appStore.t('fs.propsSectionAudio')}</div>
              <div class="divide-y divide-black/6 rounded-2xl border border-black/8 dark:divide-white/8 dark:border-white/10">
                {#if m.duration_sec}
                  <div class="flex items-center justify-between gap-3 px-3.5 py-2.5">
                    <span class="shrink-0 opacity-60">{appStore.t('fs.propsDuration')}</span>
                    <span class="text-right font-medium tabular-nums">{fmtMediaDuration(m.duration_sec)}</span>
                  </div>
                {/if}
                {#if m.audio_codec}
                  <div class="flex items-center justify-between gap-3 px-3.5 py-2.5">
                    <span class="shrink-0 opacity-60">{appStore.t('fs.propsAudioCodec')}</span>
                    <span class="truncate text-right font-medium">
                      {[
                        m.audio_codec,
                        fmtAudioChannels(m.audio_channels),
                        m.audio_sample_rate ? `${(m.audio_sample_rate / 1000).toFixed(m.audio_sample_rate % 1000 === 0 ? 0 : 1)} kHz` : ''
                      ].filter(Boolean).join(' · ')}
                    </span>
                  </div>
                {/if}
                {#if m.bit_rate}
                  <div class="flex items-center justify-between gap-3 px-3.5 py-2.5">
                    <span class="shrink-0 opacity-60">{appStore.t('fs.propsBitrate')}</span>
                    <span class="text-right font-medium tabular-nums">{fmtBitrate(m.bit_rate)}</span>
                  </div>
                {/if}
                {#if m.title}
                  <div class="flex items-center justify-between gap-3 px-3.5 py-2.5">
                    <span class="shrink-0 opacity-60">{appStore.t('fs.propsAudioTitle')}</span>
                    <span class="truncate text-right font-medium">{m.title}</span>
                  </div>
                {/if}
                {#if m.artist}
                  <div class="flex items-center justify-between gap-3 px-3.5 py-2.5">
                    <span class="shrink-0 opacity-60">{appStore.t('fs.propsAudioArtist')}</span>
                    <span class="truncate text-right font-medium">{m.artist}</span>
                  </div>
                {/if}
                {#if m.album}
                  <div class="flex items-center justify-between gap-3 px-3.5 py-2.5">
                    <span class="shrink-0 opacity-60">{appStore.t('fs.propsAudioAlbum')}</span>
                    <span class="truncate text-right font-medium">{m.album}</span>
                  </div>
                {/if}
                {#if m.container}
                  <div class="flex items-center justify-between gap-3 px-3.5 py-2.5">
                    <span class="shrink-0 opacity-60">{appStore.t('fs.propsContainer')}</span>
                    <span class="truncate text-right opacity-85" title={m.container}>{m.container}</span>
                  </div>
                {/if}
              </div>
            </div>
          {:else}
            <div class="space-y-1.5" data-props-section="video">
              <div class="px-1 text-[11px] font-medium opacity-55">{appStore.t('fs.propsSectionVideo')}</div>
              <div class="divide-y divide-black/6 rounded-2xl border border-black/8 dark:divide-white/8 dark:border-white/10">
                {#if m.width && m.height}
                  <div class="flex items-center justify-between gap-3 px-3.5 py-2.5">
                    <span class="shrink-0 opacity-60">{appStore.t('fs.propsResolution')}</span>
                    <span class="text-right font-medium tabular-nums">
                      {m.width} × {m.height}{#if m.fps} · {m.fps} fps{/if}
                    </span>
                  </div>
                {/if}
                {#if m.duration_sec}
                  <div class="flex items-center justify-between gap-3 px-3.5 py-2.5">
                    <span class="shrink-0 opacity-60">{appStore.t('fs.propsDuration')}</span>
                    <span class="text-right font-medium tabular-nums">{fmtMediaDuration(m.duration_sec)}</span>
                  </div>
                {/if}
                {#if m.bit_rate}
                  <div class="flex items-center justify-between gap-3 px-3.5 py-2.5">
                    <span class="shrink-0 opacity-60">{appStore.t('fs.propsBitrate')}</span>
                    <span class="text-right font-medium tabular-nums">{fmtBitrate(m.bit_rate)}</span>
                  </div>
                {/if}
                {#if m.video_codec}
                  <div class="flex items-center justify-between gap-3 px-3.5 py-2.5">
                    <span class="shrink-0 opacity-60">{appStore.t('fs.propsVideoCodec')}</span>
                    <span class="truncate text-right font-medium">
                      {[m.video_codec, m.video_profile, m.pix_fmt].filter(Boolean).join(' · ')}
                    </span>
                  </div>
                {/if}
                {#if m.audio_codec}
                  <div class="flex items-center justify-between gap-3 px-3.5 py-2.5">
                    <span class="shrink-0 opacity-60">{appStore.t('fs.propsAudioCodec')}</span>
                    <span class="truncate text-right font-medium">
                      {[
                        m.audio_codec,
                        fmtAudioChannels(m.audio_channels),
                        m.audio_sample_rate ? `${(m.audio_sample_rate / 1000).toFixed(m.audio_sample_rate % 1000 === 0 ? 0 : 1)} kHz` : ''
                      ].filter(Boolean).join(' · ')}
                    </span>
                  </div>
                {/if}
                {#if (m.audio_tracks ?? 0) > 1 || (m.subtitle_tracks ?? 0) > 0}
                  <div class="flex items-center justify-between gap-3 px-3.5 py-2.5">
                    <span class="shrink-0 opacity-60">{appStore.t('fs.propsTracks')}</span>
                    <span class="text-right font-medium tabular-nums">{m.audio_tracks ?? 0} / {m.subtitle_tracks ?? 0}</span>
                  </div>
                {/if}
                {#if m.container}
                  <div class="flex items-center justify-between gap-3 px-3.5 py-2.5">
                    <span class="shrink-0 opacity-60">{appStore.t('fs.propsContainer')}</span>
                    <span class="truncate text-right opacity-85" title={m.container}>{m.container}</span>
                  </div>
                {/if}
              </div>
            </div>
          {/if}
        {/if}

        {#if info.kind === 'file' && info.archive}
          {@const a = info.archive}
          <div class="space-y-1.5" data-props-section="archive">
            <div class="px-1 text-[11px] font-medium opacity-55">{appStore.t('fs.propsSectionArchive')}</div>
            <div class="divide-y divide-black/6 rounded-2xl border border-black/8 dark:divide-white/8 dark:border-white/10">
              <div class="flex items-center justify-between gap-3 px-3.5 py-2.5">
                <span class="shrink-0 opacity-60">{appStore.t('fs.propsArchiveFormat')}</span>
                <span class="text-right font-medium">{a.format}</span>
              </div>
              <div class="flex items-center justify-between gap-3 px-3.5 py-2.5">
                <span class="shrink-0 opacity-60">{appStore.t('fs.propsArchiveEntries')}</span>
                <span class="text-right font-medium tabular-nums">{a.entry_count.toLocaleString()}</span>
              </div>
              {#if a.uncompressed_size > 0}
                <div class="flex items-center justify-between gap-3 px-3.5 py-2.5">
                  <span class="shrink-0 opacity-60">{appStore.t('fs.propsArchiveUnpacked')}</span>
                  <span class="text-right font-medium tabular-nums">{fmtSize(a.uncompressed_size)}</span>
                </div>
              {/if}
              {#if a.compression_ratio !== undefined && a.compression_ratio !== null}
                <div class="flex items-center justify-between gap-3 px-3.5 py-2.5">
                  <span class="shrink-0 opacity-60">{appStore.t('fs.propsArchiveRatio')}</span>
                  <span class="text-right font-medium tabular-nums">{a.compression_ratio}%</span>
                </div>
              {/if}
              <div class="flex items-center justify-between gap-3 px-3.5 py-2.5">
                <span class="shrink-0 opacity-60">{appStore.t('fs.propsArchiveEncrypted')}</span>
                <span class="text-right font-medium">{a.encrypted ? appStore.t('fs.propsEncryptedYes') : appStore.t('fs.propsEncryptedNo')}</span>
              </div>
            </div>
          </div>
        {/if}

        {#if info.kind === 'file' && info.doc}
          {@const d = info.doc}
          <div class="space-y-1.5">
            <div class="px-1 text-[11px] font-medium opacity-55">{appStore.t('fs.propsSectionDoc')}</div>
            <div class="divide-y divide-black/6 rounded-2xl border border-black/8 dark:divide-white/8 dark:border-white/10">
              {#if d.kind === 'pdf' && d.pages !== undefined}
                <div class="flex items-center justify-between gap-3 px-3.5 py-2.5">
                  <span class="shrink-0 opacity-60">{appStore.t('fs.propsPages')}</span>
                  <span class="text-right font-medium tabular-nums">{d.pages.toLocaleString()}</span>
                </div>
              {:else if d.kind === 'office'}
                {#if d.format}
                  <div class="flex items-center justify-between gap-3 px-3.5 py-2.5">
                    <span class="shrink-0 opacity-60">{appStore.t('fs.propsDocFormat')}</span>
                    <span class="text-right font-medium">{d.format}</span>
                  </div>
                {/if}
                {#if d.slides !== undefined}
                  <div class="flex items-center justify-between gap-3 px-3.5 py-2.5">
                    <span class="shrink-0 opacity-60">{appStore.t('fs.propsSlides')}</span>
                    <span class="text-right font-medium tabular-nums">{d.slides.toLocaleString()}</span>
                  </div>
                {/if}
                {#if d.sheets !== undefined}
                  <div class="flex items-center justify-between gap-3 px-3.5 py-2.5">
                    <span class="shrink-0 opacity-60">{appStore.t('fs.propsSheets')}</span>
                    <span class="text-right font-medium tabular-nums">{d.sheets.toLocaleString()}</span>
                  </div>
                {/if}
              {:else if d.kind === 'text'}
                {#if d.lines !== undefined}
                  <div class="flex items-center justify-between gap-3 px-3.5 py-2.5">
                    <span class="shrink-0 opacity-60">{appStore.t('fs.propsLines')}</span>
                    <span class="text-right font-medium tabular-nums">{d.lines.toLocaleString()}</span>
                  </div>
                {/if}
                {#if d.chars !== undefined}
                  <div class="flex items-center justify-between gap-3 px-3.5 py-2.5">
                    <span class="shrink-0 opacity-60">{appStore.t('fs.propsChars')}</span>
                    <span class="text-right font-medium tabular-nums">{d.chars.toLocaleString()}</span>
                  </div>
                {/if}
                {#if d.encoding}
                  <div class="flex items-center justify-between gap-3 px-3.5 py-2.5">
                    <span class="shrink-0 opacity-60">{appStore.t('fs.propsEncoding')}</span>
                    <span class="text-right font-mono text-[11.5px] opacity-85">{d.encoding}</span>
                  </div>
                {/if}
              {/if}
            </div>
          </div>
        {/if}

        {#if info.truncated}
          <p class="text-[11px] opacity-55">{appStore.t('fs.propsTruncatedNote')}</p>
        {/if}

        <!-- 隐藏文件/文件夹开关（仅管理员与授权的普通读写账号可见，只读账号绝不显示） -->
        {#if info.can_toggle_hidden}
          {@const isChecked = info.kind === 'multi' ? Boolean(info.all_hidden) : Boolean(info.is_hidden)}
          <div class="flex items-center justify-between gap-3 rounded-2xl border border-black/8 bg-black/[0.02] px-3.5 py-3 dark:border-white/10 dark:bg-white/[0.03]">
            <div class="min-w-0">
              <div class="text-[13px] font-medium">{appStore.t('fs.propsHideLabel')}</div>
              <div class="mt-0.5 text-[11px] opacity-60">
                {info.kind === 'file'
                  ? appStore.t('fs.propsHideFileDesc')
                  : info.kind === 'dir'
                    ? appStore.t('fs.propsHideDirDesc')
                    : appStore.t('fs.propsHideMultiDesc', { n: info.item_count ?? 0 })}
              </div>
            </div>
            <button
              type="button"
              role="switch"
              data-props-hidden-switch="true"
              aria-label={appStore.t('fs.propsHiddenAttr')}
              aria-checked={isChecked}
              disabled={propsModal.togglingHidden}
              onclick={togglePropsHidden}
              class="k-tap relative inline-flex h-6 w-11 shrink-0 items-center rounded-full transition disabled:opacity-50 {isChecked ? 'bg-[var(--accent)]' : 'bg-black/18 dark:bg-white/20'}"
            >
              <span class="inline-block h-4.5 w-4.5 rounded-full bg-white shadow transition-transform {isChecked ? 'translate-x-5.5' : 'translate-x-1'}"></span>
            </button>
          </div>
        {/if}
      {/if}

      <div class="flex justify-end">
        <button type="button" onclick={() => (propsModal = null)} class="k-pill k-tap h-8 rounded-full bg-black/6 px-5 font-medium hover:bg-black/10 dark:bg-white/10 dark:hover:bg-white/15">{appStore.t('common.close')}</button>
      </div>
    </div>
  </div>
{/if}

<!-- 删除确认弹窗 -->
{#if deleteModal && appStore.activeTab === 'files'}
  <div use:portal use:backdropClose={() => { if (!deleteModal?.busy) deleteModal = null; }} class="k-anim-backdrop fixed inset-0 z-50 flex items-center justify-center bg-black/55 p-4">
    <div class="glass-float k-anim-sheet w-full max-w-sm space-y-3.5 rounded-xl p-5 text-xs shadow-lg">
      <div class="flex items-center justify-between gap-2">
        <span class="text-[15px] font-semibold">{appStore.t('fs.confirmDeleteTitle')}</span>
        <button
          type="button"
          onclick={() => (deleteModal = null)}
          disabled={deleteModal.busy}
          class="k-tap flex h-8 w-8 shrink-0 items-center justify-center rounded-full bg-black/6 hover:bg-black/10 disabled:opacity-40 dark:bg-white/10 dark:hover:bg-white/15"
          title={appStore.t('common.close')}
          aria-label={appStore.t('common.close')}
        >
          <svg viewBox="0 0 24 24" width="16" height="16" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round"><path d="M18 6L6 18M6 6l12 12" /></svg>
        </button>
      </div>
      <p class="opacity-75">{appStore.t('fs.deleteConfirmMsg', { n: deleteModal.paths.length })}</p>
      <div class="flex justify-end gap-2">
        <button onclick={() => (deleteModal = null)} disabled={deleteModal.busy} class="k-pill k-tap h-8 rounded-full px-4 opacity-70 hover:opacity-100">{appStore.t('common.cancel')}</button>
        <button onclick={confirmDelete} disabled={deleteModal.busy} class="k-pill k-tap h-8 rounded-full bg-red-600 px-4 font-medium text-white shadow hover:bg-red-500 disabled:opacity-50">
          {deleteModal.busy ? appStore.t('common.deleting') : appStore.t('fs.confirmDeleteTitle')}
        </button>
      </div>
    </div>
  </div>
{/if}

{#if playingPath}
  {#await loadMediaPlayer() then MediaPlayerComp}
    <MediaPlayerComp
      mount={appStore.currentMount}
      path={playingPath}
      playlist={playingPlaylist}
      onSelectMedia={(m: string, p: string) => { if (m) appStore.currentMount = m; playingPath = p; }}
      onClose={closePlayer}
    />
  {:catch}
    <div use:portal class="fixed inset-0 z-[75] flex flex-col items-center justify-center gap-3 bg-[#0F0F10] p-6 text-center text-sm text-white">
      <div>{appStore.t('player.loadFailed')}</div>
      <button type="button" onclick={closePlayer} class="rounded-full bg-white/15 px-4 py-1.5 text-xs hover:bg-white/25">{appStore.t('common.close')}</button>
    </div>
  {/await}
{/if}
{#if archivePath && appStore.activeTab === 'files'}
  {#await loadArchiveModal() then ArchiveModalComp}
    <ArchiveModalComp mount={appStore.currentMount} path={archivePath} onClose={() => (archivePath = null)} onExtracted={(tid?: string) => { if (tid) taskStore.trackSessionTask(tid); refreshCurrent(); refreshDiskUsage(); taskStore.sync(); }} />
  {:catch}
    <div use:portal class="fixed inset-0 z-[65] flex flex-col items-center justify-center gap-3 bg-black/60 p-6 text-center text-sm text-white">
      <div>{appStore.t('archive.readError')}</div>
      <button type="button" onclick={() => (archivePath = null)} class="rounded-full bg-white/15 px-4 py-1.5 text-xs hover:bg-white/25">{appStore.t('common.close')}</button>
    </div>
  {/await}
{/if}

<!-- 分享弹窗 -->
{#if shareModal && appStore.activeTab === 'files'}
  {@const results = shareModal.results}
  {@const allUrls = results.map((r) => r.url)}
  {@const singleItem = shareModal.items.length === 1 ? shareModal.items[0] : null}
  {@const primaryExpiry = results[0]?.expiresAt ?? 0}
  <div use:portal use:backdropClose={() => (shareModal = null)} class="k-anim-backdrop fixed inset-0 z-50 flex items-center justify-center bg-black/55 p-4">
    <div class="glass-float k-anim-sheet max-h-[88dvh] w-full max-w-[460px] space-y-5 overflow-y-auto rounded-[24px] p-5 shadow-2xl sm:p-6">
      <!-- 顶部：分享目标信息 -->
      <div class="flex items-center justify-between gap-3">
        <div class="flex min-w-0 items-center gap-3">
          {#if singleItem}
            <div class="flex h-10 w-10 shrink-0 items-center justify-center rounded-2xl bg-black/[0.045] dark:bg-white/[0.07]">
              <FileIcon isDir={singleItem.isDir} name={singleItem.name} mime={singleItem.mime} pack={appStore.ui.icon_pack} size="sm" />
            </div>
            <div class="min-w-0">
              <div class="truncate text-[15px] font-semibold leading-snug">{singleItem.name}</div>
              <div class="mt-0.5 flex items-center gap-1.5 text-[11.5px] opacity-60">
                <span>{appStore.t('share.title')}</span>
                {#if singleItem.isDir}
                  <span>·</span>
                  <span>ZIP</span>
                {:else if singleItem.size > 0}
                  <span>·</span>
                  <span class="tabular-nums">{fmtSize(singleItem.size)}</span>
                {/if}
              </div>
            </div>
          {:else}
            <div class="flex h-10 w-10 shrink-0 items-center justify-center rounded-2xl bg-black/[0.045] dark:bg-white/[0.07]">
              <FileIcon isDir={false} name="bundle.zip" mime="application/zip" pack={appStore.ui.icon_pack} size="sm" />
            </div>
            <div class="min-w-0">
              <div class="truncate text-[15px] font-semibold leading-snug">{results[0]?.name || `${shareModal.items[0]?.name || 'archive'}.zip`}</div>
              <div class="mt-0.5 flex items-center gap-1.5 text-[11.5px] opacity-60">
                <span>{appStore.t('share.itemCount', { n: shareModal.items.length })}</span>
                <span>·</span>
                <span>ZIP</span>
              </div>
            </div>
          {/if}
        </div>
        <button
          type="button"
          onclick={() => (shareModal = null)}
          class="k-tap flex h-8 w-8 shrink-0 items-center justify-center rounded-full bg-black/[0.06] transition-colors hover:bg-black/10 dark:bg-white/10 dark:hover:bg-white/15"
          title={appStore.t('common.close')}
          aria-label={appStore.t('common.close')}
        >
          <svg viewBox="0 0 24 24" width="15" height="15" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round"><path d="M18 6L6 18M6 6l12 12" /></svg>
        </button>
      </div>

      <!-- 有效期分段选择器 -->
      <div class="space-y-2.5">
        <div class="flex items-center justify-between gap-2 text-[12px]">
          <span class="font-medium opacity-70">{appStore.t('share.expiryLabel')}</span>
          {#if !shareModal.loading && results.length > 0}
            <span class="tabular-nums text-[11.5px] opacity-55">{fmtShareExpiry(primaryExpiry)}</span>
          {/if}
        </div>
        <div class="grid grid-cols-3 gap-1 rounded-2xl bg-black/[0.05] p-1 sm:grid-cols-5 dark:bg-white/[0.07]">
          {#each [[1, appStore.t('share.days1')], [7, appStore.t('share.days7')], [30, appStore.t('share.days30')], [0, appStore.t('share.forever')], [-1, appStore.t('share.custom')]] as [val, label]}
            <button
              type="button"
              onclick={() => {
                if (!shareModal) return;
                shareModal.ttlPreset = val as any;
                if (val !== -1) refreshShareModalLinks();
              }}
              class="k-tap flex h-8 items-center justify-center rounded-xl px-1.5 text-[12px] font-medium whitespace-nowrap transition-[background-color,color,opacity] {shareModal.ttlPreset === val
                ? 'bg-[var(--accent)] text-white shadow-sm'
                : 'opacity-70 hover:bg-black/[0.04] hover:opacity-100 dark:hover:bg-white/[0.06]'}"
            >{label}</button>
          {/each}
        </div>
        {#if shareModal.ttlPreset === -1}
          <div class="k-anim-rise flex items-center gap-2 pt-0.5">
            <div class="relative flex flex-1 items-center">
              <input
                type="number"
                min="1"
                max="3650"
                bind:value={shareModal.customDays}
                class="k-input h-9 w-full rounded-xl pl-3 pr-9 text-[12.5px] tabular-nums"
              />
              <span class="pointer-events-none absolute right-3 text-[11.5px] opacity-55">{appStore.t('share.daysUnit')}</span>
            </div>
            <button
              type="button"
              onclick={refreshShareModalLinks}
              class="k-tap h-9 shrink-0 rounded-xl bg-[var(--accent)] px-4 text-[12.5px] font-medium text-white shadow-xs transition-opacity hover:opacity-90"
            >{appStore.t('share.updateExpiry')}</button>
          </div>
        {/if}
      </div>

      <!-- 链接展示与操作 -->
      {#if shareModal.loading}
        <div class="flex min-h-[94px] flex-col items-center justify-center gap-2.5 rounded-2xl border border-black/[0.06] bg-black/[0.02] dark:border-white/[0.08] dark:bg-white/[0.03]">
          <ActivitySpinner class="h-5 w-5 opacity-75" />
          <span class="text-[12px] opacity-55">{appStore.t('app.loading')}</span>
        </div>
      {:else if results.length === 1}
        {@const item = results[0]}
        <div class="space-y-3">
          <div class="group relative flex items-center gap-2.5 rounded-2xl border border-black/[0.08] bg-black/[0.03] px-3.5 py-2.5 transition-colors focus-within:border-[var(--accent)] dark:border-white/[0.1] dark:bg-white/[0.045]">
            <svg viewBox="0 0 24 24" width="15" height="15" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" class="shrink-0 opacity-45"><path d="M10 13a5 5 0 0 0 7.54.54l3-3a5 5 0 0 0-7.07-7.07l-1.72 1.71" /><path d="M14 11a5 5 0 0 0-7.54-.54l-3 3a5 5 0 0 0 7.07 7.07l1.71-1.71" /></svg>
            <input
              type="text"
              readonly
              value={item.url}
              onclick={(e) => (e.currentTarget as HTMLInputElement).select()}
              class="w-full min-w-0 bg-transparent font-mono text-[12px] outline-none selection:bg-[var(--accent-25)]"
              aria-label={appStore.t('fs.shareLinkTitle')}
            />
          </div>
          <div class="flex items-center gap-2.5">
            <button
              type="button"
              onclick={() => copyShareLink(item.url, 'all')}
              class="k-tap flex h-10 flex-1 items-center justify-center gap-2 rounded-2xl bg-[var(--accent)] px-4 text-[13px] font-medium text-white shadow-sm transition-[background-color,color,opacity] hover:opacity-92"
            >
              {#if shareModal.copiedKey === 'all'}
                <svg viewBox="0 0 24 24" width="15" height="15" fill="none" stroke="currentColor" stroke-width="2.4" stroke-linecap="round" stroke-linejoin="round"><path d="M20 6L9 17l-5-5" /></svg>
                <span>{appStore.t('share.copied')}</span>
              {:else}
                <svg viewBox="0 0 24 24" width="15" height="15" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><rect x="9" y="9" width="13" height="13" rx="2" /><path d="M5 15H4a2 2 0 0 1-2-2V4a2 2 0 0 1 2-2h9a2 2 0 0 1 2 2v1" /></svg>
                <span>{appStore.t('fs.copyLink')}</span>
              {/if}
            </button>
            <button
              type="button"
              onclick={() => triggerShareDownload([item.url])}
              class="k-tap flex h-10 shrink-0 items-center justify-center gap-1.5 rounded-2xl bg-black/[0.06] px-4 text-[13px] font-medium transition-colors hover:bg-black/[0.1] dark:bg-white/[0.1] dark:hover:bg-white/[0.15]"
            >
              <svg viewBox="0 0 24 24" width="15" height="15" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M21 15v4a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-4" /><polyline points="7 10 12 15 17 10" /><line x1="12" y1="15" x2="12" y2="3" /></svg>
              <span>{appStore.t('share.directDownload')}</span>
            </button>
          </div>
        </div>
      {:else if results.length > 1}
        <div class="space-y-3">
          <div class="max-h-[220px] space-y-2 overflow-y-auto pr-0.5">
            {#each results as item, idx (item.url + idx)}
              {@const rowKey = `row-${idx}`}
              <div class="flex items-center gap-2.5 rounded-2xl border border-black/[0.06] bg-black/[0.025] px-3 py-2.5 dark:border-white/[0.08] dark:bg-white/[0.04]">
                <div class="flex h-8 w-8 shrink-0 items-center justify-center rounded-xl bg-black/[0.04] dark:bg-white/[0.06]">
                  <FileIcon isDir={item.isDir} name={item.name} mime={item.mime} pack={appStore.ui.icon_pack} size="sm" />
                </div>
                <div class="min-w-0 flex-1">
                  <div class="truncate text-[12.5px] font-medium leading-tight">{item.name}</div>
                  <div class="mt-0.5 truncate font-mono text-[11px] opacity-55">{item.url}</div>
                </div>
                <div class="flex shrink-0 items-center gap-1">
                  <button
                    type="button"
                    onclick={() => copyShareLink(item.url, rowKey)}
                    class="k-tap flex h-7 w-7 items-center justify-center rounded-full transition-colors {shareModal.copiedKey === rowKey
                      ? 'bg-emerald-500/15 text-emerald-600 dark:text-emerald-400'
                      : 'bg-black/[0.06] hover:bg-black/[0.11] dark:bg-white/[0.1] dark:hover:bg-white/[0.16]'}"
                    title={appStore.t('fs.copyLink')}
                    aria-label={appStore.t('fs.copyLink')}
                  >
                    {#if shareModal.copiedKey === rowKey}
                      <svg viewBox="0 0 24 24" width="13" height="13" fill="none" stroke="currentColor" stroke-width="2.4" stroke-linecap="round" stroke-linejoin="round"><path d="M20 6L9 17l-5-5" /></svg>
                    {:else}
                      <svg viewBox="0 0 24 24" width="13" height="13" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><rect x="9" y="9" width="13" height="13" rx="2" /><path d="M5 15H4a2 2 0 0 1-2-2V4a2 2 0 0 1 2-2h9a2 2 0 0 1 2 2v1" /></svg>
                    {/if}
                  </button>
                  <button
                    type="button"
                    onclick={() => triggerShareDownload([item.url])}
                    class="k-tap flex h-7 w-7 items-center justify-center rounded-full bg-black/[0.06] transition-colors hover:bg-black/[0.11] dark:bg-white/[0.1] dark:hover:bg-white/[0.16]"
                    title={appStore.t('share.directDownload')}
                    aria-label={appStore.t('share.directDownload')}
                  >
                    <svg viewBox="0 0 24 24" width="13" height="13" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M21 15v4a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-4" /><polyline points="7 10 12 15 17 10" /><line x1="12" y1="15" x2="12" y2="3" /></svg>
                  </button>
                </div>
              </div>
            {/each}
          </div>
          <div class="flex items-center gap-2.5">
            <button
              type="button"
              onclick={() => copyShareLink(allUrls.join('\n'), 'all')}
              class="k-tap flex h-10 flex-1 items-center justify-center gap-2 rounded-2xl bg-[var(--accent)] px-4 text-[13px] font-medium text-white shadow-sm transition-[background-color,color,opacity] hover:opacity-92"
            >
              {#if shareModal.copiedKey === 'all'}
                <svg viewBox="0 0 24 24" width="15" height="15" fill="none" stroke="currentColor" stroke-width="2.4" stroke-linecap="round" stroke-linejoin="round"><path d="M20 6L9 17l-5-5" /></svg>
                <span>{appStore.t('share.copied')}</span>
              {:else}
                <svg viewBox="0 0 24 24" width="15" height="15" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><rect x="9" y="9" width="13" height="13" rx="2" /><path d="M5 15H4a2 2 0 0 1-2-2V4a2 2 0 0 1 2-2h9a2 2 0 0 1 2 2v1" /></svg>
                <span>{appStore.t('share.copyAll')}</span>
              {/if}
            </button>
            <button
              type="button"
              onclick={() => triggerShareDownload(allUrls)}
              class="k-tap flex h-10 shrink-0 items-center justify-center gap-1.5 rounded-2xl bg-black/[0.06] px-4 text-[13px] font-medium transition-colors hover:bg-black/[0.1] dark:bg-white/[0.1] dark:hover:bg-white/[0.15]"
            >
              <svg viewBox="0 0 24 24" width="15" height="15" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M21 15v4a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-4" /><polyline points="7 10 12 15 17 10" /><line x1="12" y1="15" x2="12" y2="3" /></svg>
              <span>{appStore.t('share.directDownload')}</span>
            </button>
          </div>
        </div>
      {/if}
    </div>
  </div>
{/if}

<!-- 压缩与自定义加密密码弹窗 -->
{#if compressModal && appStore.activeTab === 'files'}
  <div
    use:portal
    use:backdropClose={() => { if (!compressModal?.busy) compressModal = null; }}
    class="k-anim-backdrop fixed inset-0 z-50 flex items-end justify-center bg-black/60 sm:items-center sm:p-4"
  >
    <form
      onsubmit={submitCompressModal}
      class="glass-float k-anim-sheet max-h-[88dvh] w-full max-w-sm space-y-3.5 overflow-y-auto rounded-t-3xl p-5 pb-[calc(1.25rem+env(safe-area-inset-bottom,0px))] text-xs shadow-lg sm:rounded-xl sm:pb-5"
    >
      <div class="flex items-center justify-between gap-2">
        <h3 class="text-[15px] font-semibold">{appStore.t('fs.compressZip')}</h3>
        <button
          type="button"
          onclick={() => (compressModal = null)}
          class="k-tap flex h-7 w-7 items-center justify-center rounded-full bg-black/6 hover:bg-black/10 dark:bg-white/10"
          aria-label={appStore.t('common.close')}
        >✕</button>
      </div>

      <div class="space-y-1">
        <span class="opacity-70">{appStore.t('fs.colName')}</span>
        <input
          bind:value={compressModal.name}
          required
          class="k-input w-full rounded-xl px-3 py-2 text-xs"
        />
      </div>

      <div class="space-y-1.5">
        <span class="opacity-70">{appStore.t('archive.format')}</span>
        <div class="grid grid-cols-4 gap-1.5">
          {#each (compressModal.singleFile
            ? (['zip', '7z', 'tar.gz', 'tar.xz', 'tar.bz2', 'tar', 'wim', 'gz', 'xz', 'bz2'] as const)
            : (['zip', '7z', 'tar.gz', 'tar.xz', 'tar.bz2', 'tar', 'wim'] as const)) as fmt}
            <button
              type="button"
              onclick={() => {
                if (!compressModal) return;
                const nextName = compressModal.name.replace(ARCHIVE_STRIP_RE, '') + '.' + fmt;
                compressModal = { ...compressModal, format: fmt, name: nextName };
              }}
              class="k-pill k-tap h-8 rounded-xl border px-1.5 text-[11px] font-medium {compressModal.format === fmt
                ? 'border-[var(--accent)] bg-[var(--accent-15)] text-[var(--accent)]'
                : 'border-black/10 bg-black/[0.03] dark:border-white/10 dark:bg-white/[0.05]'}"
            >.{fmt}</button>
          {/each}
        </div>
      </div>

      {#if compressModal.format !== 'tar' && compressModal.format !== 'wim'}
        <div class="space-y-1.5">
          <span class="opacity-70">{appStore.t('archive.level')}</span>
          <div class="grid grid-cols-3 gap-1.5">
            {#each ([
              { id: 'fast', label: appStore.t('archive.levelFast') },
              { id: 'normal', label: appStore.t('archive.levelNormal') },
              { id: 'max', label: appStore.t('archive.levelMax') },
            ] as const) as lv}
              <button
                type="button"
                onclick={() => { if (compressModal) compressModal = { ...compressModal, level: lv.id }; }}
                class="k-pill k-tap h-7 rounded-xl border text-[11px] font-medium {compressModal.level === lv.id
                  ? 'border-[var(--accent)] bg-[var(--accent-15)] text-[var(--accent)]'
                  : 'border-black/10 bg-black/[0.03] dark:border-white/10 dark:bg-white/[0.05]'}"
              >{lv.label}</button>
            {/each}
          </div>
        </div>
      {/if}

      {#if compressModal.format === 'zip' || compressModal.format === '7z'}
        <div class="space-y-1">
          <span class="opacity-70">{appStore.t('archive.encryptPassword')}</span>
          <input
            type="password"
            bind:value={compressModal.password}
            autocomplete="new-password"
            placeholder={appStore.t('archive.encryptPassword')}
            class="k-input w-full rounded-xl px-3 py-2 text-xs"
          />
        </div>
      {:else}
        <p class="text-[11px] opacity-50">{appStore.t('archive.noEncryptHint')}</p>
      {/if}

      <div class="flex justify-end gap-2 pt-1">
        <button
          type="button"
          onclick={() => (compressModal = null)}
          class="k-pill k-tap h-8 rounded-full bg-black/6 px-4 dark:bg-white/10"
        >{appStore.t('common.cancel')}</button>
        <button
          type="submit"
          disabled={compressModal.busy}
          class="k-pill k-tap h-8 rounded-full bg-[var(--accent)] px-4 font-medium text-white shadow hover:brightness-110 disabled:opacity-50"
        >{appStore.t('archive.startCompress')}</button>
      </div>
    </form>
  </div>
{/if}

<!-- 同名文件/目录冲突处理弹窗（类 Windows 资源管理器：替换 / 保留两者自动改名 / 跳过 / 取消，纯内存状态刷新即取消） -->
{#if conflictModal && appStore.activeTab === 'files'}
  <div
    use:portal
    use:backdropClose={() => { if (!conflictModal?.busy) conflictModal = null; }}
    class="k-anim-backdrop fixed inset-0 z-[70] flex items-end justify-center bg-black/60 sm:items-center sm:p-4"
  >
    <div class="glass-float k-anim-sheet max-h-[88dvh] w-full max-w-md space-y-3.5 overflow-y-auto rounded-t-3xl p-5 pb-[calc(1.25rem+env(safe-area-inset-bottom,0px))] text-xs shadow-lg sm:rounded-xl sm:pb-5">
      <div class="flex items-center justify-between gap-2">
        <h3 class="text-[15px] font-semibold">{appStore.t('fs.destConflictTitle')}</h3>
        <button
          type="button"
          disabled={conflictModal.busy}
          onclick={() => (conflictModal = null)}
          class="k-tap flex h-7 w-7 items-center justify-center rounded-full bg-black/6 hover:bg-black/10 disabled:opacity-40 dark:bg-white/10"
          aria-label={appStore.t('common.close')}
        >✕</button>
      </div>

      <p class="leading-relaxed opacity-75">
        {appStore.t('fs.destConflictDesc', { dir: conflictModal.targetDir || '', n: conflictModal.conflicts.length })}
      </p>

      <div class="max-h-32 space-y-1 overflow-y-auto rounded-2xl border border-black/8 bg-black/[0.03] px-3 py-2 font-mono text-[11.5px] dark:border-white/10 dark:bg-white/[0.04]">
        {#each conflictModal.conflicts as cname}
          <div class="truncate">• {cname}</div>
        {/each}
      </div>

      <div class="flex flex-col gap-2 pt-1">
        <button
          type="button"
          disabled={conflictModal.busy}
          data-conflict-action="overwrite"
          onclick={() => resolveConflictModal('overwrite')}
          class="k-pill k-tap flex h-9 w-full min-w-0 items-center justify-between gap-2 rounded-xl bg-[var(--accent)] px-3.5 font-medium text-white shadow hover:brightness-110 disabled:opacity-50"
        >
          <span class="shrink-0">{appStore.t('archive.replaceFiles')}</span>
          <span class="min-w-0 truncate text-[11px] opacity-85">{appStore.t('archive.replaceDesc')}</span>
        </button>
        <button
          type="button"
          disabled={conflictModal.busy}
          data-conflict-action="rename"
          onclick={() => resolveConflictModal('rename')}
          class="k-pill k-tap flex h-9 w-full min-w-0 items-center justify-between gap-2 rounded-xl border border-black/10 bg-black/[0.04] px-3.5 font-medium hover:bg-black/[0.08] disabled:opacity-50 dark:border-white/12 dark:bg-white/[0.06] dark:hover:bg-white/[0.1]"
        >
          <span class="shrink-0">{appStore.t('archive.keepBoth')}</span>
          <span class="min-w-0 truncate text-[11px] opacity-60">{appStore.t('archive.keepBothDesc')}</span>
        </button>
        <button
          type="button"
          disabled={conflictModal.busy}
          data-conflict-action="skip"
          onclick={() => resolveConflictModal('skip')}
          class="k-pill k-tap flex h-9 w-full min-w-0 items-center justify-between gap-2 rounded-xl border border-black/10 bg-black/[0.04] px-3.5 font-medium hover:bg-black/[0.08] disabled:opacity-50 dark:border-white/12 dark:bg-white/[0.06] dark:hover:bg-white/[0.1]"
        >
          <span class="shrink-0">{appStore.t('archive.skipSame')}</span>
          <span class="min-w-0 truncate text-[11px] opacity-60">{appStore.t('archive.skipSameDesc')}</span>
        </button>
        <button
          type="button"
          disabled={conflictModal.busy}
          data-conflict-action="cancel"
          onclick={() => (conflictModal = null)}
          class="k-pill k-tap h-8 w-full rounded-xl bg-black/5 opacity-75 hover:opacity-100 disabled:opacity-40 dark:bg-white/8"
        >{appStore.t('common.cancel')}</button>
      </div>
    </div>
  </div>
{/if}

<DragLayer
  active={dragVisual.active && !hasBlockingOverlayForDrag}
  x={dragVisual.x}
  y={dragVisual.y}
  primaryName={dragVisual.primaryName}
  primaryIsDir={dragVisual.primaryIsDir}
  primaryMime={dragVisual.primaryMime}
  count={dragVisual.count}
  dropTargetName={dropHoverLabel}
  iconPack={appStore.ui.icon_pack}
/>
