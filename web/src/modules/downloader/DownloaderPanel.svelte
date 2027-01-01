<script module lang="ts">
  import type { Component } from 'svelte';
  let mediaPlayerPromise: Promise<Component<any>> | null = null;
  let archiveModalPromise: Promise<Component<any>> | null = null;
  const loadMediaPlayer = () =>
    (mediaPlayerPromise ??= import('../player/MediaPlayer.svelte')
      .then((m) => m.default)
      .catch((e) => { mediaPlayerPromise = null; throw e; }));
  const loadArchiveModal = () =>
    (archiveModalPromise ??= import('../fs/ArchiveModal.svelte')
      .then((m) => m.default)
      .catch((e) => { archiveModalPromise = null; throw e; }));
</script>

<script lang="ts">
  import { onDestroy, onMount } from 'svelte';
  import { api, type DownloadTask } from '../../shared/api/client';
  import { appStore } from '../../shared/stores/app.svelte';
  import { taskStore } from '../../shared/stores/tasks.svelte';
  import ActivitySpinner from '../../shared/components/ActivitySpinner.svelte';
  import { backdropClose } from '../../shared/actions/backdrop';
  import { portal } from '../../shared/actions/portal';
  import { fileExt, formatBytes, formatDateTimeMinute, formatSpeed } from '../../shared/utils/format';

  interface InspectFile {
    index: number;
    name: string;
    size: number;
    category: string;
    is_ad: boolean;
    recommended: boolean;
  }
  type EngineId = 'qb' | 'aria2' | 'transmission' | 'xunlei';
  interface InspectResult {
    engine: EngineId;
    task_id: string;
    title: string;
    is_magnet: boolean;
    files: InspectFile[];
  }
  interface TaskFileEntry {
    index: number;
    name: string;
    size: number;
    progress: number;
    dl_speed?: number;
    category: string;
    is_ad: boolean;
    seen_complete?: number | null;
    local_mount?: string | null;
    local_path?: string | null;
  }

  let tasks = $state.raw<DownloadTask[]>(appStore.dlTasksCache ? [...(appStore.dlTasksCache as DownloadTask[])] : []);
  let initialLoading = $state(appStore.dlTasksCache === null);
  let selectMode = $state(false);
  let isScrolled = $state(false);
  let selectedKeys = $state<Set<string>>(new Set());
  let batchProgress = $state<{ done: number; total: number } | null>(null);
  let refreshSeq = 0;
  let refreshAbort: AbortController | null = null;
  let syncEnginesAbort: AbortController | null = null;
  let postAddTimer: ReturnType<typeof setTimeout> | null = null;
  let refreshInFlight = false;
  let refreshStartedAt = 0;
  let filesSheetRefreshing = false;
  const recentlyDeleted = new Map<string, number>();
  // 刚提交的磁力链接在 qB/aria2 异步注册完成前（约 0.5~2s）先展示元数据拉取占位，真实任务返回后自动替换
  let pendingMetaTasks = $state<Array<{ task: DownloadTask; hash: string; expiresAt: number }>>([]);
  let dlMarqueeRaf = 0;
  let pendingMarqueeEv: PointerEvent | null = null;

  function tasksEqual(a: DownloadTask[], b: DownloadTask[]): boolean {
    if (a.length !== b.length) return false;
    for (let i = 0; i < a.length; i++) {
      const x = a[i];
      const y = b[i];
      if (
        x.id !== y.id ||
        x.engine !== y.engine ||
        x.name !== y.name ||
        x.status !== y.status ||
        x.progress !== y.progress ||
        x.completed_size !== y.completed_size ||
        x.total_size !== y.total_size ||
        x.dl_speed !== y.dl_speed ||
        x.ul_speed !== y.ul_speed ||
        x.has_video !== y.has_video ||
        x.save_path !== y.save_path ||
        x.seen_complete !== y.seen_complete ||
        x.error_message !== y.error_message
      ) {
        return false;
      }
    }
    return true;
  }

  const taskKey = (t: DownloadTask) => `${t.engine}:${t.id}`;
  const ENGINE_OPTIONS: Array<{ id: EngineId; short: string; label: () => string; desc: () => string }> = [
    { id: 'qb', short: 'qB', label: () => 'qBittorrent', desc: () => appStore.t('dl.protoBt') },
    { id: 'aria2', short: 'aria2', label: () => 'aria2', desc: () => appStore.t('dl.descAria2') },
    { id: 'transmission', short: 'TR', label: () => 'Transmission', desc: () => appStore.t('dl.descTr') },
    { id: 'xunlei', short: '', label: () => appStore.t('dl.engineXunlei'), desc: () => appStore.t('dl.descXunlei') },
  ];
  function engineLabel(eng: string): string {
    const opt = ENGINE_OPTIONS.find((e) => e.id === eng);
    return opt ? opt.label() : eng;
  }
  let engines = $state<string[]>([...appStore.dlEnginesCache]);
  let enginesLoaded = $state(appStore.dlEnginesCache.length > 0);
  let statusFilter = $state<'all' | 'active' | 'done' | 'error'>('all');
  let engineFilter = $state<'all' | EngineId>('all');
  let engineMenuOpen = $state(false);
  let engineBtnEl = $state<HTMLButtonElement | null>(null);
  let engineMenuPos = $state({ top: 96, right: 12 });

  const filterOptions = $derived<Array<[string, string]>>([
    ['all', appStore.t('dl.tabAll')],
    ...ENGINE_OPTIONS.filter((e) => engines.includes(e.id)).map((e): [string, string] => [e.id, e.short || e.label()]),
  ]);

  function engineFilterShortLabel(val: string): string {
    if (val === 'all') return appStore.t('dl.tabAll');
    const opt = ENGINE_OPTIONS.find((e) => e.id === val);
    return opt ? opt.short || opt.label() : appStore.t('dl.tabAll');
  }

  function updateEngineMenuPos() {
    if (!engineBtnEl || typeof window === 'undefined') return;
    const rect = engineBtnEl.getBoundingClientRect();
    engineMenuPos = {
      top: Math.round(rect.bottom + 6),
      right: Math.max(8, Math.round(window.innerWidth - rect.right)),
    };
  }

  function setEngineMenuOpen(next: boolean) {
    if (next) {
      updateEngineMenuPos();
      appStore.activePopover = 'dl-engine';
      engineMenuOpen = true;
    } else {
      engineMenuOpen = false;
      if (appStore.activePopover === 'dl-engine') {
        appStore.activePopover = 'none';
      }
    }
  }

  $effect(() => {
    if (appStore.activePopover !== 'dl-engine' && engineMenuOpen) {
      engineMenuOpen = false;
    }
  });
  let retryingKeys = $state<Set<string>>(new Set());
  let batchRetrying = $state(false);
  let toast = $state<{ text: string; kind: 'info' | 'err' } | null>(null);
  let toastTimer: any = null;
  let timer: any = null;

  // 新建下载弹窗
  let showAddModal = $state(false);
  let torrentFiles = $state<Array<{ name: string; size: number; base64: string }>>([]);
  let torrentInputEl = $state<HTMLInputElement | null>(null);

  async function readTorrentFile(file: File): Promise<{ name: string; size: number; base64: string }> {
    const buf = await file.arrayBuffer();
    const bytes = new Uint8Array(buf);
    let bin = '';
    const chunk = 0x8000;
    for (let i = 0; i < bytes.length; i += chunk) {
      bin += String.fromCharCode(...bytes.subarray(i, i + chunk));
    }
    return { name: file.name, size: file.size, base64: btoa(bin) };
  }

  async function addTorrentFileList(files: FileList | File[]) {
    const list = Array.from(files).filter((f) => f.name.toLowerCase().endsWith('.torrent'));
    if (list.length === 0) {
      showToast(appStore.t('dl.selectTorrentErr'), 'err');
      return;
    }
    const loaded: Array<{ name: string; size: number; base64: string }> = [];
    for (const f of list) {
      if (f.size > 10 * 1024 * 1024) {
        showToast(appStore.t('dl.torrentTooLarge', { name: f.name }), 'err');
        continue;
      }
      loaded.push(await readTorrentFile(f));
    }
    if (loaded.length > 0) {
      torrentFiles = [...torrentFiles, ...loaded];
      if (!engines.includes(addEngine)) addEngine = (engines[0] as EngineId) || 'qb';
    }
  }

  async function onTorrentInputChange(e: Event) {
    const input = e.currentTarget as HTMLInputElement;
    if (input.files && input.files.length > 0) {
      await addTorrentFileList(input.files);
    }
    input.value = '';
  }
  let saveDirPicker = $state<{
    current: string;
    parent: string;
    dirs: Array<{ name: string; path: string }>;
    loading: boolean;
  } | null>(null);

  let saveDirSeq = 0;

  async function openSaveDirPicker() {
    const initial = customSavePath.trim() || defaultDirs[addEngine] || '/';
    saveDirPicker = { current: initial, parent: '', dirs: [], loading: true };
    await browseSaveDir(initial);
  }

  async function browseSaveDir(targetPath: string) {
    if (!saveDirPicker) return;
    const seq = ++saveDirSeq;
    saveDirPicker.loading = true;
    try {
      const res = await api<{ current: string; parent: string; dirs: Array<{ name: string; path: string }> }>(
        `/settings/dirs?path=${encodeURIComponent(targetPath)}`
      );
      if (panelDestroyed || seq !== saveDirSeq || !saveDirPicker) return;
      saveDirPicker.current = res.current;
      saveDirPicker.parent = res.parent;
      saveDirPicker.dirs = res.dirs || [];
    } catch (e: unknown) {
      if (!panelDestroyed && seq === saveDirSeq) showToast(appStore.err(e), 'err');
    } finally {
      if (!panelDestroyed && seq === saveDirSeq && saveDirPicker) saveDirPicker.loading = false;
    }
  }
  let linkText = $state('');
  let addEngine = $state<EngineId>('qb');
  let showAdvancedDir = $state(false);
  let customSavePath = $state('');
  let busyAdd = $state(false);
  let inspecting = $state(false);

  let defaultDirs = $state<Record<EngineId, string>>({
    qb: appStore.dlDefaultsCache.qb || '',
    aria2: appStore.dlDefaultsCache.aria2 || '',
    transmission: appStore.dlDefaultsCache.transmission || '',
    xunlei: appStore.dlDefaultsCache.xunlei || '',
  });
  let filesSheetTimer: any = null;

  // 资源解析与去广告选集 + 改名弹窗
  let inspectData = $state<InspectResult | null>(null);
  let inspectUrl = '';
  let selectedIndices = $state<number[]>([]);
  let committing = $state(false);
  let inspectPreset = $state<'recommended' | 'video' | 'all' | 'none' | 'custom'>('recommended');
  let inspectCatTab = $state<'all' | 'video' | 'other'>('all');
  let editedTitle = $state('');
  let titleDirty = $state(false);
  let editingTitle = $state(false);
  let fileRenames = $state<Record<number, string>>({});
  let editingFileIdx = $state<number | null>(null);
  let editingFileDraft = $state('');

  // 任务文件清单弹窗（实时显示单文件进度与下载速度，仅已完成文件可打开）
  let filesSheet = $state<{ task: DownloadTask; files: TaskFileEntry[]; loading: boolean } | null>(null);

  // 删除确认弹窗
  let deleteConfirm = $state<{ tasks: DownloadTask[]; deleteFiles: boolean; busy: boolean } | null>(null);

  // 内嵌播放器与压缩包打开状态
  let streamingVideo = $state<{
    mount: string;
    path: string;
    title: string;
  } | null>(null);
  let openedArchive = $state<{ mount: string; path: string } | null>(null);

  const isFinished = (t: DownloadTask) =>
    t.status === 'completed' || t.status === 'seeding';
  const displayProgress = (t: DownloadTask) =>
    isFinished(t) ? 100 : Math.min(99.9, Math.max(0, Math.floor((t.progress || 0) * 10) / 10));

  function extractDownloadLinks(raw: string): string[] {
    if (!raw) return [];
    const seen = new Set<string>();
    const out: string[] = [];
    const lines = raw.split(/\r?\n/);
    for (let i = 0; i < lines.length; i++) {
      const line = lines[i].trim();
      if (!line) continue;
      // 支持一行内多个以空白分隔的链接
      if (/\s+(?:magnet:|https?:\/\/|ftp:\/\/|ed2k:\/\/|thunder:\/\/)/i.test(line)) {
        const parts = line.split(/\s+/);
        for (const part of parts) {
          const clean = part.trim();
          if (clean && !seen.has(clean)) {
            seen.add(clean);
            out.push(clean);
          }
        }
      } else if (!seen.has(line)) {
        seen.add(line);
        out.push(line);
      }
    }
    return out;
  }

  const linkLines = $derived(extractDownloadLinks(linkText));
  let showBatchPreviewList = $state(true);

  interface BatchLinkMeta {
    url: string;
    kind: 'magnet' | 'http' | 'thunder' | 'ed2k' | 'ftp' | 'other';
    label: string;
    name: string;
  }

  function safeDecodeUri(raw: string): string {
    try { return decodeURIComponent(raw.replace(/\+/g, ' ')); } catch { return raw; }
  }

  function decodeThunderLink(url: string): string {
    try {
      const b64 = url.slice(10).trim();
      const decoded = atob(b64);
      const inner = decoded.replace(/^AA/, '').replace(/ZZ$/, '').trim();
      return inner || url;
    } catch {
      return url;
    }
  }

  function parseBatchLink(url: string): BatchLinkMeta {
    const low = url.toLowerCase();
    if (low.startsWith('magnet:')) {
      const dnMatch = /[?&]dn=([^&]+)/i.exec(url);
      const hashMatch = /xt=urn:btih:([a-zA-Z0-9]+)/i.exec(url);
      const name = dnMatch
        ? safeDecodeUri(dnMatch[1])
        : hashMatch
          ? `BTIH · ${hashMatch[1].slice(0, 12)}…`
          : url.slice(0, 48);
      return { url, kind: 'magnet', label: appStore.t('dl.kindMagnet'), name };
    }
    if (low.startsWith('thunder://')) {
      const inner = decodeThunderLink(url);
      const seg = inner.split(/[?#]/)[0].split('/').pop() || inner.slice(0, 42);
      return { url, kind: 'thunder', label: appStore.t('dl.kindThunder'), name: safeDecodeUri(seg) || appStore.t('dl.kindThunderRes') };
    }
    if (low.startsWith('ed2k://')) {
      const parts = url.split('|');
      const name = parts.length >= 3 && parts[2] ? safeDecodeUri(parts[2]) : url.slice(0, 48);
      return { url, kind: 'ed2k', label: appStore.t('dl.kindEd2k'), name };
    }
    if (low.startsWith('ftp://')) {
      const seg = url.split(/[?#]/)[0].split('/').pop() || url;
      return { url, kind: 'ftp', label: 'FTP', name: safeDecodeUri(seg) || url };
    }
    if (low.startsWith('http://') || low.startsWith('https://')) {
      const seg = url.split(/[?#]/)[0].split('/').filter(Boolean).pop() || url;
      return { url, kind: 'http', label: appStore.t('dl.kindHttp'), name: safeDecodeUri(seg) || url };
    }
    return { url, kind: 'other', label: appStore.t('dl.kindOther'), name: url.slice(0, 56) };
  }

  const batchLinkStats = $derived.by(() => {
    const counts = { magnet: 0, http: 0, thunder: 0, ed2k: 0, ftp: 0, other: 0 };
    for (const u of linkLines) {
      const low = u.toLowerCase();
      if (low.startsWith('magnet:')) counts.magnet++;
      else if (low.startsWith('thunder://')) counts.thunder++;
      else if (low.startsWith('ed2k://')) counts.ed2k++;
      else if (low.startsWith('ftp://')) counts.ftp++;
      else if (low.startsWith('http://') || low.startsWith('https://')) counts.http++;
      else counts.other++;
    }
    return counts;
  });

  const visibleBatchPreview = $derived.by(() =>
    linkLines.map(parseBatchLink)
  );

  function removeBatchLinkAt(idx: number) {
    const next = linkLines.filter((_, i) => i !== idx);
    linkText = next.join('\n');
  }

  const filteredTasks = $derived.by(() => {
    const now = Date.now();
    const realIds = new Set<string>();
    for (const t of tasks) {
      realIds.add(`${t.engine}:${t.id.toLowerCase()}`);
      if (t.info_hash) {
        realIds.add(`${t.engine}:${t.info_hash.toLowerCase()}`);
      }
    }
    const livePending = pendingMetaTasks
      .filter((p) => {
        if (p.expiresAt <= now) return false;
        const eng = p.task.engine;
        if (realIds.has(`${eng}:${p.task.id.toLowerCase()}`)) return false;
        if (p.hash && realIds.has(`${eng}:${p.hash.toLowerCase()}`)) return false;
        return true;
      })
      .map((p) => p.task);
    const merged = [...livePending, ...tasks];
    const seenKeys = new Set<string>();
    return merged
      .filter((t) => {
        const k = `${t.engine}:${t.id}`;
        if (seenKeys.has(k)) return false;
        seenKeys.add(k);
        if (engineFilter !== 'all' && t.engine !== engineFilter) return false;
        if (statusFilter === 'active') return !isFinished(t) && t.status !== 'error';
        if (statusFilter === 'done') return isFinished(t);
        if (statusFilter === 'error') return t.status === 'error';
        return true;
      })
      .sort((a, b) => {
        const ta = a.created_at || 0;
        const tb = b.created_at || 0;
        if (tb !== ta) return tb - ta;
        return a.id.localeCompare(b.id);
      });
  });

  const visibleSelectedTasks = $derived(filteredTasks.filter((t) => selectedKeys.has(taskKey(t))));
  const allVisibleSelected = $derived(filteredTasks.length > 0 && visibleSelectedTasks.length === filteredTasks.length);
  const retryableSelected = $derived(visibleSelectedTasks.filter((t) => t.status === 'error'));
  const pausableSelected = $derived(
    visibleSelectedTasks.filter(
      (t) =>
        t.status === 'downloading' ||
        t.status === 'seeding' ||
        t.status === 'metadata' ||
        t.status === 'queued' ||
        t.status === 'checking'
    )
  );
  const resumableSelected = $derived(visibleSelectedTasks.filter((t) => t.status === 'paused'));

  const selectedIndexSet = $derived(new Set(selectedIndices));
  const taskCounts = $derived.by(() => {
    let active = 0;
    let done = 0;
    let error = 0;
    let totalDlSpeed = 0;
    for (const t of tasks) {
      if (isFinished(t)) done++;
      else if (t.status === 'error') error++;
      else active++;
      totalDlSpeed += t.dl_speed || 0;
    }
    return { active, done, error, totalDlSpeed };
  });
  const activeCount = $derived(taskCounts.active);
  const doneCount = $derived(taskCounts.done);
  const errorCount = $derived(taskCounts.error);
  const totalDlSpeed = $derived(taskCounts.totalDlSpeed);

  const inspectAdCount = $derived(inspectData ? inspectData.files.filter((f) => f.is_ad).length : 0);
  const inspectVideoOrSubCount = $derived(
    inspectData
      ? inspectData.files.filter((f) => f.category === 'video' || f.category === 'subtitle' || f.category === 'audio').length
      : 0
  );
  const inspectOtherCount = $derived(inspectData ? inspectData.files.length - inspectVideoOrSubCount : 0);
  const visibleInspectFiles = $derived.by(() => {
    if (!inspectData) return [];
    if (inspectCatTab === 'video') {
      return inspectData.files.filter((f) => f.category === 'video' || f.category === 'subtitle' || f.category === 'audio');
    }
    if (inspectCatTab === 'other') {
      return inspectData.files.filter((f) => f.category !== 'video' && f.category !== 'subtitle' && f.category !== 'audio');
    }
    return inspectData.files;
  });
  const inspectSelectedBytes = $derived.by(() => {
    if (!inspectData) return 0;
    return inspectData.files.filter((f) => selectedIndexSet.has(f.index)).reduce((acc, f) => acc + (f.size || 0), 0);
  });

  function showToast(text: string, kind: 'info' | 'err' = 'info') {
    toast = { text, kind };
    clearTimeout(toastTimer);
    toastTimer = setTimeout(() => (toast = null), 3600);
  }

  const fmtSize = formatBytes;
  const fmtSpeed = formatSpeed;

  const fmtSeenComplete = (ts?: number | null): string =>
    formatDateTimeMinute(ts, appStore.t('dl.seenCompleteNever'));

  const fmtCreatedAt = (ts?: number | null): string =>
    formatDateTimeMinute(ts);

  function fmtEta(t: DownloadTask): string {
    if (t.status !== 'downloading' || !t.dl_speed || t.dl_speed <= 0 || t.total_size <= t.completed_size) return '';
    const sec = Math.round((t.total_size - t.completed_size) / t.dl_speed);
    if (sec < 60) return appStore.t('dl.etaSec', { n: sec });
    if (sec < 3600) return appStore.t('dl.etaMin', { n: Math.floor(sec / 60) });
    return appStore.t('dl.etaHour', { n: (sec / 3600).toFixed(1) });
  }

  const STATUS_META_MAP: Record<string, { key: string; badge: string; dot: string; bar: string }> = {
    completed: { key: 'dl.statusCompleted', badge: 'bg-emerald-500/12 text-emerald-500 dark:text-emerald-400', dot: 'bg-emerald-500', bar: 'bg-emerald-500' },
    seeding: { key: 'dl.statusSeeding', badge: 'bg-emerald-500/12 text-emerald-500 dark:text-emerald-400', dot: 'bg-emerald-500', bar: 'bg-emerald-500' },
    paused: { key: 'dl.statusPaused', badge: 'bg-amber-500/12 text-amber-500 dark:text-amber-400', dot: 'bg-amber-500', bar: 'bg-amber-500' },
    metadata: { key: 'dl.statusMetadata', badge: 'bg-sky-500/12 text-sky-500 dark:text-sky-400', dot: 'bg-sky-500', bar: 'bg-sky-500' },
    checking: { key: 'dl.statusChecking', badge: 'bg-sky-500/12 text-sky-500 dark:text-sky-400', dot: 'bg-sky-500', bar: 'bg-sky-500' },
    queued: { key: 'dl.statusQueued', badge: 'bg-sky-500/12 text-sky-500 dark:text-sky-400', dot: 'bg-sky-500', bar: 'bg-sky-500' },
    downloading: { key: 'dl.statusDownloading', badge: 'bg-[var(--accent-15)] text-[var(--accent)]', dot: 'bg-[var(--accent)]', bar: 'bg-[var(--accent)]' },
    error: { key: 'dl.statusError', badge: 'bg-red-500/12 text-red-600 dark:text-red-400', dot: 'bg-red-500', bar: 'bg-red-500' },
  };
  function statusMeta(t: DownloadTask): { label: string; badge: string; dot: string; bar: string } {
    const m = STATUS_META_MAP[t.status] ?? STATUS_META_MAP.error;
    return { label: appStore.t(m.key), badge: m.badge, dot: m.dot, bar: m.bar };
  }

  function catMeta(cat: string): { label: string; cls: string } {
    switch (cat) {
      case 'video':
        return { label: appStore.t('dl.catVideo'), cls: 'bg-[var(--accent-15)] text-[var(--accent)]' };
      case 'subtitle':
        return { label: appStore.t('dl.catSub'), cls: 'bg-emerald-500/15 text-emerald-600 dark:text-emerald-400' };
      case 'audio':
        return { label: appStore.t('dl.catAudio'), cls: 'bg-cyan-500/15 text-cyan-600 dark:text-cyan-400' };
      case 'archive':
        return { label: appStore.t('dl.catArchive'), cls: 'bg-amber-500/15 text-amber-600 dark:text-amber-400' };
      case 'image':
        return { label: appStore.t('dl.catImage'), cls: 'bg-pink-500/15 text-pink-600 dark:text-pink-400' };
      case 'ad':
        return { label: appStore.t('dl.catAd'), cls: 'bg-red-500/15 text-red-600 dark:text-red-400' };
      default:
        return { label: appStore.t('dl.catFile'), cls: 'bg-zinc-500/15 text-zinc-600 dark:text-zinc-400' };
    }
  }

  async function refresh(force = false) {
    if (panelDestroyed) return;
    if (refreshInFlight && !force && Date.now() - refreshStartedAt < 15000) return;
    refreshAbort?.abort();
    const ctrl = new AbortController();
    refreshAbort = ctrl;
    refreshInFlight = true;
    refreshStartedAt = Date.now();
    const seq = ++refreshSeq;
    try {
      const list = await api<DownloadTask[]>('/downloads?engine=all', {
        signal: ctrl.signal,
        timeoutMs: 10000,
      });
      if (panelDestroyed || seq !== refreshSeq) return;
      const now = Date.now();
      for (const [k, exp] of recentlyDeleted.entries()) {
        if (exp <= now) recentlyDeleted.delete(k);
      }
      const nextTasks = list.filter((t) => !recentlyDeleted.has(taskKey(t)));
      if (!tasksEqual(tasks, nextTasks)) {
        tasks = nextTasks;
        appStore.dlTasksCache = nextTasks;
      }
      // 清理已不存在的选中项，避免状态不同步
      if (selectedKeys.size > 0) {
        const live = new Set(nextTasks.map(taskKey));
        const next = new Set([...selectedKeys].filter((k) => live.has(k)));
        if (next.size !== selectedKeys.size) selectedKeys = next;
      }
    } catch {
      // 忽略单次轮询失败，保留上次完整任务快照
    } finally {
      if (seq === refreshSeq) {
        refreshInFlight = false;
        if (refreshAbort === ctrl) refreshAbort = null;
        if (!panelDestroyed && initialLoading) initialLoading = false;
      }
    }
  }

  let lastSelectedKey: string | null = null;
  let lastPointerType = 'mouse';
  let dlLongPressTimer: any = null;
  let dlLongPressStart: { x: number; y: number } | null = null;
  let suppressTaskClick = false;
  let ignoreBlankClickUntil = 0;
  let taskCtxMenu = $state<{ x: number; y: number; task: DownloadTask } | null>(null);
  let tasksListEl = $state<HTMLDivElement | null>(null);
  let marqueeStart: { x: number; y: number; additive: boolean; base: Set<string> } | null = null;
  let marqueeBox = $state<{ left: number; top: number; width: number; height: number } | null>(null);

  function toggleTaskSelected(t: DownloadTask, autoExitIfEmpty = true) {
    const k = taskKey(t);
    const next = new Set(selectedKeys);
    if (next.has(k)) next.delete(k);
    else next.add(k);
    selectedKeys = next;
    lastSelectedKey = k;
    if (next.size > 0) enterTaskSelectMode();
    else if (autoExitIfEmpty) selectMode = false;
  }

  function selectTaskRangeTo(t: DownloadTask) {
    const targetKey = taskKey(t);
    const keys = filteredTasks.map(taskKey);
    const toIdx = keys.indexOf(targetKey);
    const fromIdx = lastSelectedKey ? keys.indexOf(lastSelectedKey) : -1;
    enterTaskSelectMode();
    if (fromIdx === -1 || toIdx === -1) {
      const next = new Set(selectedKeys);
      next.add(targetKey);
      selectedKeys = next;
      lastSelectedKey = targetKey;
      return;
    }
    const [start, end] = fromIdx < toIdx ? [fromIdx, toIdx] : [toIdx, fromIdx];
    const next = new Set(selectedKeys);
    for (let i = start; i <= end; i++) next.add(keys[i]);
    selectedKeys = next;
    lastSelectedKey = targetKey;
  }

  function startTaskLongPress(t: DownloadTask, e: PointerEvent) {
    if (e.pointerType === 'mouse') return;
    if ((e.target as HTMLElement | null)?.closest('button, a, input, label')) return;
    cancelTaskLongPress();
    suppressTaskClick = false;
    dlLongPressStart = { x: e.clientX, y: e.clientY };
    dlLongPressTimer = setTimeout(() => {
      dlLongPressTimer = null;
      dlLongPressStart = null;
      suppressTaskClick = true;
      ignoreBlankClickUntil = Date.now() + 500;
      setTimeout(() => { suppressTaskClick = false; }, 600);
      taskCtxMenu = null;
      enterTaskSelectMode();
      const k = taskKey(t);
      const next = new Set(selectedKeys);
      next.add(k);
      selectedKeys = next;
      lastSelectedKey = k;
      if (navigator.vibrate) navigator.vibrate(20);
    }, 420);
  }

  function moveTaskLongPress(e: PointerEvent) {
    if (!dlLongPressStart) return;
    if (Math.hypot(e.clientX - dlLongPressStart.x, e.clientY - dlLongPressStart.y) > 8) {
      cancelTaskLongPress();
    }
  }

  function cancelTaskLongPress() {
    clearTimeout(dlLongPressTimer);
    dlLongPressTimer = null;
    dlLongPressStart = null;
  }

  function openTaskCtxMenu(e: MouseEvent, t: DownloadTask) {
    e.preventDefault();
    e.stopPropagation();
    if (lastPointerType === 'touch') return;
    const menuW = 176;
    const menuH = 196;
    const x = Math.max(8, Math.min(e.clientX, window.innerWidth - menuW - 8));
    const y = Math.max(8, Math.min(e.clientY, window.innerHeight - menuH - 8));
    taskCtxMenu = { x, y, task: t };
  }

  function onTaskCardClick(e: MouseEvent, t: DownloadTask) {
    if (suppressTaskClick) {
      suppressTaskClick = false;
      return;
    }
    if ((e.target as HTMLElement | null)?.closest('button, a, input, label')) return;
    if (taskCtxMenu) {
      taskCtxMenu = null;
      return;
    }
    if (e.shiftKey) {
      e.preventDefault();
      selectTaskRangeTo(t);
      return;
    }
    if (e.ctrlKey || e.metaKey) {
      e.preventDefault();
      toggleTaskSelected(t);
      return;
    }
    if (selectMode) {
      toggleTaskSelected(t);
      return;
    }
    // PC 端左键单击直接选中单条任务（与迅雷 PC 客户端保持一致）
    if (lastPointerType === 'mouse') {
      const k = taskKey(t);
      enterTaskSelectMode();
      selectedKeys = new Set([k]);
      lastSelectedKey = k;
    }
  }

  function onPanelPointerDown(e: PointerEvent) {
    if (e.pointerType !== 'mouse' || e.button !== 0) return;
    if (showAddModal || inspectData || filesSheet || deleteConfirm || saveDirPicker || streamingVideo || openedArchive) return;
    const target = e.target as HTMLElement | null;
    if (target?.closest('.glass-toolbar, .glass-float, [data-dl-card], [data-dl-selectbar], [data-dl-ctxmenu], button, a, input, label, select, textarea, [role="dialog"]')) return;
    marqueeStart = {
      x: e.clientX,
      y: e.clientY,
      additive: e.ctrlKey || e.metaKey || e.shiftKey,
      base: new Set(selectedKeys),
    };
  }

  function flushDlMarquee() {
    dlMarqueeRaf = 0;
    const e = pendingMarqueeEv;
    pendingMarqueeEv = null;
    if (!e || !marqueeStart) return;
    const dx = e.clientX - marqueeStart.x;
    const dy = e.clientY - marqueeStart.y;
    if (!marqueeBox && Math.hypot(dx, dy) < 6) return;

    const left = Math.min(marqueeStart.x, e.clientX);
    const top = Math.min(marqueeStart.y, e.clientY);
    const width = Math.abs(dx);
    const height = Math.abs(dy);
    marqueeBox = { left, top, width, height };
    enterTaskSelectMode();

    if (tasksListEl) {
      const right = left + width;
      const bottom = top + height;
      const next = marqueeStart.additive ? new Set(marqueeStart.base) : new Set<string>();
      const nodes = tasksListEl.querySelectorAll<HTMLElement>('[data-dl-card][data-dl-key]');
      for (const el of nodes) {
        const r = el.getBoundingClientRect();
        if (r.right >= left && r.left <= right && r.bottom >= top && r.top <= bottom) {
          const key = el.dataset.dlKey;
          if (key) next.add(key);
        }
      }
      selectedKeys = next;
    }
  }

  function onDlWindowPointerMove(e: PointerEvent) {
    if (!marqueeStart) return;
    pendingMarqueeEv = e;
    if (!dlMarqueeRaf) {
      dlMarqueeRaf = requestAnimationFrame(flushDlMarquee);
    }
  }

  function onDlWindowPointerUp() {
    if (!marqueeStart) return;
    const hadBox = marqueeBox !== null;
    marqueeStart = null;
    marqueeBox = null;
    if (hadBox) {
      ignoreBlankClickUntil = Date.now() + 250;
      if (selectedKeys.size === 0) {
        selectMode = false;
      }
    }
  }

  function onPanelClick(e: MouseEvent) {
    if (Date.now() < ignoreBlankClickUntil) return;
    const target = e.target as HTMLElement | null;
    if (taskCtxMenu && !target?.closest('[data-dl-ctxmenu]')) {
      taskCtxMenu = null;
    }
    if (!selectMode && selectedKeys.size === 0) return;
    if (target?.closest('.glass-toolbar, .glass-float, [data-dl-card], [data-dl-selectbar], [data-dl-ctxmenu], button, a, input, label, select, textarea, [role="dialog"]')) return;
    exitTaskSelectMode();
  }

  function toggleSelectAllTasks() {
    const visibleKeys = filteredTasks.map(taskKey);
    const allSelected = visibleKeys.length > 0 && visibleKeys.every((k) => selectedKeys.has(k));
    if (allSelected) {
      exitTaskSelectMode();
    } else {
      enterTaskSelectMode();
      selectedKeys = new Set(visibleKeys);
    }
  }

  function enterTaskSelectMode() {
    if (selectMode) return;
    selectMode = true;
    appStore.pushNavLayer('dl-select');
  }

  function exitTaskSelectMode() {
    selectMode = false;
    selectedKeys = new Set();
    lastSelectedKey = null;
  }

  function setStatusFilter(next: 'all' | 'active' | 'done' | 'error') {
    if (statusFilter === next) return;
    statusFilter = next;
    if (selectedKeys.size > 0) selectedKeys = new Set();
  }

  function setEngineFilter(next: 'all' | EngineId) {
    if (engineFilter === next) return;
    engineFilter = next;
    if (selectedKeys.size > 0) selectedKeys = new Set();
  }

  async function syncEngines() {
    if (panelDestroyed) return;
    syncEnginesAbort?.abort();
    const ctrl = new AbortController();
    syncEnginesAbort = ctrl;
    try {
      const [list, defs] = await Promise.all([
        api<string[]>('/downloads/engines', { signal: ctrl.signal, timeoutMs: 8000 }).catch(() => null),
        api<{ qb_save_path?: string; aria2_save_path?: string; transmission_save_path?: string; xunlei_save_path?: string; root_dir?: string }>('/downloads/defaults', { signal: ctrl.signal, timeoutMs: 8000 }).catch(() => null),
      ]);
      if (panelDestroyed || ctrl.signal.aborted) return;
      if (list) {
        engines = list;
        enginesLoaded = true;
      }
      if (defs) {
        const rootFallback = defs.root_dir || '';
        defaultDirs = {
          qb: defs.qb_save_path || rootFallback,
          aria2: defs.aria2_save_path || rootFallback,
          transmission: defs.transmission_save_path || rootFallback,
          xunlei: defs.xunlei_save_path || rootFallback,
        };
      }
      if (list || defs) {
        appStore.setDlEnginesCache(engines, defaultDirs);
      }
      if (engineFilter !== 'all' && !engines.includes(engineFilter)) {
        engineFilter = 'all';
      }
      if (engines.length <= 1 && engineMenuOpen) {
        setEngineMenuOpen(false);
      }
    } catch {
      // ignore
    } finally {
      if (syncEnginesAbort === ctrl) syncEnginesAbort = null;
    }
  }

  async function openNewModal() {
    if (engines.length === 0) {
      await syncEngines();
    } else {
      void syncEngines();
    }
    if (engines.length === 0) {
      showToast(appStore.t('dl.noEngineToast'), 'err');
      return;
    }
    if (!engines.includes(addEngine)) {
      addEngine = engines[0] as EngineId;
    }
    appStore.pushNavLayer('dl-add');
    showAddModal = true;
    showAdvancedDir = false;
    customSavePath = '';
    showBatchPreviewList = true;
  }

  function detectBestEngineForUrl(raw: string): { protocol: string; engine: EngineId | null; warning?: string } {
    const u = raw.trim().toLowerCase();
    if (!u) return { protocol: '', engine: null };
    if (/^(thunder|ed2k|flashget|qqdl):\/\//.test(u)) {
      return engines.includes('xunlei')
        ? { protocol: appStore.t('dl.protoThunder'), engine: 'xunlei' }
        : { protocol: appStore.t('dl.protoThunder'), engine: null, warning: appStore.t('dl.protoThunderWarn') };
    }
    if (u.startsWith('magnet:') || /\.torrent(\?|$)/.test(u)) {
      const pick = (['qb', 'transmission', 'aria2', 'xunlei'] as EngineId[]).find((e) => engines.includes(e)) || null;
      return { protocol: appStore.t('dl.protoBt'), engine: pick };
    }
    if (/^(https?|ftps?|sftp):\/\//.test(u)) {
      const pick = (['aria2', 'xunlei', 'qb', 'transmission'] as EngineId[]).find((e) => engines.includes(e)) || null;
      return { protocol: appStore.t('dl.protoHttp'), engine: pick };
    }
    return { protocol: appStore.t('dl.protoGeneric'), engine: (engines[0] as EngineId) || null };
  }

  const detectedLinkHint = $derived.by(() => {
    if (torrentFiles.length > 0) {
      const pick = (['qb', 'transmission', 'aria2', 'xunlei'] as EngineId[]).find((e) => engines.includes(e)) || null;
      return { protocol: appStore.t('dl.protoTorrentFile'), engine: pick, warning: '' };
    }
    const first = linkLines[0] || '';
    if (!first) return null;
    return detectBestEngineForUrl(first);
  });

  function engineSupportsUrl(eng: EngineId, raw: string): boolean {
    const u = raw.trim().toLowerCase();
    if (!u) return true;
    if (/^(thunder|ed2k|flashget|qqdl):\/\//.test(u)) {
      return eng === 'xunlei';
    }
    if (u.startsWith('magnet:') || /\.torrent(\?|$)/.test(u)) {
      return eng === 'qb' || eng === 'transmission' || eng === 'aria2' || eng === 'xunlei';
    }
    if (/^(https?|ftps?|sftp):\/\//.test(u)) {
      return eng === 'aria2' || eng === 'xunlei';
    }
    return true;
  }

  function onLinkInput() {
    const first = linkLines[0] || '';
    if (!first) return;
    if (engines.includes(addEngine) && engineSupportsUrl(addEngine, first)) {
      return;
    }
    const info = detectBestEngineForUrl(first);
    if (info.engine) {
      addEngine = info.engine;
    }
  }

  function splitPath(fullPath: string): { dir: string; base: string } {
    const norm = (fullPath || '').replace(/\\/g, '/');
    const idx = norm.lastIndexOf('/');
    if (idx >= 0) {
      return { dir: norm.slice(0, idx + 1), base: norm.slice(idx + 1) };
    }
    return { dir: '', base: norm };
  }

  function stripExt(name: string): string {
    const dot = name.lastIndexOf('.');
    return dot > 0 ? name.slice(0, dot) : name;
  }

  function focusSelectStem(node: HTMLInputElement) {
    queueMicrotask(() => {
      node.focus();
      const val = node.value || '';
      const dot = val.lastIndexOf('.');
      if (dot > 0) {
        node.setSelectionRange(0, dot);
      } else {
        node.select();
      }
    });
  }

  let titleBeforeEdit = '';

  function startEditTitle() {
    if (!inspectData) return;
    titleBeforeEdit = editedTitle;
    editingFileIdx = null;
    editingTitle = true;
  }

  function confirmEditTitle() {
    if (!inspectData) return;
    const clean = editedTitle.replace(/[\\/\0]/g, ' ').trim();
    if (!clean) {
      editedTitle = inspectData.title;
      titleDirty = false;
    } else {
      editedTitle = clean;
      titleDirty = clean !== inspectData.title;
    }
    editingTitle = false;
  }

  function cancelEditTitle() {
    if (inspectData) {
      editedTitle = titleBeforeEdit || inspectData.title;
      titleDirty = editedTitle !== inspectData.title;
    }
    editingTitle = false;
  }

  function currentFilePath(f: InspectFile): string {
    return fileRenames[f.index] ?? f.name;
  }

  function startEditFile(f: InspectFile) {
    editingTitle = false;
    const { base } = splitPath(currentFilePath(f));
    editingFileIdx = f.index;
    editingFileDraft = base;
  }

  function confirmEditFile(f: InspectFile) {
    const cleanBase = editingFileDraft.replace(/[\\/\0]/g, ' ').trim();
    if (!cleanBase) {
      editingFileIdx = null;
      return;
    }
    const { dir } = splitPath(f.name);
    const nextFull = `${dir}${cleanBase}`;
    fileRenames = { ...fileRenames, [f.index]: nextFull };
    if (inspectData && inspectData.files.length === 1 && !titleDirty) {
      editedTitle = stripExt(cleanBase) || cleanBase;
    }
    editingFileIdx = null;
  }

  function cancelEditFile() {
    editingFileIdx = null;
  }

  async function pasteClipboard() {
    if (typeof navigator === 'undefined' || !navigator.clipboard?.readText) {
      showToast(appStore.t('dl.clipboardDenied'), 'err');
      return;
    }
    try {
      const txt = await navigator.clipboard.readText();
      if (txt?.trim()) {
        linkText = linkText.trim() ? `${linkText.trim()}\n${txt.trim()}` : txt.trim();
        onLinkInput();
      } else {
        showToast(appStore.t('dl.clipboardEmpty'), 'err');
      }
    } catch {
      showToast(appStore.t('dl.clipboardDenied'), 'err');
    }
  }

  function activeSavePath(): string | undefined {
    const custom = customSavePath.trim();
    if (custom) return custom;
    const def = defaultDirs[addEngine] || '';
    return def || undefined;
  }

  function applyInspectResult(res: InspectResult, url: string) {
    inspectData = res;
    inspectUrl = url;
    inspectPreset = 'recommended';
    inspectCatTab = 'all';
    editedTitle = res.title;
    titleDirty = false;
    editingTitle = false;
    fileRenames = {};
    editingFileIdx = null;
    selectedIndices = res.files.filter((f) => f.recommended && !f.is_ad).map((f) => f.index);
    if (selectedIndices.length === 0 && res.files.length > 0) {
      selectedIndices = res.files.filter((f) => !f.is_ad).map((f) => f.index);
    }
    if (selectedIndices.length === 0 && res.files.length > 0) {
      selectedIndices = res.files.map((f) => f.index);
    }
    showAddModal = false;
  }

  async function inspectBeforeDownload() {
    const isSingleTorrent = torrentFiles.length === 1 && linkLines.length === 0;
    const url = isSingleTorrent ? '' : linkLines[0];
    if (!isSingleTorrent && !url) return;
    inspecting = true;
    try {
      const res = isSingleTorrent
        ? await api<InspectResult>('/downloads/torrent/inspect', {
            method: 'POST',
            body: JSON.stringify({ engine: addEngine, torrent_base64: torrentFiles[0].base64, filename: torrentFiles[0].name, save_path: activeSavePath() }),
          })
        : await api<InspectResult>('/downloads/inspect', {
            method: 'POST',
            body: JSON.stringify({ engine: addEngine, url, save_path: activeSavePath() }),
          });
      if (isSingleTorrent) torrentFiles = [];
      applyInspectResult(res, url);
    } catch (err: unknown) {
      showToast(appStore.err(err), 'err');
    } finally {
      inspecting = false;
    }
  }

  async function directAddAll() {
    const urls = [...linkLines];
    const torrents = [...torrentFiles];
    const total = urls.length + torrents.length;
    if (total === 0) return;
    busyAdd = true;
    batchProgress = total > 1 ? { done: 0, total } : null;
    let addedOk = 0;
    let addedFail = 0;
    let lastAddErr = '';
    try {
      const savePath = activeSavePath();
      if (urls.length === 1) {
        try {
          await api<{ ok: boolean; engine?: string; auto_renamed?: string | null }>('/downloads/add', {
            method: 'POST',
            body: JSON.stringify({ engine: addEngine, url: urls[0], save_path: savePath }),
          });
          addedOk += 1;
        } catch (e: unknown) {
          addedFail += 1;
          const msg = e instanceof Error ? e.message : String(e ?? '');
          if (msg) lastAddErr = msg;
        }
      } else {
        // 按每批 200 条并发调用 /downloads/batch-add，支持一次性高速提交数千条链接
        const CHUNK = 200;
        for (let i = 0; i < urls.length; i += CHUNK) {
          const slice = urls.slice(i, i + CHUNK);
          try {
            const res = await api<{ added: number; failed: number }>('/downloads/batch-add', {
              method: 'POST',
              body: JSON.stringify({ engine: addEngine, urls: slice, save_path: savePath }),
            });
            addedOk += res?.added ?? slice.length;
            addedFail += res?.failed ?? 0;
          } catch (e: unknown) {
            addedFail += slice.length;
            const msg = e instanceof Error ? e.message : String(e ?? '');
            if (!lastAddErr && msg) lastAddErr = msg;
          }
          if (batchProgress) batchProgress = { done: Math.min(total, i + slice.length), total };
        }
      }
      for (let i = 0; i < torrents.length; i++) {
        const tf = torrents[i];
        try {
          await api('/downloads/torrent/add', {
            method: 'POST',
            body: JSON.stringify({ engine: addEngine, torrent_base64: tf.base64, filename: tf.name, save_path: savePath }),
          });
          addedOk += 1;
        } catch (e: unknown) {
          addedFail += 1;
          const msg = e instanceof Error ? e.message : String(e ?? '');
            if (!lastAddErr && msg) lastAddErr = msg;
        }
        if (batchProgress) batchProgress = { done: Math.min(total, urls.length + i + 1), total };
      }
      if (addedOk > 0) {
        linkText = '';
        torrentFiles = [];
        showAddModal = false;
        if (statusFilter === 'done' || statusFilter === 'error') statusFilter = 'all';
        if (engineFilter !== 'all' && engineFilter !== addEngine) engineFilter = 'all';
        const now = Date.now();
        const magnetPending: Array<{ task: DownloadTask; hash: string; expiresAt: number }> = [];
        const seenPendingKeys = new Set<string>();
        for (const u of urls) {
          if (u.toLowerCase().startsWith('magnet:')) {
            const btih = (u.match(/btih:([a-fA-F0-9]{32,40}|[a-zA-Z2-7]{32})/i)?.[1] || '').toLowerCase();
            if (btih) recentlyDeleted.delete(`${addEngine}:${btih}`);
            const pid = btih || `meta-${now}-${magnetPending.length}`;
            const pk = `${addEngine}:${pid}`;
            if (seenPendingKeys.has(pk)) continue;
            seenPendingKeys.add(pk);
            const dn = u.match(/[?&]dn=([^&]+)/i)?.[1];
            const displayName = dn ? safeDecodeUri(dn) : (btih ? `[METADATA] ${btih.slice(0, 12)}...` : appStore.t('dl.statusMetadata'));
            magnetPending.push({
              hash: btih,
              expiresAt: now + 15000,
              task: {
                id: pid,
                engine: addEngine,
                name: displayName,
                status: 'metadata',
                progress: 0,
                total_size: 0,
                completed_size: 0,
                dl_speed: 0,
                ul_speed: 0,
                save_path: savePath || '',
                has_video: false,
                created_at: now + magnetPending.length,
              },
            });
          }
        }
        if (magnetPending.length > 0) {
          pendingMetaTasks = [
            ...magnetPending,
            ...pendingMetaTasks.filter((p) => p.expiresAt > now && !seenPendingKeys.has(`${p.task.engine}:${p.task.id.toLowerCase()}`)),
          ];
        }
      }
      if (addedFail > 0) {
        if (addedOk === 0 && lastAddErr) {
          showToast(appStore.err(lastAddErr), 'err');
        } else {
          showToast(appStore.t('dl.batchAddedPartial', { ok: addedOk, fail: addedFail }), addedOk === 0 ? 'err' : 'info');
        }
      } else {
        showToast(total > 1 ? appStore.t('dl.batchAdded', { ok: addedOk }) : appStore.t('dl.taskAdded'));
      }
      void refresh(true);
      if (addedOk > 0) {
        if (postAddTimer) clearTimeout(postAddTimer);
        postAddTimer = setTimeout(() => {
          postAddTimer = null;
          if (!panelDestroyed) void refresh();
        }, 1000);
      }
    } catch (err: unknown) {
      showToast(appStore.err(err), 'err');
    } finally {
      busyAdd = false;
      batchProgress = null;
    }
  }

  function applyInspectPreset(mode: 'recommended' | 'video' | 'all' | 'none') {
    if (!inspectData) return;
    inspectPreset = mode;
    if (mode === 'none') {
      selectedIndices = [];
    } else if (mode === 'all') {
      selectedIndices = inspectData.files.map((f) => f.index);
    } else if (mode === 'video') {
      const vids = inspectData.files.filter((f) => f.category === 'video' && !f.is_ad).map((f) => f.index);
      selectedIndices = vids.length > 0 ? vids : inspectData.files.filter((f) => f.category === 'video').map((f) => f.index);
    } else {
      const rec = inspectData.files.filter((f) => f.recommended && !f.is_ad).map((f) => f.index);
      selectedIndices = rec.length > 0 ? rec : inspectData.files.filter((f) => !f.is_ad).map((f) => f.index);
    }
  }

  function toggleInspectIndex(idx: number) {
    inspectPreset = 'custom';
    if (selectedIndices.includes(idx)) {
      selectedIndices = selectedIndices.filter((i) => i !== idx);
    } else {
      selectedIndices = [...selectedIndices, idx];
    }
  }

  async function commitInspected() {
    if (!inspectData) return;
    if (editingTitle) confirmEditTitle();
    if (editingFileIdx !== null) {
      const target = inspectData.files.find((f) => f.index === editingFileIdx);
      if (target) confirmEditFile(target);
    }
    committing = true;
    try {
      const renames = inspectData.files
        .filter((f) => {
          const edited = fileRenames[f.index];
          return edited && edited.trim() !== '' && edited !== f.name;
        })
        .map((f) => ({
          index: f.index,
          old_path: f.name,
          new_path: fileRenames[f.index].trim(),
        }));
      const cleanTitle = editedTitle.trim();
      const titlePayload = cleanTitle || inspectData.title || undefined;
      await api('/downloads/commit', {
        method: 'POST',
        body: JSON.stringify({
          engine: inspectData.engine,
          task_id: inspectData.task_id,
          url: inspectUrl,
          save_path: activeSavePath(),
          selected_indices: selectedIndices,
          all_indices: inspectData.files.map((f) => f.index),
          title: titlePayload,
          renames,
        }),
      });
      if (inspectData?.task_id) recentlyDeleted.delete(`${inspectData.engine}:${inspectData.task_id}`);
      inspectData = null;
      linkText = '';
      showToast(appStore.t('dl.startedFast'));
      void refresh(true);
    } catch (err: unknown) {
      showToast(appStore.err(err), 'err');
    } finally {
      committing = false;
    }
  }

  async function cancelInspected() {
    if (committing) return;
    const data = inspectData;
    inspectData = null;
    editingTitle = false;
    editingFileIdx = null;
    if (data && data.task_id !== 'direct') {
      await api(`/downloads/${data.engine}/${encodeURIComponent(data.task_id)}/delete?delete_files=true`, {
        method: 'POST',
      }).catch(() => {});
      await refresh();
    }
  }

  async function actTask(t: DownloadTask, action: 'pause' | 'resume' | 'retry') {
    const k = taskKey(t);
    if (action === 'retry') {
      if (retryingKeys.has(k)) return;
      retryingKeys = new Set([...retryingKeys, k]);
    }
    try {
      await api(`/downloads/${t.engine}/${encodeURIComponent(t.id)}/${action}`, { method: 'POST' });
      if (action === 'retry') {
        showToast(appStore.t('dl.retriedOne'));
      }
      await refresh();
    } catch (err: unknown) {
      showToast(appStore.err(err), 'err');
    } finally {
      if (action === 'retry') {
        const next = new Set(retryingKeys);
        next.delete(k);
        retryingKeys = next;
      }
    }
  }

  async function batchControlTasks(targets: DownloadTask[], action: 'pause' | 'resume') {
    if (targets.length === 0) return;
    try {
      await api('/downloads/batch-control', {
        method: 'POST',
        body: JSON.stringify({
          action,
          items: targets.map((t) => ({ engine: t.engine, id: t.id })),
        }),
      });
      await refresh(true);
    } catch (err: unknown) {
      showToast(appStore.err(err), 'err');
    }
  }

  async function batchRetryTasks(targets: DownloadTask[]) {
    if (targets.length === 0 || batchRetrying) return;
    batchRetrying = true;
    try {
      await api('/downloads/batch-control', {
        method: 'POST',
        body: JSON.stringify({
          action: 'retry',
          items: targets.map((t) => ({ engine: t.engine, id: t.id })),
        }),
      });
      const retried = new Set(targets.map(taskKey));
      selectedKeys = new Set([...selectedKeys].filter((k) => !retried.has(k)));
      if (selectedKeys.size === 0) selectMode = false;
      showToast(appStore.t('dl.retriedBatch', { n: targets.length }));
      await refresh();
    } catch (err: unknown) {
      showToast(appStore.err(err), 'err');
    } finally {
      batchRetrying = false;
    }
  }

  async function confirmDeleteTask() {
    if (!deleteConfirm) return;
    deleteConfirm.busy = true;
    const targets = deleteConfirm.tasks;
    const deleteFiles = deleteConfirm.deleteFiles;
    try {
      if (targets.length === 1) {
        const t = targets[0];
        await api(`/downloads/${t.engine}/${encodeURIComponent(t.id)}/delete?delete_files=${deleteFiles}`, {
          method: 'POST',
        });
      } else {
        await api('/downloads/batch-control', {
          method: 'POST',
          body: JSON.stringify({
            action: 'delete',
            delete_files: deleteFiles,
            items: targets.map((t) => ({ engine: t.engine, id: t.id })),
          }),
        });
      }
      const exp = Date.now() + 5000;
      const removedKeys = new Set<string>();
      for (const t of targets) {
        const k = taskKey(t);
        removedKeys.add(k);
        recentlyDeleted.set(k, exp);
      }
      tasks = tasks.filter((t) => !removedKeys.has(taskKey(t)));
      selectedKeys = new Set([...selectedKeys].filter((k) => !removedKeys.has(k)));
      if (selectedKeys.size === 0) selectMode = false;
      deleteConfirm = null;
      showToast(appStore.t('dl.deletedBatch', { n: targets.length }));
      void refresh(true);
    } catch (err: unknown) {
      showToast(appStore.err(err), 'err');
      if (deleteConfirm) deleteConfirm.busy = false;
    }
  }

  let filesSheetSeq = 0;

  function closeFilesSheet() {
    filesSheetSeq += 1;
    filesSheet = null;
    if (filesSheetTimer) {
      clearInterval(filesSheetTimer);
      filesSheetTimer = null;
    }
  }

  async function refreshFilesSheetSilent() {
    if (!filesSheet || filesSheetRefreshing) return;
    filesSheetRefreshing = true;
    const t = filesSheet.task;
    const seq = filesSheetSeq;
    try {
      const files = await api<TaskFileEntry[]>(`/downloads/${t.engine}/${encodeURIComponent(t.id)}/files`);
      if (seq === filesSheetSeq && filesSheet && filesSheet.task.id === t.id && filesSheet.task.engine === t.engine) {
        const latestTask = tasks.find((x) => x.engine === t.engine && x.id === t.id) || t;
        filesSheet = { task: latestTask, files, loading: false };
        if (isFinished(latestTask) && filesSheetTimer) {
          clearInterval(filesSheetTimer);
          filesSheetTimer = null;
        }
      }
    } catch {
    } finally {
      filesSheetRefreshing = false;
    }
  }

  async function openTaskFiles(t: DownloadTask) {
    closeFilesSheet();
    const seq = ++filesSheetSeq;
    appStore.pushNavLayer('dl-files');
    filesSheet = { task: t, files: [], loading: true };
    try {
      const files = await api<TaskFileEntry[]>(`/downloads/${t.engine}/${encodeURIComponent(t.id)}/files`);
      if (seq !== filesSheetSeq || !filesSheet) return;
      filesSheet = { task: t, files, loading: false };
      if (!isFinished(t)) {
        filesSheetTimer = setInterval(() => {
          if (!document.hidden && filesSheet) void refreshFilesSheetSilent();
        }, 2000);
      }
    } catch (err: unknown) {
      if (seq !== filesSheetSeq) return;
      closeFilesSheet();
      showToast((err instanceof Error ? err.message : '') || appStore.t('dl.filesLoadFail'), 'err');
    }
  }

  async function openTaskFileLikeFs(f: TaskFileEntry, taskCompleted: boolean) {
    const ext = fileExt(f.name);
    const isFileDone = taskCompleted || (f.progress || 0) >= 99.999;
    if (!isFileDone) {
      showToast(appStore.t('dl.fileNotFinished'), 'err');
      return;
    }

    const m = f.local_mount || '';
    const p = f.local_path || '';
    if (f.category === 'video' || f.category === 'audio' || ['mp4', 'mkv', 'webm', 'avi', 'mov', 'ts', 'mp3', 'flac', 'wav', 'm4a'].includes(ext)) {
      if (m && p) {
        closeFilesSheet();
        streamingVideo = { mount: m, path: p, title: f.name.split('/').pop() || f.name };
      } else {
        showToast(appStore.t('dl.fileOutOfScope'), 'err');
      }
      return;
    }

    if (!m || !p) {
      showToast(appStore.t('dl.fileOutOfScope'), 'err');
      return;
    }

    if (['zip', 'rar', '7z', 'tar', 'gz', 'cbz'].includes(ext)) {
      closeFilesSheet();
      openedArchive = { mount: m, path: p };
      return;
    }

    if (
      ['docx', 'doc', 'xlsx', 'xls', 'csv', 'tsv', 'pptx', 'ppt', 'odt', 'ods', 'odp', 'pdf', 'md', 'markdown', 'txt', 'json', 'yaml', 'yml', 'toml', 'ini', 'xml', 'html', 'css', 'sql', 'sh', 'rs', 'ts', 'js', 'py', 'conf', 'log', 'srt', 'ass', 'vtt'].includes(ext)
    ) {
      window.open(`/?doc=1&mount=${encodeURIComponent(m)}&path=${encodeURIComponent(p)}`, '_blank', 'noopener');
      return;
    }

    if (['jpg', 'jpeg', 'png', 'webp', 'gif', 'bmp'].includes(ext)) {
      window.open(`/api/v1/fs/raw?mount=${encodeURIComponent(m)}&path=${encodeURIComponent(p)}&download=0`, '_blank', 'noopener');
      return;
    }

    try {
      const res = await api<{ url: string }>('/fs/direct-ticket', {
        method: 'POST',
        body: JSON.stringify({ mount: m, path: p }),
      });
      const a = document.createElement('a');
      a.href = res.url;
      a.download = f.name.split('/').pop() || 'download';
      a.rel = 'noopener';
      document.body.appendChild(a);
      a.click();
      a.remove();
    } catch (err: unknown) {
      showToast(appStore.err(err), 'err');
    }
  }

  onMount(async () => {
    appStore.backHandler = dlBackHandler;
    await Promise.all([
      syncEngines().then(() => {
        if (!panelDestroyed && engines.length) {
          addEngine = engines[0] as EngineId;
        }
      }),
      refresh(),
    ]);
    if (panelDestroyed) return;
    const scheduleNext = () => {
      if (panelDestroyed) return;
      clearTimeout(timer);
      const nowMs = Date.now();
      if (pendingMetaTasks.length > 0) {
        const liveHashes = new Set(tasks.map((t) => (t.info_hash || '').toLowerCase()).filter(Boolean));
        const pruned = pendingMetaTasks.filter((p) => p.expiresAt > nowMs && !(p.hash && liveHashes.has(p.hash.toLowerCase())));
        if (pruned.length !== pendingMetaTasks.length) {
          pendingMetaTasks = pruned;
        }
      }
      const hasActive =
        tasks.some(
          (t) =>
            t.status === 'downloading' ||
            t.status === 'metadata' ||
            t.status === 'checking' ||
            t.status === 'queued' ||
            t.status === 'seeding'
        ) || pendingMetaTasks.length > 0;
      timer = setTimeout(async () => {
        if (panelDestroyed) return;
        if (streamingVideo) {
          pendingRefreshAfterPlay = true;
        } else if (!document.hidden) {
          if (!enginesLoaded) {
            await syncEngines();
          }
          if (engines.length > 0 || !enginesLoaded) {
            await refresh();
          }
        }
        scheduleNext();
      }, hasActive ? 1500 : 6000);
    };
    scheduleNext();
    document.addEventListener('visibilitychange', onVisChange);
  });

  let pendingRefreshAfterPlay = false;
  function closeStreamingVideo() {
    streamingVideo = null;
    if (pendingRefreshAfterPlay && !panelDestroyed && !document.hidden && engines.length > 0) {
      pendingRefreshAfterPlay = false;
      void refresh();
    }
  }

  const dlBackHandler = () => {
    if (engineMenuOpen) { setEngineMenuOpen(false); return true; }
    if (saveDirPicker) { saveDirPicker = null; return true; }
    if (streamingVideo) { closeStreamingVideo(); return true; }
    if (openedArchive) { openedArchive = null; return true; }
    if (inspectData) { if (!committing) cancelInspected(); return true; }
    if (showAddModal) { showAddModal = false; return true; }
    if (filesSheet) { closeFilesSheet(); return true; }
    if (deleteConfirm && !deleteConfirm.busy) { deleteConfirm = null; return true; }
    if (selectMode || selectedKeys.size > 0) { exitTaskSelectMode(); return true; }
    return false;
  };

  $effect(() => {
    if (appStore.activeTab === 'downloads') {
      appStore.backHandler = dlBackHandler;
    }
  });

  $effect(() => {
    appStore.mediaPlaying = Boolean(streamingVideo);
  });

  $effect(() => {
    if (appStore.activeTab !== 'downloads') return;
    appStore.bottomBarActive = Boolean(selectMode && visibleSelectedTasks.length > 0);
  });

  let panelDestroyed = false;

  function onVisChange() {
    if (!document.hidden) { void syncEngines(); void refresh(); }
  }

  onDestroy(() => {
    panelDestroyed = true;
    refreshAbort?.abort();
    syncEnginesAbort?.abort();
    if (dlMarqueeRaf) {
      cancelAnimationFrame(dlMarqueeRaf);
      dlMarqueeRaf = 0;
    }
    pendingMarqueeEv = null;
    appStore.mediaPlaying = false;
    if (engineMenuOpen) setEngineMenuOpen(false);
    if (appStore.activeTab !== 'files') appStore.bottomBarActive = false;
    if (appStore.backHandler === dlBackHandler) appStore.backHandler = null;
    document.removeEventListener('visibilitychange', onVisChange);
    clearTimeout(timer);
    if (postAddTimer) clearTimeout(postAddTimer);
    clearTimeout(dlLongPressTimer);
    closeFilesSheet();
    clearTimeout(toastTimer);
  });
</script>

<svelte:window
  onclick={() => {
    if (taskCtxMenu) taskCtxMenu = null;
    if (engineMenuOpen) setEngineMenuOpen(false);
  }}
  onresize={() => {
    if (engineMenuOpen) updateEngineMenuPos();
  }}
  onpointerdown={(e) => {
    lastPointerType = e.pointerType || 'mouse';
  }}
  onpointermove={onDlWindowPointerMove}
  onpointerup={onDlWindowPointerUp}
  onpointercancel={onDlWindowPointerUp}
  onblur={onDlWindowPointerUp}
  onkeydown={(e) => {
    if (e.defaultPrevented) return;
    if (appStore.activeTab !== 'downloads' || streamingVideo || openedArchive) return;
    const tag = (e.target as HTMLElement | null)?.tagName;
    const typing = tag === 'INPUT' || tag === 'TEXTAREA' || tag === 'SELECT';
    if (e.key === 'Escape') {
      if (engineMenuOpen) { e.preventDefault(); setEngineMenuOpen(false); }
      else if (taskCtxMenu) { e.preventDefault(); taskCtxMenu = null; }
      else if (saveDirPicker) { e.preventDefault(); saveDirPicker = null; }
      else if (deleteConfirm && !deleteConfirm.busy) { e.preventDefault(); deleteConfirm = null; }
      else if (showAddModal) { e.preventDefault(); showAddModal = false; }
      else if (filesSheet) { e.preventDefault(); closeFilesSheet(); }
      else if (inspectData && !editingTitle && editingFileIdx === null) { e.preventDefault(); cancelInspected(); }
      else if (selectMode) { e.preventDefault(); exitTaskSelectMode(); }
      return;
    }
    if (typing || saveDirPicker || deleteConfirm || showAddModal || filesSheet || inspectData) return;
    if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 'a' && filteredTasks.length > 0) {
      e.preventDefault();
      enterTaskSelectMode();
      selectedKeys = new Set(filteredTasks.map(taskKey));
    } else if (e.key === 'Delete' && selectMode) {
      const selectedList = filteredTasks.filter((t) => selectedKeys.has(taskKey(t)));
      if (selectedList.length > 0) {
        e.preventDefault();
        deleteConfirm = { tasks: selectedList, deleteFiles: false, busy: false };
      }
    }
  }}
/>

<!-- svelte-ignore a11y_no_static_element_interactions -->
<!-- svelte-ignore a11y_click_events_have_key_events -->
<div
  onscroll={(e) => { isScrolled = e.currentTarget.scrollTop > 4; }}
  onpointerdown={onPanelPointerDown}
  onclick={onPanelClick}
  class="min-h-0 w-full flex-1 overflow-x-hidden overflow-y-auto overscroll-x-none overscroll-y-contain"
>
  <!-- 统一滚动感知无边界吸顶栏（与文件管理/设置页保持一致，多选态原地替换不顶动下方任务区） -->
  <div class="glass-toolbar k-view-enter sticky top-0 z-30 w-full pt-[env(safe-area-inset-top,0px)] {isScrolled ? 'is-scrolled' : ''}">
  {#if selectMode}
    <div data-dl-selectbar="true" class="mx-auto flex h-14 w-full max-w-[1920px] items-center justify-between gap-2 px-3 text-sm sm:h-15 sm:px-6 lg:px-10 2xl:px-12">
      <button type="button" onclick={exitTaskSelectMode} class="k-pill k-tap h-8 rounded-full px-2 opacity-80 hover:opacity-100">{appStore.t('common.cancel')}</button>
      <span class="font-semibold tabular-nums">{appStore.t('fs.selectedCount', { n: visibleSelectedTasks.length })}</span>
      <button type="button" onclick={toggleSelectAllTasks} class="k-pill k-tap h-8 rounded-full px-2 font-medium text-[var(--accent)]">
        {allVisibleSelected ? appStore.t('dl.deselectAll') : appStore.t('dl.selectAll')}
      </button>
    </div>
  {:else}
  <div class="mx-auto flex h-14 w-full max-w-[1920px] items-center justify-between gap-2 px-3 sm:h-15 sm:px-6 lg:px-10 2xl:px-12">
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
      <div class="min-w-0">
        <div class="flex items-center gap-2">
          <h1 class="truncate text-[17px] font-semibold leading-tight tracking-tight">{appStore.t('dl.title')}</h1>
          {#if totalDlSpeed > 0}
            <span class="k-pill h-5 rounded-full bg-[var(--accent-15)] px-2 text-[10px] font-medium text-[var(--accent)] tabular-nums">
              ↓ {fmtSpeed(totalDlSpeed)}
            </span>
          {/if}
        </div>
        <div class="text-[11px] opacity-50 tabular-nums">{appStore.t('fs.totalItems', { n: tasks.length })}</div>
      </div>
    </div>

    <div class="flex shrink-0 items-center gap-1.5">
      <button
        type="button"
        onclick={openNewModal}
        class="k-tap flex h-9 w-9 items-center justify-center rounded-full hover:bg-black/8 dark:hover:bg-white/10"
        title={appStore.t('dl.newTask')}
        aria-label={appStore.t('dl.newTask')}
      >
        <svg viewBox="0 0 24 24" width="21" height="21" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round"><path d="M12 5v14M5 12h14" /></svg>
      </button>
    </div>
  </div>
  {/if}
  </div>

  {#if initialLoading}
    <div class="k-loading-bar" aria-hidden="true"></div>
  {/if}

  <div class="mx-auto w-full max-w-[1920px] space-y-3 px-3 pt-2.5 sm:px-6 sm:pt-3 lg:px-10 2xl:px-12 {selectMode && visibleSelectedTasks.length > 0 ? 'pb-28 md:pb-24' : 'pb-6'}">
  <!-- 统一单行固定高度筛选栏（PC 内联分段，移动端紧致下拉，异步返回零移位） -->
  <div data-dl-filterbar="true" class="k-view-enter flex h-8 flex-nowrap items-center justify-between gap-2 text-xs">
    <div data-dl-status-filter="true" class="no-scrollbar inline-flex min-w-0 items-center gap-0.5 overflow-x-auto rounded-lg border border-[var(--border-subtle)] bg-[var(--surface-subtle)] p-0.5">
      <button
        onclick={() => setStatusFilter('all')}
        class="k-pill k-tap h-7 shrink-0 whitespace-nowrap rounded-full px-2.5 sm:px-3 {statusFilter === 'all' ? 'bg-[var(--accent)] font-medium text-white shadow-xs' : 'opacity-70 hover:opacity-100'}"
      >{appStore.t('dl.tabAll')} {tasks.length}</button>
      <button
        onclick={() => setStatusFilter('active')}
        class="k-pill k-tap h-7 shrink-0 whitespace-nowrap rounded-full px-2.5 sm:px-3 {statusFilter === 'active' ? 'bg-[var(--accent)] font-medium text-white shadow-xs' : 'opacity-70 hover:opacity-100'}"
      >{appStore.t('dl.tabActive')} {activeCount}</button>
      <button
        onclick={() => setStatusFilter('done')}
        class="k-pill k-tap h-7 shrink-0 whitespace-nowrap rounded-full px-2.5 sm:px-3 {statusFilter === 'done' ? 'bg-[var(--accent)] font-medium text-white shadow-xs' : 'opacity-70 hover:opacity-100'}"
      >{appStore.t('dl.tabDone')} {doneCount}</button>
      <button
        onclick={() => setStatusFilter('error')}
        class="k-pill k-tap h-7 shrink-0 whitespace-nowrap rounded-full px-2.5 sm:px-3 {statusFilter === 'error' ? 'bg-red-500 font-medium text-white shadow-xs' : errorCount > 0 ? 'text-red-500 hover:bg-red-500/10 dark:text-red-400' : 'opacity-70 hover:opacity-100'}"
      >{appStore.t('dl.tabError')} {errorCount}</button>
    </div>

    {#if engines.length > 1}
      <div data-dl-engine-inline="true" class="no-scrollbar hidden shrink-0 items-center gap-0.5 rounded-lg border border-[var(--border-subtle)] bg-[var(--surface-subtle)] p-0.5 text-[11px] md:inline-flex">
        {#each filterOptions as [val, lbl] (val)}
          <button
            onclick={() => setEngineFilter(val as any)}
            class="k-pill k-tap h-6 shrink-0 whitespace-nowrap rounded-full px-2.5 {engineFilter === val ? 'bg-black/10 font-medium dark:bg-white/15' : 'opacity-60 hover:opacity-100'}"
          >{lbl}</button>
        {/each}
      </div>

      <div class="relative shrink-0 md:hidden">
        <button
          bind:this={engineBtnEl}
          type="button"
          data-dl-engine-trigger="true"
          aria-haspopup="listbox"
          aria-expanded={engineMenuOpen}
          onclick={(e) => {
            e.stopPropagation();
            setEngineMenuOpen(!engineMenuOpen);
          }}
          class="k-tap inline-flex h-8 shrink-0 items-center gap-1 rounded-lg border px-2.5 text-xs font-medium whitespace-nowrap transition-colors {engineFilter !== 'all' ? 'border-[var(--accent)]/35 bg-[var(--accent-15)] text-[var(--accent)]' : 'border-[var(--border-subtle)] bg-[var(--surface-subtle)] text-[var(--text-secondary)] hover:text-[var(--text-primary)]'}"
        >
          <svg viewBox="0 0 24 24" width="13" height="13" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" class="shrink-0 opacity-75" aria-hidden="true">
            <path d="M4 6h16M7 12h10M10 18h4" />
          </svg>
          <span>{engineFilterShortLabel(engineFilter)}</span>
          <svg viewBox="0 0 24 24" width="11" height="11" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round" class="shrink-0 opacity-65 transition-transform duration-150 {engineMenuOpen ? 'rotate-180' : ''}" aria-hidden="true">
            <path d="m6 9 6 6 6-6" />
          </svg>
        </button>

        {#if engineMenuOpen}
          <!-- svelte-ignore a11y_click_events_have_key_events -->
          <div
            use:portal
            data-dl-engine-menu="true"
            role="listbox"
            tabindex="-1"
            onclick={(e) => e.stopPropagation()}
            style="top: {engineMenuPos.top}px; right: {engineMenuPos.right}px;"
            class="glass-float k-anim-menu fixed z-[65] min-w-[9.5rem] space-y-0.5 rounded-xl p-1 text-xs"
          >
            {#each filterOptions as [val, lbl] (val)}
              {@const count = val === 'all' ? tasks.length : tasks.filter((t) => t.engine === val).length}
              <button
                type="button"
                role="option"
                aria-selected={engineFilter === val}
                onclick={() => {
                  setEngineFilter(val as any);
                  setEngineMenuOpen(false);
                }}
                class="k-tap flex w-full items-center justify-between gap-3 rounded-lg px-2.5 py-2 text-left transition-colors {engineFilter === val ? 'bg-[var(--accent-15)] font-medium text-[var(--accent)]' : 'hover:bg-[var(--surface-hover)]'}"
              >
                <span class="truncate">{lbl}</span>
                <span class="flex shrink-0 items-center gap-1.5 tabular-nums">
                  <span class="text-[11px] opacity-55">{count}</span>
                    {#if engineFilter === val}
                      <svg viewBox="0 0 24 24" width="13" height="13" fill="none" stroke="currentColor" stroke-width="2.4" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M20 6 9 17l-5-5" /></svg>
                    {/if}
                </span>
              </button>
            {/each}
          </div>
        {/if}
      </div>
    {/if}
  </div>

  {#if toast}
    <div
      use:portal
      class="k-toast k-anim-rise pointer-events-none fixed left-1/2 z-[125] max-w-[calc(100vw-2rem)] -translate-x-1/2 {toast.kind === 'err' ? 'k-toast-err' : 'k-toast-ok'}"
      style="top: calc(0.85rem + env(safe-area-inset-top, 0px));"
    >{toast.text}</div>
  {/if}

  {#if marqueeBox}
    <div
      class="pointer-events-none fixed z-30 rounded-lg border-[1.5px] border-[var(--accent)] bg-[var(--accent-15)]"
      style="left: {marqueeBox.left}px; top: {marqueeBox.top}px; width: {marqueeBox.width}px; height: {marqueeBox.height}px;"
    ></div>
  {/if}

  <!-- 加载过渡骨架动画 -->
  {#if initialLoading}
    <div class="grid grid-cols-1 gap-2.5 lg:grid-cols-2 lg:gap-3.5">
      {#each [1, 2, 3, 4] as _}
        <div class="glass-panel animate-pulse space-y-3 rounded-2xl px-4 py-3.5">
          <div class="flex items-center justify-between gap-3">
            <div class="h-4 w-2/3 rounded-lg bg-black/8 dark:bg-white/10"></div>
            <div class="h-5 w-16 rounded-full bg-black/8 dark:bg-white/10"></div>
          </div>
          <div class="h-1 w-full rounded-full bg-black/8 dark:bg-white/10"></div>
          <div class="flex items-center justify-between">
            <div class="h-3 w-32 rounded bg-black/6 dark:bg-white/8"></div>
            <div class="flex gap-1.5">
              <div class="h-7 w-12 rounded-full bg-black/6 dark:bg-white/8"></div>
              <div class="h-7 w-12 rounded-full bg-black/6 dark:bg-white/8"></div>
            </div>
          </div>
        </div>
      {/each}
    </div>
  {:else}
  <!-- 精致任务卡片列表（桌面高分屏双栏工作台布局） -->
  <div bind:this={tasksListEl} class="grid grid-cols-1 gap-2.5 lg:grid-cols-2 lg:gap-3.5">
    {#each filteredTasks as t (t.engine + ':' + t.id)}
      {@const st = statusMeta(t)}
      {@const done = isFinished(t)}
      {@const eta = fmtEta(t)}
      {@const checked = selectedKeys.has(taskKey(t))}
      <!-- svelte-ignore a11y_no_static_element_interactions -->
      <!-- svelte-ignore a11y_click_events_have_key_events -->
      <div
        data-dl-card="true"
        data-dl-key={taskKey(t)}
        onclick={(e) => onTaskCardClick(e, t)}
        oncontextmenu={(e) => openTaskCtxMenu(e, t)}
        onpointerdown={(e) => startTaskLongPress(t, e)}
        onpointermove={moveTaskLongPress}
        onpointerup={cancelTaskLongPress}
        onpointercancel={cancelTaskLongPress}
        onpointerleave={cancelTaskLongPress}
        style="-webkit-touch-callout: none;"
        class="group glass-panel k-cv-dl-card k-view-enter min-w-0 select-none space-y-2.5 rounded-xl px-4 py-3.5 transition-colors {selectMode ? 'cursor-pointer ' : ''}{selectMode && checked ? 'ring-2 ring-[var(--accent)]' : ''}"
      >
        <!-- 标题与状态 -->
        <div class="flex items-start justify-between gap-2.5">
          <div class="flex min-w-0 flex-1 items-start gap-2.5">
            <div class="mt-0.5 flex h-4 w-4 shrink-0 items-center justify-center">
              {#if selectMode}
                <input
                  type="checkbox"
                  checked={checked}
                  onchange={() => toggleTaskSelected(t)}
                  class="h-4 w-4 cursor-pointer accent-[var(--accent)]"
                />
              {:else}
                <span class="h-2 w-2 rounded-full {st.dot} sm:group-hover:hidden"></span>
                <input
                  type="checkbox"
                  checked={false}
                  onchange={() => toggleTaskSelected(t)}
                  class="hidden h-4 w-4 cursor-pointer accent-[var(--accent)] sm:group-hover:block"
                />
              {/if}
            </div>
            <div class="min-w-0 flex-1">
              <div class="line-clamp-2 text-[14px] font-medium leading-snug break-all">
                {t.name}
              </div>
              {#if t.status === 'error' && t.error_message}
                <div class="mt-0.5 line-clamp-2 break-words text-[11px] text-red-500/90 dark:text-red-400/90" title={t.error_message}>
                  {t.error_message}
                </div>
              {/if}
            </div>
          </div>
          <div class="flex shrink-0 items-center gap-1.5">
            <span class="k-pill h-5 shrink-0 whitespace-nowrap rounded-full bg-black/6 px-2 text-[10px] font-medium uppercase opacity-70 dark:bg-white/10">
              {engineLabel(t.engine)}
            </span>
            <span class="k-pill h-5 shrink-0 whitespace-nowrap rounded-full px-2.5 text-[10px] font-medium {st.badge}">
              {st.label}
            </span>
          </div>
        </div>

        <!-- 极简细进度条 -->
        <div class="h-1 w-full overflow-hidden rounded-full bg-black/8 dark:bg-white/10">
          <div
            class="h-full w-full rounded-full transition-[transform,background-color] duration-300 {st.bar}"
            style="transform: translate3d({displayProgress(t) - 100}%, 0, 0)"
          ></div>
        </div>

        <!-- 体积进度与实时速率（独立单行，永不换行挤压） -->
        <div class="flex items-center justify-between gap-2 overflow-hidden whitespace-nowrap text-[11px] tabular-nums">
          <span
            class="min-w-0 truncate opacity-70"
            title={done ? fmtSize(t.total_size) : `${fmtSize(t.completed_size)} / ${fmtSize(t.total_size)} · ${displayProgress(t).toFixed(1)}%`}
          >
            {done ? fmtSize(t.total_size) : `${fmtSize(t.completed_size)} / ${fmtSize(t.total_size)} · ${displayProgress(t).toFixed(1)}%`}
          </span>
          {#if (!done && t.dl_speed > 0) || eta}
            <div class="flex shrink-0 items-center gap-2 whitespace-nowrap">
              {#if !done && t.dl_speed > 0}
                <span class="font-semibold text-[var(--accent)]">↓ {fmtSpeed(t.dl_speed)}</span>
              {/if}
              {#if eta}
                <span class="opacity-60">{eta}</span>
              {/if}
            </div>
          {/if}
        </div>

        <!-- 完成时间 + 精简动作栏（严格单行两端对齐；迅雷无“最后完整可见”字段不显示） -->
        <div class="flex items-center justify-between gap-2 pt-0.5">
          {#if t.engine !== 'xunlei'}
            <span
              class="min-w-0 truncate text-[10.5px] opacity-50 tabular-nums"
              title={`${appStore.t('dl.seenComplete')}: ${fmtSeenComplete(t.seen_complete)}`}
            >
              {appStore.t('dl.seenComplete')}: {fmtSeenComplete(t.seen_complete)}
            </span>
          {:else if fmtCreatedAt(t.created_at)}
            <span
              class="min-w-0 truncate text-[10.5px] opacity-50 tabular-nums"
              title={`${appStore.t('dl.createdAt')}: ${fmtCreatedAt(t.created_at)}`}
            >
              {appStore.t('dl.createdAt')} {fmtCreatedAt(t.created_at)}
            </span>
          {:else}
            <span class="min-w-0 flex-1"></span>
          {/if}

          <div class="flex shrink-0 items-center gap-1.5 whitespace-nowrap text-[11px] font-medium">
            <button
              onclick={() => openTaskFiles(t)}
              class="k-pill k-tap h-7 shrink-0 rounded-full bg-black/6 px-3 opacity-85 hover:bg-black/10 hover:opacity-100 dark:bg-white/10 dark:hover:bg-white/15"
            >{appStore.t('dl.btnFiles')}</button>

            {#if t.status === 'error'}
              <button
                onclick={() => actTask(t, 'retry')}
                disabled={retryingKeys.has(taskKey(t))}
                class="k-pill k-tap h-7 shrink-0 rounded-full bg-[var(--accent-15)] px-3 text-[var(--accent)] hover:bg-[var(--accent-25)] disabled:opacity-50"
              >{retryingKeys.has(taskKey(t)) ? appStore.t('dl.retrying') : appStore.t('dl.retry')}</button>
            {:else if t.status === 'paused'}
              <button
                onclick={() => actTask(t, 'resume')}
                class="k-pill k-tap h-7 shrink-0 rounded-full bg-emerald-500/15 px-3 text-emerald-500 hover:bg-emerald-500/25 dark:text-emerald-400"
              >{appStore.t('dl.btnResume')}</button>
            {:else if t.status === 'downloading' || t.status === 'seeding' || t.status === 'metadata' || t.status === 'queued' || t.status === 'checking'}
              <button
                onclick={() => actTask(t, 'pause')}
                class="k-pill k-tap h-7 shrink-0 rounded-full bg-amber-500/15 px-3 text-amber-500 hover:bg-amber-500/25 dark:text-amber-400"
              >{t.status === 'seeding' ? appStore.t('dl.btnStop') : appStore.t('dl.btnPause')}</button>
            {/if}

            <button
              onclick={() => (deleteConfirm = { tasks: [t], deleteFiles: false, busy: false })}
              class="k-pill k-tap h-7 shrink-0 rounded-full bg-red-500/10 px-3 text-red-500 hover:bg-red-500/20 dark:text-red-400"
            >{appStore.t('common.delete')}</button>
          </div>
        </div>
      </div>
    {:else}
      <div class="glass-panel k-view-enter col-span-full space-y-3 rounded-xl p-10 text-center text-xs">
        {#if enginesLoaded && engines.length === 0}
          <div class="text-sm font-medium">{appStore.t('dl.noEngineTitle')}</div>
          <div class="opacity-60">{appStore.t('dl.noEngineDesc')}</div>
          {#if appStore.user?.role === 'admin'}
            <button
              type="button"
              onclick={() => { appStore.settingsTargetSection = 'downloaders'; appStore.activeTab = 'settings'; }}
              class="k-pill k-tap mt-1 inline-flex h-8 items-center rounded-full bg-[var(--accent)] px-4 font-medium text-white shadow hover:brightness-110"
            >{appStore.t('dl.goConfigure')}</button>
          {/if}
        {:else}
          <div class="opacity-60">{appStore.t('dl.emptyHint')}</div>
        {/if}
      </div>
    {/each}
  </div>
  {/if}
  </div>
</div>

<!-- 底部多选浮岛（参考主界面 FileBrowser，避免选择栏顶动下载任务列表） -->
{#if selectMode && visibleSelectedTasks.length > 0}
  <div
    data-dl-selectbar="true"
    class="k-kb-hide fixed inset-x-3 sm:inset-x-4 z-40 mx-auto max-w-md transition-opacity duration-150 bottom-[calc(1rem+env(safe-area-inset-bottom,0px))]"
  >
    <div class="glass-float k-anim-rise flex h-12 items-center justify-around rounded-full px-1.5 sm:px-2 text-xs font-medium">
      <button
        type="button"
        onclick={exitTaskSelectMode}
        class="k-tap hidden h-8 w-8 shrink-0 items-center justify-center rounded-full opacity-65 hover:bg-black/8 hover:opacity-100 md:flex dark:hover:bg-white/10"
        title={appStore.t('common.cancel')}
        aria-label={appStore.t('common.cancel')}
      >
        <svg viewBox="0 0 24 24" width="15" height="15" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round"><path d="M18 6L6 18M6 6l12 12"/></svg>
      </button>
      {#if pausableSelected.length > 0}
        <button
          type="button"
          onclick={() => void batchControlTasks(pausableSelected, 'pause')}
          class="k-pill k-tap h-8 rounded-full px-2.5 sm:px-3 text-amber-500 hover:bg-amber-500/12 dark:text-amber-400"
        >{appStore.t('dl.btnPause')}</button>
      {/if}
      {#if resumableSelected.length > 0}
        <button
          type="button"
          onclick={() => void batchControlTasks(resumableSelected, 'resume')}
          class="k-pill k-tap h-8 rounded-full px-2.5 sm:px-3 text-emerald-500 hover:bg-emerald-500/12 dark:text-emerald-400"
        >{appStore.t('dl.btnResume')}</button>
      {/if}
      {#if retryableSelected.length > 0}
        <button
          type="button"
          disabled={batchRetrying}
          onclick={() => void batchRetryTasks(retryableSelected)}
          class="k-pill k-tap h-8 rounded-full px-2.5 sm:px-3 text-[var(--accent)] hover:bg-[var(--accent-15)] disabled:opacity-40"
        >{batchRetrying ? appStore.t('dl.retrying') : retryableSelected.length > 1 ? appStore.t('dl.retrySelected', { n: retryableSelected.length }) : appStore.t('dl.retry')}</button>
      {/if}
      <button
        type="button"
        onclick={() => (deleteConfirm = { tasks: visibleSelectedTasks, deleteFiles: false, busy: false })}
        class="k-pill k-tap h-8 rounded-full px-2.5 sm:px-3 text-red-500 hover:bg-red-500/10"
      >{appStore.t('common.delete')}</button>
    </div>
  </div>
{/if}

<!-- PC 端任务右键菜单（参考迅雷客户端交互，支持查看文件/暂停继续/多选/删除） -->
{#if taskCtxMenu}
  {@const ct = taskCtxMenu.task}
  {@const ctSelected = selectedKeys.has(taskKey(ct)) ? filteredTasks.filter((x) => selectedKeys.has(taskKey(x))) : [ct]}
  <!-- svelte-ignore a11y_no_static_element_interactions -->
  <!-- svelte-ignore a11y_click_events_have_key_events -->
  <div
    use:portal
    data-dl-ctxmenu="true"
    onclick={(e) => e.stopPropagation()}
    style="left: {taskCtxMenu.x}px; top: {taskCtxMenu.y}px;"
    class="glass-float k-anim-menu fixed z-[70] w-44 divide-y divide-black/6 overflow-hidden rounded-xl py-1 text-xs shadow-lg dark:divide-white/8"
  >
    <div class="py-0.5">
      <button
        type="button"
        onclick={() => { const target = ct; taskCtxMenu = null; void openTaskFiles(target); }}
        class="flex w-full items-center gap-2 px-3.5 py-2 text-left transition hover:bg-black/6 dark:hover:bg-white/10"
      >{appStore.t('dl.btnFiles')}</button>

      {#if ct.status === 'error'}
        <button
          type="button"
          onclick={() => { const target = ct; taskCtxMenu = null; void actTask(target, 'retry'); }}
          class="flex w-full items-center gap-2 px-3.5 py-2 text-left text-[var(--accent)] transition hover:bg-black/6 dark:hover:bg-white/10"
        >{appStore.t('dl.retry')}</button>
      {:else if ct.status === 'paused'}
        <button
          type="button"
          onclick={() => { const target = ct; taskCtxMenu = null; void actTask(target, 'resume'); }}
          class="flex w-full items-center gap-2 px-3.5 py-2 text-left text-emerald-500 transition hover:bg-black/6 dark:text-emerald-400 dark:hover:bg-white/10"
        >{appStore.t('dl.btnResume')}</button>
      {:else if ct.status === 'downloading' || ct.status === 'seeding' || ct.status === 'metadata' || ct.status === 'queued' || ct.status === 'checking'}
        <button
          type="button"
          onclick={() => { const target = ct; taskCtxMenu = null; void actTask(target, 'pause'); }}
          class="flex w-full items-center gap-2 px-3.5 py-2 text-left text-amber-500 transition hover:bg-black/6 dark:text-amber-400 dark:hover:bg-white/10"
        >{ct.status === 'seeding' ? appStore.t('dl.btnStop') : appStore.t('dl.btnPause')}</button>
      {/if}

      <button
        type="button"
        onclick={() => { const target = ct; taskCtxMenu = null; toggleTaskSelected(target); }}
        class="flex w-full items-center gap-2 px-3.5 py-2 text-left transition hover:bg-black/6 dark:hover:bg-white/10"
      >{appStore.t('dl.select')}</button>
    </div>
    <div class="py-0.5">
      <button
        type="button"
        onclick={() => { const targets = ctSelected; taskCtxMenu = null; deleteConfirm = { tasks: targets, deleteFiles: false, busy: false }; }}
        class="flex w-full items-center gap-2 px-3.5 py-2 text-left text-red-500 transition hover:bg-red-500/10 dark:text-red-400"
      >{ctSelected.length > 1 ? appStore.t('dl.deleteSelected', { n: ctSelected.length }) : appStore.t('common.delete')}</button>
    </div>
  </div>
{/if}

<!-- 新建下载弹窗（统一主界面极简磨砂风格与动效，支持链接与 .torrent 种子文件上传/拖放） -->
{#if showAddModal}
  {@const totalAddCount = linkLines.length + torrentFiles.length}
  <!-- svelte-ignore a11y_no_static_element_interactions -->
  <div
    use:portal
    use:backdropClose={() => (showAddModal = false)}
    ondragover={(e) => { e.preventDefault(); }}
    ondrop={(e) => {
      e.preventDefault();
      if (e.dataTransfer?.files?.length) void addTorrentFileList(e.dataTransfer.files);
    }}
    class="k-anim-backdrop fixed inset-0 z-50 flex items-end justify-center bg-black/60 p-0 sm:items-center sm:p-4"
  >
    <div
      class="glass-float k-anim-sheet flex max-h-[88dvh] w-full max-w-lg flex-col gap-3.5 overflow-y-auto rounded-t-3xl p-4 pb-[calc(1rem+env(safe-area-inset-bottom,0px))] shadow-lg sm:rounded-xl sm:p-5"
    >
      <div class="flex items-center justify-between gap-2">
        <h3 class="text-[16px] font-semibold">{appStore.t('dl.modalTitle')}</h3>
        <button
          type="button"
          onclick={() => (showAddModal = false)}
          class="k-tap flex h-8 w-8 shrink-0 items-center justify-center rounded-full bg-black/6 hover:bg-black/10 dark:bg-white/10 dark:hover:bg-white/15"
          title={appStore.t('common.close')}
          aria-label={appStore.t('common.close')}
        >
          <svg viewBox="0 0 24 24" width="16" height="16" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round"><path d="M18 6L6 18M6 6l12 12" /></svg>
        </button>
      </div>

      <div class="space-y-1.5">
        <div class="flex items-center justify-between gap-2 text-xs opacity-65">
          <span class="truncate">{appStore.t('dl.inputLabel')}</span>
          <div class="flex shrink-0 gap-1.5">
            <button
              type="button"
              onclick={() => torrentInputEl?.click()}
              class="k-pill k-tap h-6 rounded-full bg-[var(--accent-15)] px-2.5 text-[11px] font-medium text-[var(--accent)]"
            >{appStore.t('dl.uploadTorrent')}</button>
            <button onclick={pasteClipboard} class="k-pill k-tap h-6 rounded-full bg-black/6 px-2.5 text-[11px] font-medium dark:bg-white/10">{appStore.t('common.paste')}</button>
            {#if linkText || torrentFiles.length > 0}
              <button onclick={() => { linkText = ''; torrentFiles = []; }} class="k-pill k-tap h-6 rounded-full bg-black/6 px-2.5 text-[11px] dark:bg-white/10">{appStore.t('common.clear')}</button>
            {/if}
          </div>
        </div>
        <input
          bind:this={torrentInputEl}
          type="file"
          accept=".torrent,application/x-bittorrent"
          multiple
          class="hidden"
          onchange={onTorrentInputChange}
        />
        <textarea
          bind:value={linkText}
          oninput={onLinkInput}
          rows="4"
          placeholder={appStore.t('dl.urlPlaceholder')}
          class="k-input w-full resize-none rounded-2xl px-3 py-2.5 text-xs sm:resize-y"
        ></textarea>
          {#if detectedLinkHint}
            <div class="mt-1.5 flex flex-wrap items-center justify-between gap-2 rounded-xl border border-black/8 bg-black/[0.03] px-3 py-1.5 text-[11px] dark:border-white/10 dark:bg-white/[0.04]">
              <span class="opacity-75">
                {appStore.t('dl.detectedProto')}<strong class="font-medium text-[var(--accent)]">{detectedLinkHint.protocol}</strong>
              </span>
              {#if detectedLinkHint.warning}
                <span class="text-amber-600 dark:text-amber-400">{detectedLinkHint.warning}</span>
              {/if}
            </div>
          {/if}
        {#if torrentFiles.length > 0}
          <div class="flex flex-wrap gap-1.5 pt-0.5">
            {#each torrentFiles as tf, idx (tf.name + idx)}
              <div class="inline-flex max-w-full items-center gap-1.5 rounded-full border border-[var(--accent-40)] bg-[var(--accent-10)] px-2.5 py-1 text-[11px] text-[var(--accent)]">
                <span class="truncate font-medium">🌱 {tf.name}</span>
                <span class="shrink-0 opacity-70">{fmtSize(tf.size)}</span>
                <button
                  type="button"
                  onclick={() => (torrentFiles = torrentFiles.filter((_, i) => i !== idx))}
                  class="ml-0.5 shrink-0 opacity-75 hover:opacity-100"
                  title={appStore.t('common.remove')}
                >✕</button>
              </div>
            {/each}
          </div>
        {/if}

        {#if linkLines.length >= 2}
          <div class="rounded-2xl border border-black/8 bg-black/[0.03] p-2.5 text-[11px] dark:border-white/10 dark:bg-white/[0.04]">
            <div class="flex flex-wrap items-center justify-between gap-1.5">
              <div class="flex flex-wrap items-center gap-1.5">
                <span class="font-medium">{appStore.t('dl.detectedTasks', { n: linkLines.length })}</span>
                {#if batchLinkStats.magnet > 0}
                  <span class="rounded-full bg-purple-500/15 px-2 py-0.5 text-[10px] font-medium text-purple-600 dark:text-purple-300">{appStore.t('dl.kindMagnet')} {batchLinkStats.magnet}</span>
                {/if}
                {#if batchLinkStats.http > 0}
                  <span class="rounded-full bg-sky-500/15 px-2 py-0.5 text-[10px] font-medium text-sky-600 dark:text-sky-300">{appStore.t('dl.kindHttp')} {batchLinkStats.http}</span>
                {/if}
                {#if batchLinkStats.thunder > 0}
                  <span class="rounded-full bg-blue-500/15 px-2 py-0.5 text-[10px] font-medium text-blue-600 dark:text-blue-300">{appStore.t('dl.kindThunder')} {batchLinkStats.thunder}</span>
                {/if}
                {#if batchLinkStats.ed2k > 0}
                  <span class="rounded-full bg-amber-500/15 px-2 py-0.5 text-[10px] font-medium text-amber-600 dark:text-amber-300">{appStore.t('dl.kindEd2k')} {batchLinkStats.ed2k}</span>
                {/if}
                {#if batchLinkStats.ftp > 0}
                  <span class="rounded-full bg-emerald-500/15 px-2 py-0.5 text-[10px] font-medium text-emerald-600 dark:text-emerald-300">FTP {batchLinkStats.ftp}</span>
                {/if}
              </div>
              <button
                type="button"
                onclick={() => (showBatchPreviewList = !showBatchPreviewList)}
                class="text-[11px] text-[var(--accent)] hover:underline"
              >{showBatchPreviewList ? appStore.t('dl.hideList') : appStore.t('dl.showList')}</button>
            </div>

            {#if showBatchPreviewList}
              <div class="mt-2 max-h-40 space-y-1 overflow-y-auto pr-1">
                {#each visibleBatchPreview as item, idx (item.url + idx)}
                  <div class="flex items-center justify-between gap-2 rounded-xl bg-black/[0.03] px-2.5 py-1 dark:bg-white/[0.04]">
                    <div class="flex min-w-0 flex-1 items-center gap-1.5">
                      <span class="shrink-0 tabular-nums opacity-45">{idx + 1}.</span>
                      <span class="shrink-0 rounded-md bg-black/8 px-1.5 py-0.5 text-[10px] font-medium opacity-80 dark:bg-white/10">{item.label}</span>
                      <span class="truncate font-medium" title={item.url}>{item.name}</span>
                    </div>
                    <button
                      type="button"
                      onclick={() => removeBatchLinkAt(idx)}
                      class="shrink-0 rounded-full px-1 opacity-55 hover:opacity-100"
                      title={appStore.t('dl.removeLink')}
                    >✕</button>
                  </div>
                {/each}
              </div>
            {/if}

            {#if busyAdd && batchProgress}
              <div class="mt-2 space-y-1">
                <div class="h-1.5 w-full overflow-hidden rounded-full bg-black/10 dark:bg-white/10">
                  <div
                    class="h-full w-full rounded-full bg-[var(--accent)] transition-transform duration-200"
                    style="transform: translate3d({Math.round((batchProgress.done / Math.max(1, batchProgress.total)) * 100) - 100}%, 0, 0)"
                  ></div>
                </div>
              </div>
            {/if}
          </div>
        {/if}
      </div>

      {#if engines.length > 1}
      <div class="grid grid-cols-2 gap-2 text-xs">
        {#each ENGINE_OPTIONS.filter((e) => engines.includes(e.id)) as opt (opt.id)}
          <button
            onclick={() => (addEngine = opt.id)}
            class="k-tap rounded-2xl border px-3 py-2.5 text-left {addEngine === opt.id ? 'border-[var(--accent)] bg-[var(--accent-15)] text-[var(--accent)]' : 'border-black/10 dark:border-white/10'}"
          >
            <div class="font-medium">{opt.label()}</div>
            <div class="text-[10px] opacity-70">{opt.desc()}</div>
          </button>
        {/each}
      </div>
      {/if}

      <div>
        <button
          onclick={() => (showAdvancedDir = !showAdvancedDir)}
          class="text-[11px] text-[var(--accent)] hover:underline"
        >{showAdvancedDir ? appStore.t('dl.hideCustomDir') : appStore.t('dl.showCustomDir')}</button>
        {#if showAdvancedDir}
          <div class="mt-1.5 flex gap-2">
            <input
              bind:value={customSavePath}
              placeholder={defaultDirs[addEngine] || appStore.t('dl.defaultSaveDir')}
              class="k-input min-w-0 flex-1 rounded-xl px-3 py-2 text-xs"
            />
            {#if appStore.user?.role === 'admin'}
              <button
                type="button"
                onclick={openSaveDirPicker}
                class="k-pill k-tap h-9 shrink-0 rounded-xl bg-black/6 px-3 text-xs font-medium hover:bg-black/10 dark:bg-white/10 dark:hover:bg-white/15"
              >{appStore.t('common.chooseDir')}</button>
            {/if}
          </div>
        {/if}
      </div>

      <div class="flex gap-2 pt-1 text-xs">
        {#if totalAddCount <= 1}
          <button
            onclick={inspectBeforeDownload}
            disabled={inspecting || busyAdd || totalAddCount === 0}
            class="k-pill k-tap h-10 flex-1 rounded-full bg-[var(--accent)] font-medium text-white shadow hover:brightness-110 disabled:opacity-50"
          >{inspecting ? appStore.t('dl.inspecting') : appStore.t('dl.inspect')}</button>
          <button
            onclick={directAddAll}
            disabled={inspecting || busyAdd || totalAddCount === 0}
            class="k-pill k-tap h-10 rounded-full bg-black/6 px-4 font-medium hover:bg-black/10 disabled:opacity-50 dark:bg-white/10 dark:hover:bg-white/15"
          >{busyAdd ? appStore.t('dl.submitting') : appStore.t('dl.directDownload')}</button>
        {:else}
          <button
            onclick={directAddAll}
            disabled={busyAdd}
            class="k-pill k-tap h-10 flex-1 rounded-full bg-[var(--accent)] font-medium text-white shadow hover:brightness-110 disabled:opacity-50"
          >{busyAdd && batchProgress ? appStore.t('dl.batchDownloading', batchProgress) : busyAdd ? appStore.t('dl.adding') : appStore.t('dl.batchDownloadBtn', { n: totalAddCount })}</button>
        {/if}
      </div>
    </div>
  </div>
{/if}

<!-- 解析选集与改名弹窗（迅雷风格 + 统一主界面质感与动画） -->
{#if inspectData}
  <div use:portal use:backdropClose={cancelInspected} class="k-anim-backdrop fixed inset-0 z-50 flex items-end justify-center bg-black/65 sm:items-center sm:p-4">
    <div
      class="glass-float k-anim-sheet flex max-h-[88dvh] w-full max-w-2xl flex-col gap-3 rounded-t-3xl p-4 pb-[calc(1rem+env(safe-area-inset-bottom,0px))] shadow-lg sm:rounded-xl sm:p-5"
    >
      <div class="flex items-start justify-between gap-2">
        <div class="min-w-0 flex-1">
            {#if editingTitle}
              <div class="flex items-center gap-1.5">
                <input
                  type="text"
                  bind:value={editedTitle}
                  use:focusSelectStem
                  onkeydown={(e) => {
                    if (e.key === 'Enter') { e.preventDefault(); confirmEditTitle(); }
                    else if (e.key === 'Escape') { e.preventDefault(); e.stopPropagation(); cancelEditTitle(); }
                  }}
                  onblur={confirmEditTitle}
                  class="k-input min-w-0 flex-1 rounded-xl !border-[var(--accent)] px-2.5 py-1 text-sm font-semibold"
                />
                <button
                  type="button"
                  onmousedown={(e) => e.preventDefault()}
                  onclick={confirmEditTitle}
                  class="k-pill k-tap h-7 shrink-0 rounded-full bg-[var(--accent)] px-2.5 text-xs font-medium text-white"
                >✓</button>
                <button
                  type="button"
                  onmousedown={(e) => e.preventDefault()}
                  onclick={cancelEditTitle}
                  class="k-pill k-tap h-7 shrink-0 rounded-full bg-black/6 px-2.5 text-xs dark:bg-white/10"
                >✕</button>
              </div>
            {:else}
              <button
                type="button"
                onclick={startEditTitle}
                class="group w-full rounded-lg text-left transition hover:text-[var(--accent)]"
                title={appStore.t('dl.editTaskNameTip')}
              >
                <span class="text-sm font-semibold leading-snug break-words">{editedTitle || inspectData.title}<svg viewBox="0 0 24 24" width="13" height="13" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" class="ml-1.5 inline-block -translate-y-[1px] align-middle opacity-55 group-hover:text-[var(--accent)] group-hover:opacity-100"><path d="M12 20h9" /><path d="M16.5 3.5a2.12 2.12 0 1 1 3 3L7 19l-4 1 1-4Z" /></svg></span>
              </button>
            {/if}

            <div class="mt-1.5 flex flex-wrap items-center gap-1.5 text-[11px] opacity-70">
              <span>{appStore.t('dl.inspectSummary', { total: inspectData.files.length, sel: selectedIndices.length, size: fmtSize(inspectSelectedBytes) })}</span>
              {#if inspectData.is_magnet && inspectData.files.length === 1}
                <span class="k-pill h-5 rounded-full bg-black/6 px-2 text-[10px] dark:bg-white/10">
                  {appStore.t('dl.singleFileTorrent')}
                </span>
              {/if}
              {#if inspectAdCount > 0}
                <span class="k-pill h-5 rounded-full bg-amber-500/15 px-2 text-[10px] text-amber-500 dark:text-amber-400">
                  {appStore.t('dl.markedAds', { n: inspectAdCount })}
                </span>
              {/if}
            </div>
          </div>
        <button
          type="button"
          disabled={committing}
          onclick={cancelInspected}
          class="k-tap flex h-8 w-8 shrink-0 items-center justify-center rounded-full bg-black/6 hover:bg-black/10 disabled:opacity-40 dark:bg-white/10 dark:hover:bg-white/15"
          title={appStore.t('common.close')}
          aria-label={appStore.t('common.close')}
        >
          <svg viewBox="0 0 24 24" width="16" height="16" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round"><path d="M18 6L6 18M6 6l12 12" /></svg>
        </button>
      </div>

      <div class="flex flex-wrap items-center justify-between gap-2">
        <div class="flex flex-wrap gap-1.5 text-xs">
          <button
            onclick={() => applyInspectPreset('recommended')}
            class="k-pill k-tap h-7 rounded-full px-3 {inspectPreset === 'recommended' ? 'bg-[var(--accent)] font-medium text-white shadow-xs' : 'bg-black/6 dark:bg-white/10'}"
          >{appStore.t('dl.smartPick')}</button>
          <button
            onclick={() => applyInspectPreset('video')}
            class="k-pill k-tap h-7 rounded-full px-3 {inspectPreset === 'video' ? 'bg-[var(--accent)] font-medium text-white shadow-xs' : 'bg-black/6 dark:bg-white/10'}"
          >{appStore.t('dl.videoOnly')}</button>
          <button
            onclick={() => applyInspectPreset('all')}
            class="k-pill k-tap h-7 rounded-full px-3 {inspectPreset === 'all' ? 'bg-[var(--accent)] font-medium text-white shadow-xs' : 'bg-black/6 dark:bg-white/10'}"
          >{appStore.t('common.selectAll')}</button>
          <button
            onclick={() => applyInspectPreset('none')}
            class="k-pill k-tap h-7 rounded-full px-3 {inspectPreset === 'none' ? 'bg-[var(--accent)] font-medium text-white shadow-xs' : 'bg-black/6 dark:bg-white/10'}"
          >{appStore.t('common.unselectNone')}</button>
        </div>

        {#if inspectData.files.length > 1}
          <div class="inline-flex items-center gap-1 rounded-full bg-black/5 p-0.5 text-[11px] dark:bg-white/10">
            <button
              onclick={() => (inspectCatTab = 'all')}
              class="k-pill k-tap h-6 rounded-full px-2.5 {inspectCatTab === 'all' ? 'bg-white font-medium text-zinc-900 shadow-xs dark:bg-zinc-800 dark:text-white' : 'opacity-70'}"
            >{appStore.t('dl.tabAll')} {inspectData.files.length}</button>
            <button
              onclick={() => (inspectCatTab = 'video')}
              class="k-pill k-tap h-6 rounded-full px-2.5 {inspectCatTab === 'video' ? 'bg-white font-medium text-zinc-900 shadow-xs dark:bg-zinc-800 dark:text-white' : 'opacity-70'}"
            >{appStore.t('dl.filterMedia')} {inspectVideoOrSubCount}</button>
            {#if inspectOtherCount > 0}
              <button
                onclick={() => (inspectCatTab = 'other')}
                class="k-pill k-tap h-6 rounded-full px-2.5 {inspectCatTab === 'other' ? 'bg-white font-medium text-zinc-900 shadow-xs dark:bg-zinc-800 dark:text-white' : 'opacity-70'}"
              >{appStore.t('dl.filterOther')} {inspectOtherCount}</button>
            {/if}
          </div>
        {/if}
      </div>

      <div class="min-h-0 flex-1 space-y-1.5 overflow-y-auto pr-0.5">
        {#each visibleInspectFiles as f (f.index)}
          {@const cm = catMeta(f.category)}
          {@const checked = selectedIndexSet.has(f.index)}
          {@const curPath = currentFilePath(f)}
          {@const parts = splitPath(curPath)}
          {@const isRenamed = Boolean(fileRenames[f.index] && fileRenames[f.index] !== f.name)}
          <div
            class="flex items-center gap-2 rounded-2xl border p-2.5 text-xs transition {checked ? 'border-[var(--accent-60)] bg-[var(--accent-10)]' : 'border-black/8 bg-black/[0.02] dark:border-white/10 dark:bg-white/[0.04]'} {f.is_ad ? 'opacity-75' : ''}"
          >
            <button
              type="button"
              onclick={() => toggleInspectIndex(f.index)}
              class="k-tap flex shrink-0 items-center gap-2 py-0.5"
              title={appStore.t('dl.toggleCheckTip')}
            >
              <input
                type="checkbox"
                checked={checked}
                tabindex="-1"
                class="pointer-events-none h-4 w-4 shrink-0 accent-[var(--accent)]"
              />
              <span class="k-pill h-5 shrink-0 rounded-full px-2 text-[10px] font-medium {cm.cls}">{cm.label}</span>
              {#if f.is_ad && f.category !== 'ad'}
                <span class="k-pill h-5 shrink-0 rounded-full bg-red-500/15 px-2 text-[10px] font-medium text-red-600 dark:text-red-400">{appStore.t('dl.adSample')}</span>
              {/if}
            </button>

            <div class="min-w-0 flex-1">
              {#if editingFileIdx === f.index}
                <div class="flex items-center gap-1">
                  <input
                    type="text"
                    bind:value={editingFileDraft}
                    use:focusSelectStem
                    onkeydown={(e) => {
                      if (e.key === 'Enter') { e.preventDefault(); confirmEditFile(f); }
                      else if (e.key === 'Escape') { e.preventDefault(); e.stopPropagation(); cancelEditFile(); }
                    }}
                    onblur={() => confirmEditFile(f)}
                    class="k-input min-w-0 flex-1 rounded-lg !border-[var(--accent)] px-2 py-1 text-xs"
                  />
                  <button
                    type="button"
                    onmousedown={(e) => e.preventDefault()}
                    onclick={() => confirmEditFile(f)}
                    class="k-pill k-tap h-6 shrink-0 rounded-full bg-[var(--accent)] px-2.5 text-[11px] font-medium text-white"
                  >✓</button>
                  <button
                    type="button"
                    onmousedown={(e) => e.preventDefault()}
                    onclick={cancelEditFile}
                    class="k-pill k-tap h-6 shrink-0 rounded-full bg-black/8 px-2.5 text-[11px] dark:bg-white/10"
                  >✕</button>
                </div>
              {:else}
                <button
                  type="button"
                  onclick={() => startEditFile(f)}
                  class="group block w-full text-left"
                  title={appStore.t('dl.editFileNameTip')}
                >
                  {#if parts.dir}
                    <span class="block max-w-full truncate text-[10px] opacity-45">{parts.dir}</span>
                  {/if}
                  <span class="block w-full break-all leading-snug group-hover:text-[var(--accent)]">
                    {parts.base}{#if isRenamed}<span class="k-pill ml-1.5 inline-flex h-4.5 align-middle rounded-full bg-emerald-500/15 px-2 text-[9px] font-medium text-emerald-500">{appStore.t('dl.renamedTag')}</span>{:else}<svg viewBox="0 0 24 24" width="12" height="12" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" class="ml-1 inline-block -translate-y-[1px] align-middle opacity-50 group-hover:text-[var(--accent)] group-hover:opacity-100"><path d="M12 20h9" /><path d="M16.5 3.5a2.12 2.12 0 1 1 3 3L7 19l-4 1 1-4Z" /></svg>{/if}
                  </span>
                </button>
              {/if}
            </div>

            <span class="shrink-0 text-[11px] opacity-60 tabular-nums">{fmtSize(f.size)}</span>
          </div>
        {/each}
      </div>

      <div class="flex gap-2 pt-1 text-xs">
        <button
          onclick={cancelInspected}
          disabled={committing}
          class="k-pill k-tap h-10 rounded-full bg-black/6 px-5 font-medium hover:bg-black/10 disabled:opacity-40 dark:bg-white/10 dark:hover:bg-white/15"
        >{appStore.t('common.cancel')}</button>
        <button
          onclick={commitInspected}
          disabled={committing || selectedIndices.length === 0}
          class="k-pill k-tap h-10 flex-1 rounded-full bg-[var(--accent)] font-medium text-white shadow hover:brightness-110 disabled:opacity-50"
        >{committing ? appStore.t('dl.starting') : appStore.t('dl.startDownloadWithSize', { size: fmtSize(inspectSelectedBytes) })}</button>
      </div>
    </div>
  </div>
{/if}

<!-- 文件列表 / 选集弹窗（下载完成后点击任意文件直接打开，与文件管理器一致） -->
{#if filesSheet}
  {@const parentDone = isFinished(filesSheet.task)}
  <div use:portal use:backdropClose={closeFilesSheet} class="k-anim-backdrop fixed inset-0 z-50 flex items-end justify-center bg-black/60 sm:items-center sm:p-4">
    <div
      class="glass-float k-anim-sheet flex max-h-[82dvh] w-full max-w-2xl flex-col gap-3 rounded-t-3xl p-4 pb-[calc(1rem+env(safe-area-inset-bottom,0px))] shadow-lg sm:rounded-xl sm:p-5"
    >
      <div class="flex items-center justify-between gap-2 border-b border-black/8 pb-2.5 dark:border-white/10">
        <div class="min-w-0">
          <div class="truncate text-sm font-semibold">{filesSheet.task.name}</div>
          <div class="flex items-center gap-2 text-[11px] opacity-55 tabular-nums">
            <span>{appStore.t('dl.totalFilesCount', { n: filesSheet.files.length })}</span>
            {#if !parentDone && filesSheet.task.dl_speed > 0}
              <span class="font-medium text-[var(--accent)] opacity-100">↓ {fmtSpeed(filesSheet.task.dl_speed)}</span>
            {/if}
          </div>
        </div>
        <button
          type="button"
          onclick={closeFilesSheet}
          class="k-tap flex h-8 w-8 shrink-0 items-center justify-center rounded-full bg-black/6 hover:bg-black/10 dark:bg-white/10 dark:hover:bg-white/15"
          title={appStore.t('common.close')}
          aria-label={appStore.t('common.close')}
        >
          <svg viewBox="0 0 24 24" width="16" height="16" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round"><path d="M18 6L6 18M6 6l12 12" /></svg>
        </button>
      </div>

      <div class="min-h-[240px] flex-1 space-y-1.5 overflow-y-auto pr-0.5">
        {#if filesSheet.loading}
          <div class="flex min-h-[220px] items-center justify-center text-xs opacity-55">{appStore.t('dl.loadingFiles')}</div>
        {:else if filesSheet.files.length === 0}
          <div class="flex min-h-[220px] items-center justify-center text-xs opacity-55">{appStore.t('dl.noFilesYet')}</div>
        {:else}
          {#each filesSheet.files as f (f.index)}
            {@const cm = catMeta(f.category)}
            {@const fileDone = parentDone || (f.progress || 0) >= 99.999}
            {@const pct = fileDone ? 100 : Math.min(99.9, Math.max(0, Math.floor((f.progress || 0) * 10) / 10))}
            <!-- svelte-ignore a11y_click_events_have_key_events -->
            <!-- svelte-ignore a11y_no_static_element_interactions -->
            <div
              onclick={() => {
                if (filesSheet && fileDone) openTaskFileLikeFs(f, parentDone);
              }}
              class="flex items-center justify-between gap-2.5 rounded-2xl border border-black/8 bg-black/[0.02] p-2.5 text-xs transition dark:border-white/10 dark:bg-white/[0.04] {fileDone ? 'cursor-pointer hover:bg-black/6 dark:hover:bg-white/8' : ''}"
            >
              <div class="min-w-0 flex-1 space-y-1.5">
                <div class="flex items-start gap-2">
                  <span class="k-pill mt-0.5 h-5 shrink-0 rounded-full px-2 text-[10px] font-medium {cm.cls}">{cm.label}</span>
                  <span class="line-clamp-2 min-w-0 flex-1 break-all font-medium">{f.name}</span>
                </div>
                <div class="h-1 w-full overflow-hidden rounded-full bg-black/8 dark:bg-white/10">
                  <div
                    class="h-full w-full rounded-full transition-[transform,background-color] duration-300 {fileDone ? 'bg-emerald-500' : 'bg-[var(--accent)]'}"
                    style="transform: translate3d({pct - 100}%, 0, 0)"
                  ></div>
                </div>
                <div class="flex items-center justify-between gap-2 overflow-hidden whitespace-nowrap text-[11px] tabular-nums">
                  <div class="flex shrink-0 items-center gap-2">
                    <span class="opacity-65">{fmtSize(f.size)} · {pct.toFixed(1)}%</span>
                    {#if !fileDone && (f.dl_speed || 0) > 0}
                      <span class="font-semibold text-[var(--accent)]">↓ {fmtSpeed(f.dl_speed || 0)}</span>
                    {:else if fileDone}
                      <span class="font-medium text-emerald-500 dark:text-emerald-400">{appStore.t('dl.statusCompleted')}</span>
                    {/if}
                  </div>
                  {#if filesSheet?.task.engine !== 'xunlei'}
                    <span class="min-w-0 truncate text-right opacity-55" title={`${appStore.t('dl.seenComplete')}: ${fmtSeenComplete(f.seen_complete)}`}>
                      {appStore.t('dl.seenComplete')}: {fmtSeenComplete(f.seen_complete)}
                    </span>
                  {/if}
                </div>
              </div>
              {#if fileDone}
                <button
                  type="button"
                  onclick={(e) => {
                    e.stopPropagation();
                    filesSheet && openTaskFileLikeFs(f, parentDone);
                  }}
                  class="k-pill k-tap h-7 shrink-0 rounded-full bg-[var(--accent-15)] px-3 font-medium text-[var(--accent)] hover:bg-[var(--accent)] hover:text-white"
                >{appStore.t('fs.open')}</button>
              {/if}
            </div>
          {/each}
        {/if}
      </div>
    </div>
  </div>
{/if}

<!-- 删除确认弹窗（支持单条、多选与一键全部删除） -->
{#if deleteConfirm}
  <div use:portal use:backdropClose={() => { if (!deleteConfirm?.busy) deleteConfirm = null; }} class="k-anim-backdrop fixed inset-0 z-50 flex items-center justify-center bg-black/60 p-4">
    <div
      class="glass-float k-anim-sheet w-full max-w-sm space-y-3.5 rounded-xl p-5 text-xs shadow-lg"
    >
      <div class="flex items-center justify-between gap-2">
        <div class="text-[15px] font-semibold">{appStore.t('dl.deleteTitle')}</div>
        <button
          type="button"
          onclick={() => (deleteConfirm = null)}
          disabled={deleteConfirm.busy}
          class="k-tap flex h-8 w-8 shrink-0 items-center justify-center rounded-full bg-black/6 hover:bg-black/10 disabled:opacity-40 dark:bg-white/10 dark:hover:bg-white/15"
          title={appStore.t('common.close')}
          aria-label={appStore.t('common.close')}
        >
          <svg viewBox="0 0 24 24" width="16" height="16" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round"><path d="M18 6L6 18M6 6l12 12" /></svg>
        </button>
      </div>
      <div class="line-clamp-2 break-all opacity-65">
        {#if deleteConfirm.tasks.length === 1}
          {deleteConfirm.tasks[0].name}
        {:else}
          {appStore.t('dl.deleteBatchConfirm', { n: deleteConfirm.tasks.length })}
        {/if}
      </div>
      <label class="flex cursor-pointer items-center gap-2 rounded-2xl border border-black/8 bg-black/[0.03] p-3 dark:border-white/10 dark:bg-white/[0.04]">
        <input type="checkbox" bind:checked={deleteConfirm.deleteFiles} class="h-4 w-4 accent-red-600" />
        <span class="text-red-500 dark:text-red-400">{appStore.t('dl.deleteWithFiles')}</span>
      </label>
      <div class="flex justify-end gap-2 pt-1">
        <button
          onclick={() => (deleteConfirm = null)}
          disabled={deleteConfirm.busy}
          class="k-pill k-tap h-8 rounded-full bg-black/6 px-4 dark:bg-white/10"
        >{appStore.t('common.cancel')}</button>
        <button
          onclick={confirmDeleteTask}
          disabled={deleteConfirm.busy}
          class="k-pill k-tap h-8 rounded-full bg-red-600 px-4 font-medium text-white shadow hover:bg-red-500 disabled:opacity-50"
        >{deleteConfirm.busy ? appStore.t('common.deleting') : appStore.t('common.confirm')}</button>
      </div>
    </div>
  </div>
{/if}

{#if streamingVideo}
  {#await loadMediaPlayer() then MediaPlayerComp}
    <MediaPlayerComp
      mount={streamingVideo.mount || ''}
      path={streamingVideo.path || ''}
      title={streamingVideo.title}
      onClose={closeStreamingVideo}
    />
  {:catch}
    <div use:portal class="fixed inset-0 z-[95] flex flex-col items-center justify-center gap-3 bg-black/80 p-6 text-sm text-white">
      <p class="opacity-85">{appStore.t('common.actionFailed')}</p>
      <button type="button" onclick={closeStreamingVideo} class="k-pill k-tap h-8 rounded-full bg-white/15 px-4 text-xs">{appStore.t('common.close')}</button>
    </div>
  {/await}
{/if}

{#if openedArchive}
  {#await loadArchiveModal() then ArchiveModalComp}
    <ArchiveModalComp
      mount={openedArchive.mount}
      path={openedArchive.path}
      onClose={() => (openedArchive = null)}
      onExtracted={(tid?: string) => {
        if (tid) {
          taskStore.trackSessionTask(tid);
          void taskStore.sync();
        }
        showToast(appStore.t('dl.extractSubmitted'));
      }}
    />
  {:catch}
    <div use:portal class="fixed inset-0 z-[95] flex flex-col items-center justify-center gap-3 bg-black/70 p-6 text-sm text-white">
      <p class="opacity-85">{appStore.t('common.actionFailed')}</p>
      <button type="button" onclick={() => (openedArchive = null)} class="k-pill k-tap h-8 rounded-full bg-white/15 px-4 text-xs">{appStore.t('common.close')}</button>
    </div>
  {/await}
{/if}

<!-- 离线下载自定义保存目录选择器（与 WebDAV 一致） -->
{#if saveDirPicker}
  <div
    use:portal
    use:backdropClose={() => (saveDirPicker = null)}
    class="k-anim-backdrop fixed inset-0 z-[70] flex items-end justify-center bg-black/60 sm:items-center sm:p-4"
  >
    <div class="glass-float k-anim-sheet flex max-h-[82dvh] w-full max-w-lg flex-col gap-3 rounded-t-3xl p-4 pb-[calc(1rem+env(safe-area-inset-bottom,0px))] text-xs shadow-lg sm:rounded-xl sm:p-5">
      <div class="flex items-center justify-between gap-2">
        <span class="text-sm font-semibold">{appStore.t('dl.chooseSaveDir')}</span>
        <button
          type="button"
          onclick={() => (saveDirPicker = null)}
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
          disabled={!saveDirPicker.parent || saveDirPicker.parent === saveDirPicker.current}
          onclick={() => saveDirPicker && browseSaveDir(saveDirPicker.parent)}
          class="k-pill k-tap h-7 shrink-0 rounded-full bg-black/8 px-2.5 disabled:opacity-35 dark:bg-white/12"
        >↑ {appStore.t('fs.goUp')}</button>
        <span class="min-w-0 flex-1 truncate font-mono text-[11.5px]">{saveDirPicker.current}</span>
      </div>

      <div class="min-h-[240px] flex-1 divide-y divide-black/5 overflow-y-auto rounded-2xl border border-black/8 px-2 dark:divide-white/8 dark:border-white/10">
        {#if saveDirPicker.loading}
          <div class="flex min-h-[220px] items-center justify-center"><ActivitySpinner class="h-5 w-5 opacity-75" label={appStore.t('app.loading')} /></div>
        {:else if saveDirPicker.dirs.length === 0}
          <div class="flex min-h-[220px] items-center justify-center opacity-50">{appStore.t('archive.noSubdirs')}</div>
        {:else}
          {#each saveDirPicker.dirs as d}
            <button
              type="button"
              onclick={() => browseSaveDir(d.path)}
              class="flex w-full items-center justify-between px-2.5 py-2.5 text-left hover:bg-black/5 dark:hover:bg-white/8"
            >
              <span class="truncate font-medium">📁 {d.name}</span>
              <span class="opacity-45">→</span>
            </button>
          {/each}
        {/if}
      </div>

      <div class="flex justify-end gap-2 pt-1">
        <button type="button" onclick={() => (saveDirPicker = null)} class="k-pill k-tap h-9 rounded-full bg-black/6 px-4 dark:bg-white/10">{appStore.t('common.cancel')}</button>
        <button
          type="button"
          onclick={() => {
            if (saveDirPicker) {
              customSavePath = saveDirPicker.current;
              saveDirPicker = null;
            }
          }}
          class="k-pill k-tap h-9 rounded-full bg-[var(--accent)] px-5 font-medium text-white shadow"
        >{appStore.t('common.selectCurDir')}</button>
      </div>
    </div>
  </div>
{/if}
