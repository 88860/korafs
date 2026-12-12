<script lang="ts">
  import { onDestroy, onMount } from 'svelte';
  import { api, type DownloadTask } from '../../shared/api/client';
  import { appStore } from '../../shared/stores/app.svelte';
  import { backdropClose } from '../../shared/actions/backdrop';
  import { portal } from '../../shared/actions/portal';
  import TopMenuButton from '../../shared/components/TopMenuButton.svelte';
    import MediaPlayer from '../player/MediaPlayer.svelte';
  import ArchiveModal from '../fs/ArchiveModal.svelte';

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
    local_mount?: string | null;
    local_path?: string | null;
  }

  let tasks = $state<DownloadTask[]>([]);
  let initialLoading = $state(true);
  let selectMode = $state(false);
  let selectedKeys = $state<Set<string>>(new Set());
  let batchProgress = $state<{ done: number; total: number } | null>(null);
  let refreshSeq = 0;
  let refreshInFlight = false;
  let filesSheetRefreshing = false;
  const recentlyDeleted = new Map<string, number>();
  // 刚提交的磁力链接在 qB/aria2 异步注册完成前（约 0.5~2s）先展示元数据拉取占位，真实任务返回后自动替换
  let pendingMetaTasks = $state<Array<{ task: DownloadTask; hash: string; expiresAt: number }>>([]);

  const taskKey = (t: DownloadTask) => `${t.engine}:${t.id}`;
  function engineLabel(eng: string): string {
    switch (eng) {
      case 'qb': return 'qBittorrent';
      case 'aria2': return 'aria2';
      case 'transmission': return 'Transmission';
      case 'xunlei': return '迅雷';
      default: return eng;
    }
  }
  let engines = $state<string[]>([]);
  let enginesLoaded = $state(false);
  let statusFilter = $state<'all' | 'active' | 'done' | 'error'>('all');
  let engineFilter = $state<'all' | EngineId>('all');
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
      showToast('请选择 .torrent 种子文件', 'err');
      return;
    }
    const loaded: Array<{ name: string; size: number; base64: string }> = [];
    for (const f of list) {
      if (f.size > 10 * 1024 * 1024) {
        showToast(`${f.name} 超过 10MB 限制`, 'err');
        continue;
      }
      loaded.push(await readTorrentFile(f));
    }
    if (loaded.length > 0) {
      torrentFiles = [...torrentFiles, ...loaded];
      if (engines.includes('qb')) addEngine = 'qb';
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

  async function openSaveDirPicker() {
    const initial = customSavePath.trim() || defaultDirs[addEngine] || '/';
    saveDirPicker = { current: initial, parent: '', dirs: [], loading: true };
    await browseSaveDir(initial);
  }

  async function browseSaveDir(targetPath: string) {
    if (!saveDirPicker) return;
    saveDirPicker.loading = true;
    try {
      const res = await api<{ current: string; parent: string; dirs: Array<{ name: string; path: string }> }>(
        `/settings/dirs?path=${encodeURIComponent(targetPath)}`
      );
      if (saveDirPicker) {
        saveDirPicker.current = res.current;
        saveDirPicker.parent = res.parent;
        saveDirPicker.dirs = res.dirs || [];
      }
    } catch (e: any) {
      showToast(appStore.err(e?.message), 'err');
    } finally {
      if (saveDirPicker) saveDirPicker.loading = false;
    }
  }
  let linkText = $state('');
  let addEngine = $state<EngineId>('qb');
  let showAdvancedDir = $state(false);
  let customSavePath = $state('');
  let busyAdd = $state(false);
  let inspecting = $state(false);

  let defaultDirs = $state<Record<EngineId, string>>({ qb: '', aria2: '', transmission: '', xunlei: '' });
  let filesSheetTimer: any = null;

  // 资源解析与去广告选集 + 改名弹窗
  let inspectData = $state<InspectResult | null>(null);
  let inspectUrl = $state('');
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
    mount?: string;
    path?: string;
    engine?: string;
    taskId?: string;
    fileIndex?: number;
    url?: string;
    title: string;
  } | null>(null);
  let openedArchive = $state<{ mount: string; path: string } | null>(null);

  const isFinished = (t: DownloadTask) =>
    t.status === 'completed' || t.status === 'seeding' || (t.progress || 0) >= 99.9;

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
      return { url, kind: 'magnet', label: '磁力', name };
    }
    if (low.startsWith('thunder://')) {
      const inner = decodeThunderLink(url);
      const seg = inner.split(/[?#]/)[0].split('/').pop() || inner.slice(0, 42);
      return { url, kind: 'thunder', label: '迅雷', name: safeDecodeUri(seg) || '迅雷资源' };
    }
    if (low.startsWith('ed2k://')) {
      const parts = url.split('|');
      const name = parts.length >= 3 && parts[2] ? safeDecodeUri(parts[2]) : url.slice(0, 48);
      return { url, kind: 'ed2k', label: '电驴', name };
    }
    if (low.startsWith('ftp://')) {
      const seg = url.split(/[?#]/)[0].split('/').pop() || url;
      return { url, kind: 'ftp', label: 'FTP', name: safeDecodeUri(seg) || url };
    }
    if (low.startsWith('http://') || low.startsWith('https://')) {
      const seg = url.split(/[?#]/)[0].split('/').filter(Boolean).pop() || url;
      return { url, kind: 'http', label: '直链', name: safeDecodeUri(seg) || url };
    }
    return { url, kind: 'other', label: '链接', name: url.slice(0, 56) };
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
    const realIds = new Set(tasks.map((t) => t.id.toLowerCase()));
    const livePending = pendingMetaTasks
      .filter((p) => p.expiresAt > now && (!p.hash || !realIds.has(p.hash.toLowerCase())))
      .map((p) => p.task);
    return [...livePending, ...tasks]
      .filter((t) => {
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

  const activeCount = $derived(tasks.filter((t) => !isFinished(t) && t.status !== 'error').length);
  const doneCount = $derived(tasks.filter((t) => isFinished(t)).length);
  const errorCount = $derived(tasks.filter((t) => t.status === 'error').length);
  const totalDlSpeed = $derived(tasks.reduce((acc, t) => acc + (t.dl_speed || 0), 0));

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
    const sel = new Set(selectedIndices);
    return inspectData.files.filter((f) => sel.has(f.index)).reduce((acc, f) => acc + (f.size || 0), 0);
  });

  function showToast(text: string, kind: 'info' | 'err' = 'info') {
    toast = { text, kind };
    clearTimeout(toastTimer);
    toastTimer = setTimeout(() => (toast = null), 3600);
  }

  const fmtSize = (b: number) => {
    if (!b || b <= 0) return '0 B';
    if (b >= 1073741824) return `${(b / 1073741824).toFixed(2)} GB`;
    if (b >= 1048576) return `${(b / 1048576).toFixed(1)} MB`;
    if (b >= 1024) return `${(b / 1024).toFixed(0)} KB`;
    return `${b} B`;
  };

  const fmtSpeed = (b: number) => (b > 0 ? `${fmtSize(b)}/s` : '0 B/s');

  function fmtEta(t: DownloadTask): string {
    if (t.status !== 'downloading' || !t.dl_speed || t.dl_speed <= 0 || t.total_size <= t.completed_size) return '';
    const sec = Math.round((t.total_size - t.completed_size) / t.dl_speed);
    if (sec < 60) return `剩余 ${sec}秒`;
    if (sec < 3600) return `剩余 ${Math.floor(sec / 60)}分`;
    return `剩余 ${(sec / 3600).toFixed(1)}小时`;
  }

  function statusMeta(t: DownloadTask): { label: string; badge: string; dot: string; bar: string } {
    if (t.status === 'completed') {
      return {
        label: appStore.t('dl.statusCompleted'),
        badge: 'bg-emerald-500/12 text-emerald-500 dark:text-emerald-400',
        dot: 'bg-emerald-500',
        bar: 'bg-emerald-500',
      };
    }
    if (t.status === 'seeding') {
      return {
        label: appStore.t('dl.statusSeeding'),
        badge: 'bg-emerald-500/12 text-emerald-500 dark:text-emerald-400',
        dot: 'bg-emerald-500',
        bar: 'bg-emerald-500',
      };
    }
    if (t.status === 'paused') {
      return {
        label: appStore.t('dl.statusPaused'),
        badge: 'bg-amber-500/12 text-amber-500 dark:text-amber-400',
        dot: 'bg-amber-500',
        bar: 'bg-amber-500',
      };
    }
    if (t.status === 'metadata') {
      return {
        label: appStore.t('dl.statusMetadata'),
        badge: 'bg-sky-500/12 text-sky-500 dark:text-sky-400',
        dot: 'bg-sky-500 animate-pulse',
        bar: 'bg-sky-500',
      };
    }
    if (t.status === 'downloading') {
      return {
        label: appStore.t('dl.statusDownloading'),
        badge: 'bg-[var(--accent-15)] text-[var(--accent)]',
        dot: 'bg-[var(--accent)] animate-pulse',
        bar: 'bg-[var(--accent)]',
      };
    }
    return {
      label: appStore.t('dl.statusError'),
      badge: 'bg-red-500/12 text-red-400',
      dot: 'bg-red-500',
      bar: 'bg-red-500',
    };
  }

  function catMeta(cat: string): { label: string; cls: string } {
    switch (cat) {
      case 'video':
        return { label: '视频', cls: 'bg-[var(--accent-15)] text-[var(--accent)]' };
      case 'subtitle':
        return { label: '字幕', cls: 'bg-emerald-500/15 text-emerald-400' };
      case 'audio':
        return { label: '音频', cls: 'bg-cyan-500/15 text-cyan-400' };
      case 'archive':
        return { label: '压缩包', cls: 'bg-amber-500/15 text-amber-400' };
      case 'image':
        return { label: '图片', cls: 'bg-pink-500/15 text-pink-400' };
      case 'ad':
        return { label: '广告', cls: 'bg-red-500/15 text-red-400' };
      default:
        return { label: '文件', cls: 'bg-zinc-500/15 text-zinc-400' };
    }
  }

  async function refresh(force = false) {
    if (refreshInFlight && !force) return;
    refreshInFlight = true;
    const seq = ++refreshSeq;
    try {
      const list = await api<DownloadTask[]>('/downloads?engine=all');
      if (seq !== refreshSeq) return;
      const now = Date.now();
      for (const [k, exp] of recentlyDeleted.entries()) {
        if (exp <= now) recentlyDeleted.delete(k);
      }
      tasks = list.filter((t) => !recentlyDeleted.has(taskKey(t)));
      // 清理已不存在的选中项，避免状态不同步
      if (selectedKeys.size > 0) {
        const live = new Set(tasks.map(taskKey));
        const next = new Set([...selectedKeys].filter((k) => live.has(k)));
        if (next.size !== selectedKeys.size) selectedKeys = next;
      }
    } catch {
      // 忽略单次轮询失败
    } finally {
      refreshInFlight = false;
      if (initialLoading) initialLoading = false;
    }
  }

  function toggleTaskSelected(t: DownloadTask) {
    const k = taskKey(t);
    const next = new Set(selectedKeys);
    if (next.has(k)) next.delete(k);
    else next.add(k);
    selectedKeys = next;
  }

  function toggleSelectAllTasks() {
    const visibleKeys = filteredTasks.map(taskKey);
    const allSelected = visibleKeys.length > 0 && visibleKeys.every((k) => selectedKeys.has(k));
    if (allSelected) {
      selectedKeys = new Set();
    } else {
      selectedKeys = new Set(visibleKeys);
    }
  }

  function exitTaskSelectMode() {
    selectMode = false;
    selectedKeys = new Set();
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
    try {
      const [list, defs] = await Promise.all([
        api<string[]>('/downloads/engines').catch(() => engines),
        api<{ qb_save_path?: string; aria2_save_path?: string; transmission_save_path?: string; xunlei_save_path?: string; root_dir?: string }>('/downloads/defaults').catch(() => ({})),
      ]);
      engines = list;
      enginesLoaded = true;
      const rootFallback = defs.root_dir || '';
      defaultDirs = {
        qb: defs.qb_save_path || rootFallback,
        aria2: defs.aria2_save_path || rootFallback,
        transmission: defs.transmission_save_path || rootFallback,
        xunlei: defs.xunlei_save_path || rootFallback,
      };
    } catch {
      // ignore
    }
  }

  async function openNewModal() {
    await syncEngines();
    if (engines.length === 0) {
      showToast('未安装或未启用下载器，请先前往「设置 → 下载器」勾选并配置下载器', 'err');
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
        ? { protocol: '迅雷/电驴专链', engine: 'xunlei' }
        : { protocol: '迅雷/电驴专链', engine: null, warning: '此类专链仅「迅雷」支持，请先在设置中启用' };
    }
    if (u.startsWith('magnet:') || /\.torrent(\?|$)/.test(u)) {
      const pick = (['qb', 'transmission', 'aria2', 'xunlei'] as EngineId[]).find((e) => engines.includes(e)) || null;
      return { protocol: 'BT / 磁力 / 种子', engine: pick };
    }
    if (/^(https?|ftps?|sftp):\/\//.test(u)) {
      const pick = (['aria2', 'xunlei', 'qb', 'transmission'] as EngineId[]).find((e) => engines.includes(e)) || null;
      return { protocol: 'HTTP / FTP 直链', engine: pick };
    }
    return { protocol: '通用链接', engine: (engines[0] as EngineId) || null };
  }

  const detectedLinkHint = $derived.by(() => {
    if (torrentFiles.length > 0) {
      const pick = (['qb', 'transmission', 'aria2', 'xunlei'] as EngineId[]).find((e) => engines.includes(e)) || null;
      return { protocol: '.torrent 种子文件', engine: pick, warning: '' };
    }
    const first = linkLines[0] || '';
    if (!first) return null;
    return detectBestEngineForUrl(first);
  });

  function onLinkInput() {
    const first = linkLines[0] || '';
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

  function startEditTitle() {
    if (!inspectData) return;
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
    if (inspectData && !titleDirty) {
      editedTitle = inspectData.title;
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
    try {
      const txt = await navigator.clipboard.readText();
      if (txt?.trim()) {
        linkText = linkText.trim() ? `${linkText.trim()}\n${txt.trim()}` : txt.trim();
        onLinkInput();
      } else {
        showToast('剪贴板为空', 'err');
      }
    } catch {
      showToast('未授权读取剪贴板，请长按输入框粘贴', 'err');
    }
  }

  function activeSavePath(): string | undefined {
    const custom = customSavePath.trim();
    if (custom) return custom;
    const def = defaultDirs[addEngine] || '';
    return def || undefined;
  }

  async function inspectBeforeDownload() {
    if (torrentFiles.length === 1 && linkLines.length === 0) {
      const tf = torrentFiles[0];
      inspecting = true;
      try {
        const res = await api<InspectResult>('/downloads/torrent/inspect', {
          method: 'POST',
          body: JSON.stringify({ engine: addEngine, torrent_base64: tf.base64, filename: tf.name }),
        });
        inspectData = res;
        inspectUrl = '';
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
        torrentFiles = [];
        showAddModal = false;
      } catch (err: any) {
        showToast(appStore.err(err?.message), 'err');
      } finally {
        inspecting = false;
      }
      return;
    }

    const url = linkLines[0];
    if (!url) return;
    inspecting = true;
    try {
      const res = await api<InspectResult>('/downloads/inspect', {
        method: 'POST',
        body: JSON.stringify({ engine: addEngine, url }),
      });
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
    } catch (err: any) {
      showToast(appStore.err(err?.message), 'err');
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
      let autoRenamedName = '';
      if (urls.length === 1) {
        try {
          const res = await api<{ ok: boolean; engine?: string; auto_renamed?: string | null }>('/downloads/add', {
            method: 'POST',
            body: JSON.stringify({ engine: addEngine, url: urls[0], save_path: savePath }),
          });
          addedOk += 1;
          if (res?.auto_renamed) autoRenamedName = res.auto_renamed;
        } catch (e: any) {
          addedFail += 1;
          if (e?.message) lastAddErr = e.message;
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
          } catch (e: any) {
            addedFail += slice.length;
            if (!lastAddErr && e?.message) lastAddErr = e.message;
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
        } catch {
          addedFail += 1;
        }
        if (batchProgress) batchProgress = { done: Math.min(total, urls.length + i + 1), total };
      }
      linkText = '';
      torrentFiles = [];
      showAddModal = false;
      if (addedOk > 0) {
        if (statusFilter === 'done' || statusFilter === 'error') statusFilter = 'all';
        if (engineFilter !== 'all' && engineFilter !== addEngine) engineFilter = 'all';
        const now = Date.now();
        const magnetPending: Array<{ task: DownloadTask; hash: string; expiresAt: number }> = [];
        for (const u of urls) {
          if (u.toLowerCase().startsWith('magnet:')) {
            const btih = u.match(/btih:([a-fA-F0-9]{32,40}|[a-zA-Z2-7]{32})/i)?.[1] || '';
            if (btih) recentlyDeleted.delete(`${addEngine}:${btih.toLowerCase()}`);
            const dn = u.match(/[?&]dn=([^&]+)/i)?.[1];
            const displayName = dn ? safeDecodeUri(dn) : (btih ? `[METADATA] ${btih.slice(0, 12)}...` : appStore.t('dl.statusMetadata'));
            magnetPending.push({
              hash: btih,
              expiresAt: now + 15000,
              task: {
                id: btih || `meta-${now}-${magnetPending.length}`,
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
          pendingMetaTasks = [...magnetPending, ...pendingMetaTasks.filter((p) => p.expiresAt > now)];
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
      await refresh();
      if (addedOk > 0) {
        setTimeout(() => void refresh(), 600);
        setTimeout(() => void refresh(), 1600);
        setTimeout(() => void refresh(), 3200);
      }
    } catch (err: any) {
      showToast(appStore.err(err?.message), 'err');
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
      const titlePayload = cleanTitle && cleanTitle !== inspectData.title ? cleanTitle : undefined;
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
      showToast('已开始高速下载');
      await refresh();
    } catch (err: any) {
      showToast(appStore.err(err?.message), 'err');
    } finally {
      committing = false;
    }
  }

  async function cancelInspected() {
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
    } catch (err: any) {
      showToast(appStore.err(err?.message), 'err');
    } finally {
      if (action === 'retry') {
        const next = new Set(retryingKeys);
        next.delete(k);
        retryingKeys = next;
      }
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
    } catch (err: any) {
      showToast(appStore.err(err?.message), 'err');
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
      await refresh();
    } catch (err: any) {
      showToast(appStore.err(err?.message), 'err');
      if (deleteConfirm) deleteConfirm.busy = false;
    }
  }

  function closeFilesSheet() {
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
    try {
      const files = await api<TaskFileEntry[]>(`/downloads/${t.engine}/${encodeURIComponent(t.id)}/files`);
      if (filesSheet && filesSheet.task.id === t.id && filesSheet.task.engine === t.engine) {
        const latestTask = tasks.find((x) => x.engine === t.engine && x.id === t.id) || t;
        filesSheet = { task: latestTask, files, loading: false };
      }
    } catch {
    } finally {
      filesSheetRefreshing = false;
    }
  }

  async function openTaskFiles(t: DownloadTask) {
    closeFilesSheet();
    appStore.pushNavLayer('dl-files');
    filesSheet = { task: t, files: [], loading: true };
    try {
      const files = await api<TaskFileEntry[]>(`/downloads/${t.engine}/${encodeURIComponent(t.id)}/files`);
      filesSheet = { task: t, files, loading: false };
      if (!isFinished(t)) {
        filesSheetTimer = setInterval(() => {
          if (!document.hidden && filesSheet) void refreshFilesSheetSilent();
        }, 2000);
      }
    } catch (err: any) {
      closeFilesSheet();
      showToast(err?.message || '读取文件列表失败', 'err');
    }
  }

  async function openTaskFileLikeFs(t: DownloadTask, f: TaskFileEntry, taskCompleted: boolean) {
    const ext = (f.name.includes('.') ? f.name.split('.').pop()! : '').toLowerCase();
    const isFileDone = taskCompleted || (f.progress || 0) >= 99.9;
    if (!isFileDone) {
      showToast('该文件尚未下载完成，完成后可直接打开', 'err');
      return;
    }

    const m = f.local_mount || '';
    const p = f.local_path || '';
    if (f.category === 'video' || f.category === 'audio' || ['mp4', 'mkv', 'webm', 'avi', 'mov', 'ts', 'mp3', 'flac', 'wav', 'm4a'].includes(ext)) {
      if (m && p) {
        closeFilesSheet();
        streamingVideo = { mount: m, path: p, title: f.name.split('/').pop() || f.name };
      } else {
        showToast('该文件不在当前账号授权的管理目录内', 'err');
      }
      return;
    }

    if (!m || !p) {
      showToast('该文件不在当前账号授权的管理目录内', 'err');
      return;
    }

    if (['zip', 'rar', '7z', 'tar', 'gz', 'cbz'].includes(ext)) {
      filesSheet = null;
      openedArchive = { mount: m, path: p };
      return;
    }

    if (
      ['docx', 'doc', 'xlsx', 'xls', 'csv', 'tsv', 'pptx', 'ppt', 'odt', 'ods', 'odp', 'pdf', 'md', 'markdown', 'txt', 'json', 'yaml', 'yml', 'toml', 'ini', 'xml', 'html', 'css', 'sql', 'sh', 'rs', 'ts', 'js', 'py', 'conf', 'log', 'srt', 'ass', 'vtt'].includes(ext)
    ) {
      window.open(`/?doc=1&mount=${encodeURIComponent(m)}&path=${encodeURIComponent(p)}`, '_blank', 'noopener');
      return;
    }

    if (['jpg', 'jpeg', 'png', 'webp', 'gif', 'bmp', 'svg'].includes(ext)) {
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
    } catch (err: any) {
      showToast(appStore.err(err?.message), 'err');
    }
  }

  onMount(async () => {
    const [list, defs] = await Promise.all([
      api<string[]>('/downloads/engines').catch(() => []),
      api<{ qb_save_path?: string; aria2_save_path?: string; transmission_save_path?: string; xunlei_save_path?: string; root_dir?: string }>('/downloads/defaults').catch(() => ({})),
    ]);
    const rootFallback = defs.root_dir || '';
    defaultDirs = {
      qb: defs.qb_save_path || rootFallback,
      aria2: defs.aria2_save_path || rootFallback,
      transmission: defs.transmission_save_path || rootFallback,
      xunlei: defs.xunlei_save_path || rootFallback,
    };
    engines = list;
    enginesLoaded = true;
    if (list.length) {
      addEngine = list[0] as EngineId;
    }
    appStore.backHandler = () => {
      if (saveDirPicker) { saveDirPicker = null; return true; }
      if (streamingVideo) { streamingVideo = null; return true; }
      if (openedArchive) { openedArchive = null; return true; }
      if (inspectData) { cancelInspected(); return true; }
      if (showAddModal) { showAddModal = false; return true; }
      if (filesSheet) { closeFilesSheet(); return true; }
      if (deleteConfirm && !deleteConfirm.busy) { deleteConfirm = null; return true; }
      if (selectMode) { exitTaskSelectMode(); return true; }
      appStore.activeTab = 'files';
      return true;
    };
    await refresh();
    timer = setInterval(() => {
      if (!document.hidden && engines.length > 0 && !refreshInFlight) void refresh();
    }, 2500);
    document.addEventListener('visibilitychange', onVisChange);
  });

  function onVisChange() {
    if (!document.hidden) { void syncEngines(); void refresh(); }
  }

  onDestroy(() => {
    if (appStore.backHandler) appStore.backHandler = null;
    document.removeEventListener('visibilitychange', onVisChange);
    clearInterval(timer);
    if (filesSheetTimer) clearInterval(filesSheetTimer);
    clearTimeout(toastTimer);
  });
</script>

<div class="mx-auto w-full max-w-[1920px] space-y-3 overflow-x-hidden px-3 pt-2 pb-6 sm:px-6 sm:pt-3.5 lg:px-10 2xl:px-12">
  <!-- 精致顶栏：与主界面像素级对齐（返回、标题、新建 + 位置一致） -->
  <div class="flex h-11 items-center justify-between gap-2">
    <div class="flex min-w-0 items-center gap-2">
      <button
        onclick={() => (appStore.activeTab = 'files')}
        class="k-tap -ml-1 flex h-9 w-9 shrink-0 items-center justify-center rounded-full hover:bg-black/8 dark:hover:bg-white/10"
        title="返回文件"
      >
        <svg viewBox="0 0 24 24" width="21" height="21" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M19 12H5M12 19l-7-7 7-7" /></svg>
      </button>
      <div class="min-w-0">
        <div class="flex items-center gap-2">
          <h1 class="truncate text-[17px] font-semibold leading-tight tracking-tight">离线下载</h1>
          {#if totalDlSpeed > 0}
            <span class="k-pill h-5 rounded-full bg-[var(--accent-15)] px-2 text-[10px] font-medium text-[var(--accent)] tabular-nums">
              ↓ {fmtSpeed(totalDlSpeed)}
            </span>
          {/if}
        </div>
        <div class="text-[11px] opacity-50 tabular-nums">共 {tasks.length} 项</div>
      </div>
    </div>

    <div class="flex shrink-0 items-center gap-1.5">
      {#if filteredTasks.length > 0}
        <button
          onclick={() => (selectMode ? exitTaskSelectMode() : (selectMode = true))}
          class="k-pill k-tap h-8 rounded-full px-3 text-xs font-medium {selectMode ? 'bg-[var(--accent)] text-white shadow' : 'bg-black/6 hover:bg-black/10 dark:bg-white/10 dark:hover:bg-white/15'}"
        >{selectMode ? appStore.t('fs.exitSelect') : appStore.t('dl.select')}</button>
      {/if}
      <button
        onclick={openNewModal}
        class="k-tap flex h-9 w-9 items-center justify-center rounded-full hover:bg-black/8 dark:hover:bg-white/10"
        title={appStore.t('dl.newTask')}
      >
        <svg viewBox="0 0 24 24" width="21" height="21" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round"><path d="M12 5v14M5 12h14" /></svg>
      </button>
      <TopMenuButton />
    </div>
  </div>

  <!-- 紧凑分段筛选栏 -->
  <div class="flex flex-wrap items-center justify-between gap-2 text-xs">
    <div class="glass-panel inline-flex items-center gap-1 rounded-full p-1">
      <button
        onclick={() => setStatusFilter('all')}
        class="k-pill k-tap h-7 rounded-full px-3 {statusFilter === 'all' ? 'bg-[var(--accent)] font-medium text-white shadow-xs' : 'opacity-70 hover:opacity-100'}"
      >全部 {tasks.length}</button>
      <button
        onclick={() => setStatusFilter('active')}
        class="k-pill k-tap h-7 rounded-full px-3 {statusFilter === 'active' ? 'bg-[var(--accent)] font-medium text-white shadow-xs' : 'opacity-70 hover:opacity-100'}"
      >下载中 {activeCount}</button>
      <button
        onclick={() => setStatusFilter('done')}
        class="k-pill k-tap h-7 rounded-full px-3 {statusFilter === 'done' ? 'bg-[var(--accent)] font-medium text-white shadow-xs' : 'opacity-70 hover:opacity-100'}"
      >已完成 {doneCount}</button>
      <button
        onclick={() => setStatusFilter('error')}
        class="k-pill k-tap h-7 rounded-full px-3 {statusFilter === 'error' ? 'bg-red-500 font-medium text-white shadow-xs' : errorCount > 0 ? 'text-red-500 hover:bg-red-500/10 dark:text-red-400' : 'opacity-70 hover:opacity-100'}"
      >{appStore.t('dl.tabError')} {errorCount}</button>
    </div>

    {#if engines.length > 1}
      <div class="glass-panel inline-flex items-center gap-0.5 rounded-full p-1 text-[11px]">
        {#each [['all', '全部'], ['qb', 'qB'], ['aria2', 'aria2'], ['transmission', 'TR'], ['xunlei', '迅雷']] as [val, lbl]}
          {#if val === 'all' || engines.includes(val)}
            <button
              onclick={() => setEngineFilter(val as any)}
              class="k-pill k-tap h-6 rounded-full px-2.5 {engineFilter === val ? 'bg-black/10 font-medium dark:bg-white/15' : 'opacity-60 hover:opacity-100'}"
            >{lbl}</button>
          {/if}
        {/each}
      </div>
    {/if}
  </div>

  {#if selectMode && filteredTasks.length > 0}
    {@const allChecked = filteredTasks.length > 0 && filteredTasks.every((t) => selectedKeys.has(taskKey(t)))}
    {@const selectedList = filteredTasks.filter((t) => selectedKeys.has(taskKey(t)))}
    {@const retryableSelected = selectedList.filter((t) => t.status === 'error')}
    <div class="glass-panel k-anim-dock flex flex-wrap items-center justify-between gap-2 rounded-2xl px-3.5 py-2 text-xs">
      <div class="flex items-center gap-2">
        <button
          type="button"
          onclick={toggleSelectAllTasks}
          class="k-pill k-tap h-7 rounded-full bg-black/6 px-3 font-medium hover:bg-black/10 dark:bg-white/10 dark:hover:bg-white/15"
        >{allChecked ? appStore.t('dl.deselectAll') : appStore.t('dl.selectAll')}</button>
        <span class="opacity-65 tabular-nums">{appStore.t('fs.selectedCount', { n: selectedList.length })}</span>
      </div>
      <div class="flex items-center gap-1.5">
        {#if retryableSelected.length > 0}
          <button
            type="button"
            disabled={batchRetrying}
            onclick={() => batchRetryTasks(retryableSelected)}
            class="k-pill k-tap h-7 rounded-full bg-[var(--accent-15)] px-3 font-medium text-[var(--accent)] hover:bg-[var(--accent-25)] disabled:opacity-40"
          >{batchRetrying ? appStore.t('dl.retrying') : appStore.t('dl.retrySelected', { n: retryableSelected.length })}</button>
        {/if}
        <button
          type="button"
          disabled={selectedList.length === 0}
          onclick={() => (deleteConfirm = { tasks: selectedList, deleteFiles: false, busy: false })}
          class="k-pill k-tap h-7 rounded-full bg-red-600 px-3 font-medium text-white shadow hover:bg-red-500 disabled:opacity-40"
        >{appStore.t('dl.deleteSelected', { n: selectedList.length })}</button>
      </div>
    </div>
  {/if}

  {#if toast}
    <div
      use:portal
      class="k-toast k-anim-dock pointer-events-none fixed left-1/2 z-[85] max-w-[calc(100vw-2rem)] -translate-x-1/2 {toast.kind === 'err' ? 'k-toast-err' : 'k-toast-ok'}"
      style="top: calc(0.85rem + env(safe-area-inset-top, 0px));"
    >{toast.text}</div>
  {/if}

  <!-- 加载过渡骨架动画 -->
  {#if initialLoading}
    <div class="k-loading-bar" aria-hidden="true"></div>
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
  <div class="grid grid-cols-1 gap-2.5 lg:grid-cols-2 lg:gap-3.5">
    {#each filteredTasks as t (t.engine + ':' + t.id)}
      {@const st = statusMeta(t)}
      {@const done = isFinished(t)}
      {@const eta = fmtEta(t)}
      {@const checked = selectedKeys.has(taskKey(t))}
      <div
        class="glass-panel k-cv-dl-card min-w-0 space-y-2.5 rounded-2xl px-4 py-3.5 transition {selectMode && checked ? 'ring-2 ring-[var(--accent)]' : ''}"
      >
        <!-- 标题与状态 -->
        <div class="flex items-start justify-between gap-2.5">
          <div class="flex min-w-0 flex-1 items-start gap-2.5">
            {#if selectMode}
              <input
                type="checkbox"
                checked={checked}
                onchange={() => toggleTaskSelected(t)}
                class="mt-1 h-4 w-4 shrink-0 cursor-pointer accent-[var(--accent)]"
              />
            {:else}
              <span class="mt-1.5 h-2 w-2 shrink-0 rounded-full {st.dot}"></span>
            {/if}
            <div class="min-w-0 flex-1">
              <div class="line-clamp-2 text-[14px] font-medium leading-snug break-all">
                {t.name}
              </div>
              {#if t.status === 'error' && t.error_message}
                <div class="mt-0.5 truncate text-[11px] text-red-500/90 dark:text-red-400/90" title={t.error_message}>
                  {t.error_message}
                </div>
              {/if}
            </div>
          </div>
          <div class="flex shrink-0 items-center gap-1.5">
            <span class="k-pill h-5 rounded-full bg-black/6 px-2 text-[10px] font-medium uppercase opacity-70 dark:bg-white/10">
              {engineLabel(t.engine)}
            </span>
            <span class="k-pill h-5 rounded-full px-2.5 text-[10px] font-medium {st.badge}">
              {st.label}
            </span>
          </div>
        </div>

        <!-- 极简细进度条 -->
        <div class="h-1 w-full overflow-hidden rounded-full bg-black/8 dark:bg-white/10">
          <div
            class="h-full rounded-full transition-all duration-300 {st.bar}"
            style="width: {Math.min(100, Math.max(0, t.progress || 0))}%"
          ></div>
        </div>

        <!-- 体积进度与实时速率 + 精简动作栏 -->
        <div class="flex flex-wrap items-center justify-between gap-2 pt-0.5">
          <div class="flex flex-wrap items-center gap-x-2.5 gap-y-0.5 text-[11px] opacity-65 tabular-nums">
            <span>
              {done ? fmtSize(t.total_size) : `${fmtSize(t.completed_size)} / ${fmtSize(t.total_size)} · ${(t.progress || 0).toFixed(1)}%`}
            </span>
            {#if !done && t.dl_speed > 0}
              <span class="font-medium text-[var(--accent)] opacity-100">↓ {fmtSpeed(t.dl_speed)}</span>
            {/if}
            {#if eta}
              <span>{eta}</span>
            {/if}
          </div>

          <div class="flex flex-wrap items-center gap-1.5 text-[11px] font-medium">
            <button
              onclick={() => openTaskFiles(t)}
              class="k-pill k-tap h-7 rounded-full bg-black/6 px-3 opacity-85 hover:bg-black/10 hover:opacity-100 dark:bg-white/10 dark:hover:bg-white/15"
            >文件</button>

            {#if t.status === 'error'}
              <button
                onclick={() => actTask(t, 'retry')}
                disabled={retryingKeys.has(taskKey(t))}
                class="k-pill k-tap h-7 rounded-full bg-[var(--accent-15)] px-3 text-[var(--accent)] hover:bg-[var(--accent-25)] disabled:opacity-50"
              >{retryingKeys.has(taskKey(t)) ? appStore.t('dl.retrying') : appStore.t('dl.retry')}</button>
            {:else if t.status === 'paused'}
              <button
                onclick={() => actTask(t, 'resume')}
                class="k-pill k-tap h-7 rounded-full bg-emerald-500/15 px-3 text-emerald-500 hover:bg-emerald-500/25 dark:text-emerald-400"
              >继续</button>
            {:else if t.status === 'downloading' || t.status === 'seeding' || t.status === 'metadata'}
              <button
                onclick={() => actTask(t, 'pause')}
                class="k-pill k-tap h-7 rounded-full bg-amber-500/15 px-3 text-amber-500 hover:bg-amber-500/25 dark:text-amber-400"
              >{t.status === 'seeding' ? '停止' : '暂停'}</button>
            {/if}

            <button
              onclick={() => (deleteConfirm = { tasks: [t], deleteFiles: false, busy: false })}
              class="k-pill k-tap h-7 rounded-full bg-red-500/10 px-3 text-red-500 hover:bg-red-500/20 dark:text-red-400"
            >删除</button>
          </div>
        </div>
      </div>
    {:else}
      <div class="glass-panel col-span-full space-y-3 rounded-3xl p-10 text-center text-xs">
        {#if enginesLoaded && engines.length === 0}
          <div class="text-sm font-medium">未安装或未启用下载器</div>
          <div class="opacity-60">请先前往「设置 → 下载器」勾选并应用需要使用的下载器（支持 qBittorrent / aria2 / Transmission / 迅雷）。</div>
          {#if appStore.user?.role === 'admin'}
            <button
              type="button"
              onclick={() => { appStore.settingsTargetSection = 'downloaders'; appStore.activeTab = 'settings'; }}
              class="k-pill k-tap mt-1 inline-flex h-8 items-center rounded-full bg-[var(--accent)] px-4 font-medium text-white shadow hover:brightness-110"
            >前往配置下载器</button>
          {/if}
        {:else}
          <div class="opacity-60">{appStore.t('dl.emptyHint')}</div>
        {/if}
      </div>
    {/each}
  </div>
  {/if}
</div>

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
    class="k-anim-backdrop fixed inset-0 z-50 flex items-end justify-center bg-black/60 p-0 backdrop-blur-sm sm:items-center sm:p-4"
  >
    <div
      class="glass-float k-anim-sheet flex max-h-[88vh] w-full max-w-lg flex-col gap-3.5 overflow-y-auto rounded-t-3xl p-4 shadow-2xl sm:rounded-3xl sm:p-5"
    >
      <div class="flex items-center justify-between gap-2">
        <h3 class="text-[16px] font-semibold">新建下载任务</h3>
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
          <span class="truncate">下载链接 / 种子（支持 magnet / http / .torrent）</span>
          <div class="flex shrink-0 gap-1.5">
            <button
              type="button"
              onclick={() => torrentInputEl?.click()}
              class="k-pill k-tap h-6 rounded-full bg-[var(--accent-15)] px-2.5 text-[11px] font-medium text-[var(--accent)]"
            >上传种子</button>
            <button onclick={pasteClipboard} class="k-pill k-tap h-6 rounded-full bg-black/6 px-2.5 text-[11px] font-medium dark:bg-white/10">粘贴</button>
            {#if linkText || torrentFiles.length > 0}
              <button onclick={() => { linkText = ''; torrentFiles = []; }} class="k-pill k-tap h-6 rounded-full bg-black/6 px-2.5 text-[11px] dark:bg-white/10">清空</button>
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
          placeholder="magnet:?xt=urn:btih:...&#10;https://example.com/movie.mp4&#10;或点击右上角「上传种子」/ 直接拖入 .torrent 文件"
          class="k-input w-full rounded-2xl px-3 py-2.5 text-xs"
        ></textarea>
          {#if detectedLinkHint}
            <div class="mt-1.5 flex flex-wrap items-center justify-between gap-2 rounded-xl border border-black/8 bg-black/[0.03] px-3 py-1.5 text-[11px] dark:border-white/10 dark:bg-white/[0.04]">
              <span class="opacity-75">
                识别协议：<strong class="font-medium text-[var(--accent)]">{detectedLinkHint.protocol}</strong>
              </span>
              {#if detectedLinkHint.warning}
                <span class="text-amber-600 dark:text-amber-400">{detectedLinkHint.warning}</span>
              {:else if detectedLinkHint.engine}
                <span class="text-emerald-600 dark:text-emerald-400">
                  已匹配：{engineLabel(detectedLinkHint.engine)}
                </span>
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
                  title="移除"
                >✕</button>
              </div>
            {/each}
          </div>
        {/if}

        {#if linkLines.length >= 2}
          <div class="rounded-2xl border border-black/8 bg-black/[0.03] p-2.5 text-[11px] dark:border-white/10 dark:bg-white/[0.04]">
            <div class="flex flex-wrap items-center justify-between gap-1.5">
              <div class="flex flex-wrap items-center gap-1.5">
                <span class="font-medium">已识别 {linkLines.length} 个文件任务</span>
                {#if batchLinkStats.magnet > 0}
                  <span class="rounded-full bg-purple-500/15 px-2 py-0.5 text-[10px] font-medium text-purple-600 dark:text-purple-300">磁力 {batchLinkStats.magnet}</span>
                {/if}
                {#if batchLinkStats.http > 0}
                  <span class="rounded-full bg-sky-500/15 px-2 py-0.5 text-[10px] font-medium text-sky-600 dark:text-sky-300">直链 {batchLinkStats.http}</span>
                {/if}
                {#if batchLinkStats.thunder > 0}
                  <span class="rounded-full bg-blue-500/15 px-2 py-0.5 text-[10px] font-medium text-blue-600 dark:text-blue-300">迅雷 {batchLinkStats.thunder}</span>
                {/if}
                {#if batchLinkStats.ed2k > 0}
                  <span class="rounded-full bg-amber-500/15 px-2 py-0.5 text-[10px] font-medium text-amber-600 dark:text-amber-300">电驴 {batchLinkStats.ed2k}</span>
                {/if}
                {#if batchLinkStats.ftp > 0}
                  <span class="rounded-full bg-emerald-500/15 px-2 py-0.5 text-[10px] font-medium text-emerald-600 dark:text-emerald-300">FTP {batchLinkStats.ftp}</span>
                {/if}
              </div>
              <button
                type="button"
                onclick={() => (showBatchPreviewList = !showBatchPreviewList)}
                class="text-[11px] text-[var(--accent)] hover:underline"
              >{showBatchPreviewList ? '收起文件清单' : '展开文件清单'}</button>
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
                      title="移除此链接"
                    >✕</button>
                  </div>
                {/each}
              </div>
            {/if}

            {#if busyAdd && batchProgress}
              <div class="mt-2 space-y-1">
                <div class="h-1.5 w-full overflow-hidden rounded-full bg-black/10 dark:bg-white/10">
                  <div
                    class="h-full rounded-full bg-[var(--accent)] transition-all duration-200"
                    style="width: {Math.round((batchProgress.done / Math.max(1, batchProgress.total)) * 100)}%"
                  ></div>
                </div>
              </div>
            {/if}
          </div>
        {/if}
      </div>

      <div class="grid grid-cols-2 gap-2 text-xs">
        {#if engines.includes('qb')}
          <button
            onclick={() => (addEngine = 'qb')}
            class="k-tap rounded-2xl border px-3 py-2.5 text-left {addEngine === 'qb' ? 'border-[var(--accent)] bg-[var(--accent-15)] text-[var(--accent)]' : 'border-black/10 dark:border-white/10'}"
          >
            <div class="font-medium">qBittorrent</div>
            <div class="text-[10px] opacity-70">BT / 磁力 / 种子</div>
          </button>
        {/if}
        {#if engines.includes('aria2')}
          <button
            onclick={() => (addEngine = 'aria2')}
            class="k-tap rounded-2xl border px-3 py-2.5 text-left {addEngine === 'aria2' ? 'border-[var(--accent)] bg-[var(--accent-15)] text-[var(--accent)]' : 'border-black/10 dark:border-white/10'}"
          >
            <div class="font-medium">aria2</div>
            <div class="text-[10px] opacity-70">HTTP / 批量直链</div>
          </button>
        {/if}
        {#if engines.includes('transmission')}
          <button
            onclick={() => (addEngine = 'transmission')}
            class="k-tap rounded-2xl border px-3 py-2.5 text-left {addEngine === 'transmission' ? 'border-[var(--accent)] bg-[var(--accent-15)] text-[var(--accent)]' : 'border-black/10 dark:border-white/10'}"
          >
            <div class="font-medium">Transmission</div>
            <div class="text-[10px] opacity-70">轻量稳定 BT / PT</div>
          </button>
        {/if}
        {#if engines.includes('xunlei')}
          <button
            onclick={() => (addEngine = 'xunlei')}
            class="k-tap rounded-2xl border px-3 py-2.5 text-left {addEngine === 'xunlei' ? 'border-[var(--accent)] bg-[var(--accent-15)] text-[var(--accent)]' : 'border-black/10 dark:border-white/10'}"
          >
            <div class="font-medium">迅雷</div>
            <div class="text-[10px] opacity-70">磁力 / 迅雷 / ed2k</div>
          </button>
        {/if}
      </div>

      <div>
        <button
          onclick={() => (showAdvancedDir = !showAdvancedDir)}
          class="text-[11px] text-[var(--accent)] hover:underline"
        >{showAdvancedDir ? '收起自定义保存路径' : '指定此次保存路径（可选）'}</button>
        {#if showAdvancedDir}
          <div class="mt-1.5 flex gap-2">
            <input
              bind:value={customSavePath}
              placeholder={defaultDirs[addEngine] || '默认保存目录'}
              class="k-input min-w-0 flex-1 rounded-xl px-3 py-2 text-xs"
            />
            {#if appStore.user?.role === 'admin'}
              <button
                type="button"
                onclick={openSaveDirPicker}
                class="k-pill k-tap h-9 shrink-0 rounded-xl bg-black/6 px-3 text-xs font-medium hover:bg-black/10 dark:bg-white/10 dark:hover:bg-white/15"
              >选择目录</button>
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
          >{inspecting ? '正在解析资源...' : '解析资源'}</button>
          <button
            onclick={directAddAll}
            disabled={inspecting || busyAdd || totalAddCount === 0}
            class="k-pill k-tap h-10 rounded-full bg-black/6 px-4 font-medium hover:bg-black/10 disabled:opacity-50 dark:bg-white/10 dark:hover:bg-white/15"
          >{busyAdd ? '提交中...' : '直接下载'}</button>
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
  <div use:backdropClose={cancelInspected} class="k-anim-backdrop fixed inset-0 z-50 flex items-end justify-center bg-black/65 backdrop-blur-sm sm:items-center sm:p-4">
    <div
      class="glass-float k-anim-sheet flex max-h-[88vh] w-full max-w-2xl flex-col gap-3 rounded-t-3xl p-4 shadow-2xl sm:rounded-3xl sm:p-5"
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
                    else if (e.key === 'Escape') { e.preventDefault(); cancelEditTitle(); }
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
                title="点击修改任务名"
              >
                <span class="text-sm font-semibold leading-snug break-words">{editedTitle || inspectData.title}<svg viewBox="0 0 24 24" width="13" height="13" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" class="ml-1.5 inline-block -translate-y-[1px] align-middle opacity-55 group-hover:text-[var(--accent)] group-hover:opacity-100"><path d="M12 20h9" /><path d="M16.5 3.5a2.12 2.12 0 1 1 3 3L7 19l-4 1 1-4Z" /></svg></span>
              </button>
            {/if}

            <div class="mt-1.5 flex flex-wrap items-center gap-1.5 text-[11px] opacity-70">
              <span>共 {inspectData.files.length} 项 · 已选 {selectedIndices.length} 项 · {fmtSize(inspectSelectedBytes)}</span>
              {#if inspectData.is_magnet && inspectData.files.length === 1}
                <span class="k-pill h-5 rounded-full bg-black/6 px-2 text-[10px] dark:bg-white/10">
                  种子仅含 1 个文件
                </span>
              {/if}
              {#if inspectAdCount > 0}
                <span class="k-pill h-5 rounded-full bg-amber-500/15 px-2 text-[10px] text-amber-500 dark:text-amber-400">
                  已标记 {inspectAdCount} 项广告/杂项（可手动勾选）
                </span>
              {/if}
            </div>
          </div>
        <button
          type="button"
          onclick={cancelInspected}
          class="k-tap flex h-8 w-8 shrink-0 items-center justify-center rounded-full bg-black/6 hover:bg-black/10 dark:bg-white/10 dark:hover:bg-white/15"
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
          >智能选片</button>
          <button
            onclick={() => applyInspectPreset('video')}
            class="k-pill k-tap h-7 rounded-full px-3 {inspectPreset === 'video' ? 'bg-[var(--accent)] font-medium text-white shadow-xs' : 'bg-black/6 dark:bg-white/10'}"
          >仅视频</button>
          <button
            onclick={() => applyInspectPreset('all')}
            class="k-pill k-tap h-7 rounded-full px-3 {inspectPreset === 'all' ? 'bg-[var(--accent)] font-medium text-white shadow-xs' : 'bg-black/6 dark:bg-white/10'}"
          >全选</button>
          <button
            onclick={() => applyInspectPreset('none')}
            class="k-pill k-tap h-7 rounded-full px-3 {inspectPreset === 'none' ? 'bg-[var(--accent)] font-medium text-white shadow-xs' : 'bg-black/6 dark:bg-white/10'}"
          >全不选</button>
        </div>

        {#if inspectData.files.length > 1}
          <div class="inline-flex items-center gap-1 rounded-full bg-black/5 p-0.5 text-[11px] dark:bg-white/10">
            <button
              onclick={() => (inspectCatTab = 'all')}
              class="k-pill k-tap h-6 rounded-full px-2.5 {inspectCatTab === 'all' ? 'bg-white font-medium text-zinc-900 shadow-xs dark:bg-zinc-800 dark:text-white' : 'opacity-70'}"
            >全部 {inspectData.files.length}</button>
            <button
              onclick={() => (inspectCatTab = 'video')}
              class="k-pill k-tap h-6 rounded-full px-2.5 {inspectCatTab === 'video' ? 'bg-white font-medium text-zinc-900 shadow-xs dark:bg-zinc-800 dark:text-white' : 'opacity-70'}"
            >影音 {inspectVideoOrSubCount}</button>
            {#if inspectOtherCount > 0}
              <button
                onclick={() => (inspectCatTab = 'other')}
                class="k-pill k-tap h-6 rounded-full px-2.5 {inspectCatTab === 'other' ? 'bg-white font-medium text-zinc-900 shadow-xs dark:bg-zinc-800 dark:text-white' : 'opacity-70'}"
              >其他 {inspectOtherCount}</button>
            {/if}
          </div>
        {/if}
      </div>

      <div class="min-h-0 flex-1 space-y-1.5 overflow-y-auto pr-0.5">
        {#each visibleInspectFiles as f (f.index)}
          {@const cm = catMeta(f.category)}
          {@const checked = selectedIndices.includes(f.index)}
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
              title="勾选或取消"
            >
              <input
                type="checkbox"
                checked={checked}
                tabindex="-1"
                class="pointer-events-none h-4 w-4 shrink-0 accent-[var(--accent)]"
              />
              <span class="k-pill h-5 shrink-0 rounded-full px-2 text-[10px] font-medium {cm.cls}">{cm.label}</span>
              {#if f.is_ad && f.category !== 'ad'}
                <span class="k-pill h-5 shrink-0 rounded-full bg-red-500/15 px-2 text-[10px] font-medium text-red-400">广告/样片</span>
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
                      else if (e.key === 'Escape') { e.preventDefault(); cancelEditFile(); }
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
                  title="点击修改文件名"
                >
                  {#if parts.dir}
                    <span class="block max-w-full truncate text-[10px] opacity-45">{parts.dir}</span>
                  {/if}
                  <span class="block w-full break-all leading-snug group-hover:text-[var(--accent)]">
                    {parts.base}{#if isRenamed}<span class="k-pill ml-1.5 inline-flex h-4.5 align-middle rounded-full bg-emerald-500/15 px-2 text-[9px] font-medium text-emerald-500">已改名</span>{:else}<svg viewBox="0 0 24 24" width="12" height="12" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" class="ml-1 inline-block -translate-y-[1px] align-middle opacity-50 group-hover:text-[var(--accent)] group-hover:opacity-100"><path d="M12 20h9" /><path d="M16.5 3.5a2.12 2.12 0 1 1 3 3L7 19l-4 1 1-4Z" /></svg>{/if}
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
          class="k-pill k-tap h-10 rounded-full bg-black/6 px-5 font-medium hover:bg-black/10 dark:bg-white/10 dark:hover:bg-white/15"
        >取消</button>
        <button
          onclick={commitInspected}
          disabled={committing || selectedIndices.length === 0}
          class="k-pill k-tap h-10 flex-1 rounded-full bg-[var(--accent)] font-medium text-white shadow hover:brightness-110 disabled:opacity-50"
        >{committing ? '正在启动...' : `立即下载 (${fmtSize(inspectSelectedBytes)})`}</button>
      </div>
    </div>
  </div>
{/if}

<!-- 文件列表 / 选集弹窗（下载完成后点击任意文件直接打开，与文件管理器一致） -->
{#if filesSheet}
  {@const parentDone = isFinished(filesSheet.task)}
  <div use:backdropClose={closeFilesSheet} class="k-anim-backdrop fixed inset-0 z-50 flex items-end justify-center bg-black/60 backdrop-blur-sm sm:items-center sm:p-4">
    <div
      class="glass-float k-anim-sheet flex max-h-[82vh] w-full max-w-2xl flex-col gap-3 rounded-t-3xl p-4 shadow-2xl sm:rounded-3xl sm:p-5"
    >
      <div class="flex items-center justify-between gap-2 border-b border-black/8 pb-2.5 dark:border-white/10">
        <div class="min-w-0">
          <div class="truncate text-sm font-semibold">{filesSheet.task.name}</div>
          <div class="flex items-center gap-2 text-[11px] opacity-55 tabular-nums">
            <span>共 {filesSheet.files.length} 个文件</span>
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

      <div class="min-h-0 flex-1 space-y-1.5 overflow-y-auto pr-0.5">
        {#if filesSheet.loading}
          <div class="py-10 text-center text-xs opacity-55">正在读取文件列表...</div>
        {:else if filesSheet.files.length === 0}
          <div class="py-10 text-center text-xs opacity-55">暂无文件列表（种子可能正在连接元数据）</div>
        {:else}
          {#each filesSheet.files as f}
            {@const cm = catMeta(f.category)}
            {@const fileDone = parentDone || (f.progress || 0) >= 99.9}
            {@const pct = Math.min(100, Math.max(0, fileDone ? 100 : (f.progress || 0)))}
            <!-- svelte-ignore a11y_click_events_have_key_events -->
            <!-- svelte-ignore a11y_no_static_element_interactions -->
            <div
              onclick={() => {
                if (filesSheet && fileDone) openTaskFileLikeFs(filesSheet.task, f, parentDone);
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
                    class="h-full rounded-full transition-all duration-300 {fileDone ? 'bg-emerald-500' : 'bg-[var(--accent)]'}"
                    style="width: {pct.toFixed(1)}%"
                  ></div>
                </div>
                <div class="flex flex-wrap items-center gap-x-2.5 gap-y-0.5 text-[11px] opacity-65 tabular-nums">
                  <span>{fmtSize(f.size)} · {pct.toFixed(1)}%</span>
                  {#if !fileDone && (f.dl_speed || 0) > 0}
                    <span class="font-medium text-[var(--accent)] opacity-100">↓ {fmtSpeed(f.dl_speed || 0)}</span>
                  {:else if fileDone}
                    <span class="font-medium text-emerald-500 opacity-100 dark:text-emerald-400">已完成</span>
                  {/if}
                </div>
              </div>
              {#if fileDone}
                <button
                  type="button"
                  onclick={(e) => {
                    e.stopPropagation();
                    filesSheet && openTaskFileLikeFs(filesSheet.task, f, parentDone);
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
  <div use:portal use:backdropClose={() => { if (!deleteConfirm?.busy) deleteConfirm = null; }} class="k-anim-backdrop fixed inset-0 z-50 flex items-center justify-center bg-black/60 p-4 backdrop-blur-sm">
    <div
      class="glass-float k-anim-sheet w-full max-w-sm space-y-3.5 rounded-3xl p-5 text-xs shadow-2xl"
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
  <MediaPlayer
    mount={streamingVideo.mount || ''}
    path={streamingVideo.path || ''}
    title={streamingVideo.title}
    onClose={() => (streamingVideo = null)}
  />
{/if}

{#if openedArchive}
  <ArchiveModal
    mount={openedArchive.mount}
    path={openedArchive.path}
    onClose={() => (openedArchive = null)}
    onExtracted={() => showToast('解压任务已提交')}
  />
{/if}

<!-- 离线下载自定义保存目录选择器（与 WebDAV 一致） -->
{#if saveDirPicker}
  <div
    use:portal
    use:backdropClose={() => (saveDirPicker = null)}
    class="k-anim-backdrop fixed inset-0 z-[70] flex items-end justify-center bg-black/60 backdrop-blur-sm sm:items-center sm:p-4"
  >
    <div class="glass-float k-anim-sheet flex max-h-[82vh] w-full max-w-lg flex-col gap-3 rounded-t-3xl p-4 text-xs shadow-2xl sm:rounded-3xl sm:p-5">
      <div class="flex items-center justify-between gap-2">
        <span class="text-sm font-semibold">选择保存目录</span>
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

      <div class="min-h-0 flex-1 divide-y divide-black/5 overflow-y-auto rounded-2xl border border-black/8 px-2 dark:divide-white/8 dark:border-white/10">
        {#if saveDirPicker.loading}
          <div class="py-8 text-center opacity-60">{appStore.t('app.loading')}</div>
        {:else if saveDirPicker.dirs.length === 0}
          <div class="py-8 text-center opacity-50">{appStore.t('archive.noSubdirs')}</div>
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
        >选定当前目录</button>
      </div>
    </div>
  </div>
{/if}
