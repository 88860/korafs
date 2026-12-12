<script lang="ts">
  import { onDestroy, onMount } from 'svelte';
  import { api, type FileEntry } from '../../shared/api/client';
  import { appStore, getEffectiveSiteIcon } from '../../shared/stores/app.svelte';
  import { uploadStore, extractDroppedItems } from '../../shared/stores/uploads.svelte';
  import { backdropClose } from '../../shared/actions/backdrop';
  import { lazyThumb, abortPendingThumbs } from '../../shared/actions/thumb';
  import { portal } from '../../shared/actions/portal';
  import { copyText } from '../../shared/utils/clipboard';
  import FileIcon from '../../shared/components/FileIcon.svelte';
  import TopMenuButton from '../../shared/components/TopMenuButton.svelte';
  import MediaPlayer from '../player/MediaPlayer.svelte';
  import ArchiveModal from './ArchiveModal.svelte';

  type SortKey = 'name' | 'mtime' | 'size';

  let viewMode = $state<'grid' | 'list'>('grid');
  let sortBy = $state<SortKey>('name');
  let sortDesc = $state(false);
  let sortMenuOpen = $state(false);
  const addMenuOpen = $derived(appStore.activePopover === 'add');

  let searchOpen = $state(false);
  let searchText = $state('');
  let searchHits = $state<(FileEntry & { mount?: string })[] | null>(null);
  let searching = $state(false);
  let searchTimer: any = null;

  let notice = $state<{ text: string; kind: 'info' | 'err' } | null>(null);
  let noticeTimer: any = null;

  const moreActionOpen = $derived(appStore.activePopover === 'more');
  let uploadInput = $state<HTMLInputElement>();
  let folderUploadInput = $state<HTMLInputElement>();
  let dragDepth = $state(0);
  const isDraggingOver = $derived(dragDepth > 0 && !isReadonly);

  // 主界面显式磁盘容量状态
  let diskInfo = $state<{ total_bytes: number; used_bytes: number; avail_bytes: number; used_percent: number } | null>(null);

  // 多选、框选范围与剪贴板状态
  let selectMode = $state(false);
  let selected = $state<Set<string>>(new Set());
  let lastSelectAnchor = $state<string | null>(null);
  let clipboard = $state<{ mode: 'copy' | 'move'; mount: string; paths: string[] } | null>(null);
  let longPressTimer: any = null;
  let longPressStart: { x: number; y: number } | null = null;
  let suppressNextClick = false;
  let ignoreWindowClickUntil = 0;

  // 鼠标拖拽框选范围
  let entriesSurfaceEl = $state<HTMLElement | null>(null);
  let marqueeStart: { x: number; y: number; additive: boolean; base: Set<string> } | null = null;
  let marqueeBox = $state<{ left: number; top: number; width: number; height: number } | null>(null);

  const isAdmin = $derived(appStore.user?.role === 'admin');
  const isReadonly = $derived(Boolean(appStore.user?.readonly) && !isAdmin);

  // 右键 / 长按菜单 & PC 空白处右键菜单 & 磨砂输入弹窗
  let ctxMenu = $state<{ x: number; y: number; entry: FileEntry & { mount?: string } } | null>(null);
  let blankCtxMenu = $state<{ x: number; y: number } | null>(null);
  let lastPointerType = 'mouse';
  $effect(() => {
    if (appStore.activePopover !== 'ctx' && ctxMenu) {
      ctxMenu = null;
    }
    if (appStore.activePopover !== 'blankctx' && blankCtxMenu) {
      blankCtxMenu = null;
    }
    if (appStore.activePopover !== 'topmenu' && sortMenuOpen) {
      sortMenuOpen = false;
    }
  });
  let inputModal = $state<{
    title: string;
    placeholder: string;
    value: string;
    confirmText: string;
    onConfirm: (val: string) => Promise<void> | void;
  } | null>(null);
  let deleteModal = $state<{ paths: string[]; busy: boolean } | null>(null);

  // 预览与分享配置弹窗
  interface RichShareResult {
    token: string;
    direct_url: string;
    expires_at?: number;
  }
  let shareModal = $state<{
    items: Array<{ mount: string; path: string }>;
    ttlPreset: 1 | 7 | 30 | 0 | -1;
    customDays: number;
    loading: boolean;
    directLinks: string[];
  } | null>(null);
  let playingPath = $state<string | null>(null);
  let archivePath = $state<string | null>(null);

  interface BgJob {
    id: string;
    kind: string;
    status: 'running' | 'done' | 'failed' | 'cancelled';
    progress: number;
    message: string;
    updated_at: number;
  }
  let bgJobs = $state<BgJob[]>([]);
  let compressModal = $state<{ paths: string[]; name: string; format: 'zip' | '7z'; password: string; busy: boolean } | null>(null);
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
  const jobAutoCloseTimers = new Map<string, ReturnType<typeof setTimeout>>();
  const jobFinishedSeenAt = new Map<string, number>();

  function scheduleJobAutoClose(job: BgJob) {
    if (job.status === 'running') {
      const prev = jobAutoCloseTimers.get(job.id);
      if (prev) {
        clearTimeout(prev);
        jobAutoCloseTimers.delete(job.id);
      }
      return;
    }
    if (appStore.dismissedJobIds.has(job.id) || jobAutoCloseTimers.has(job.id)) return;
    const now = Date.now();
    const serverAgeMs = job.updated_at ? Math.max(0, now - job.updated_at * 1000) : 0;
    // 刚完成超过 3.5 秒的历史任务不重新弹出；其余在完成后 3 秒自动消失
    if (!jobFinishedSeenAt.has(job.id) && serverAgeMs >= 3500) {
      appStore.dismissJob(job.id);
      return;
    }
    const firstSeen = jobFinishedSeenAt.get(job.id) ?? now;
    if (!jobFinishedSeenAt.has(job.id)) jobFinishedSeenAt.set(job.id, firstSeen);
    const elapsedMs = Math.max(now - firstSeen, Math.min(serverAgeMs, 1000));
    const remainMs = Math.max(300, 3000 - elapsedMs);
    const t = setTimeout(() => {
      appStore.dismissJob(job.id);
      jobAutoCloseTimers.delete(job.id);
      jobFinishedSeenAt.delete(job.id);
    }, remainMs);
    jobAutoCloseTimers.set(job.id, t);
  }

  $effect(() => {
    for (const job of bgJobs) {
      scheduleJobAutoClose(job);
    }
  });
  let cancellingJobs = $state<Set<string>>(new Set());
  let jobPollTimer: any = null;
  let lastRunningIds = new Set<string>();
  const visibleJobs = $derived(
    isReadonly || appStore.activeTab !== 'files' || Boolean(playingPath) || Boolean(appStore.activeDocument) || Boolean(appStore.activeImage)
      ? []
      : bgJobs.filter((j) => !appStore.dismissedJobIds.has(j.id))
  );

  const extOf = (n: string) => (n.includes('.') ? n.split('.').pop()?.toLowerCase() || '' : '');
  const isVideo = (e: FileEntry) =>
    e.mime.startsWith('video/') ||
    ['mp4', 'm4v', 'mkv', 'webm', 'mov', 'avi', 'flv', 'f4v', 'wmv', 'asf', 'ts', 'm2ts', 'mts', 'mpg', 'mpeg', 'mpe', 'vob', 'rmvb', 'rm', '3gp', '3g2', 'ogv', 'mxf', 'divx'].includes(extOf(e.name));
  const isAudio = (e: FileEntry) => e.mime.startsWith('audio/') || ['flac', 'ape', 'ogg', 'm4a', 'mp3', 'wav', 'opus'].includes(extOf(e.name));
  const isImage = (e: FileEntry) => e.mime.startsWith('image/');
  const isOffice = (e: FileEntry) => ['docx', 'doc', 'xlsx', 'xls', 'csv', 'tsv', 'pptx', 'ppt', 'odt', 'ods', 'odp', 'pdf'].includes(extOf(e.name));
  const isArchive = (e: FileEntry) => ['zip', 'rar', '7z', 'tar', 'gz', 'cbz'].includes(extOf(e.name));
  const isText = (e: FileEntry) => e.mime.startsWith('text/') || ['md', 'markdown', 'txt', 'json', 'yaml', 'yml', 'toml', 'ini', 'xml', 'html', 'css', 'sql', 'sh', 'rs', 'ts', 'js', 'py', 'conf', 'log', 'srt', 'ass', 'vtt'].includes(extOf(e.name));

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

  let sortedEntries = $derived.by(() => {
    const source = searchHits !== null ? searchHits : appStore.entries;
    return [...source].sort((a, b) => {
      if (a.is_dir !== b.is_dir) return a.is_dir ? -1 : 1;
      let cmp = 0;
      if (sortBy === 'size') cmp = a.size - b.size;
      else if (sortBy === 'mtime') cmp = a.mtime - b.mtime;
      else cmp = a.name.localeCompare(b.name, 'zh-CN');
      return sortDesc ? -cmp : cmp;
    });
  });


  let visibleSelectedPaths = $derived(sortedEntries.filter((e) => selected.has(e.path)).map((e) => e.path));
  let allSelected = $derived(sortedEntries.length > 0 && visibleSelectedPaths.length === sortedEntries.length);
  let breadcrumbs = $derived(appStore.currentPath ? appStore.currentPath.split('/') : []);
  let currentTitle = $derived(
    breadcrumbs.length > 0 ? breadcrumbs[breadcrumbs.length - 1] : '全部文件'
  );
  let sortSummary = $derived(
    `${sortBy === 'name' ? '名称' : sortBy === 'mtime' ? '时间' : '大小'} · ${sortDesc ? '降序' : '升序'}`
  );

  async function runSearch(immediate = false) {
    const q = searchText.trim();
    clearTimeout(searchTimer);
    if (!q) {
      searchHits = null;
      searching = false;
      if (selected.size > 0) exitSelectMode();
      return;
    }
    const exec = async () => {
      searching = true;
      try {
        searchHits = await api<(FileEntry & { mount: string })[]>(
          `/fs/search?mount=${encodeURIComponent(appStore.currentMount)}&path=${encodeURIComponent(appStore.currentPath)}&q=${encodeURIComponent(q)}&limit=100`
        );
        if (selected.size > 0) {
          const live = new Set((searchHits ?? []).map((e) => e.path));
          const next = new Set([...selected].filter((p) => live.has(p)));
          if (next.size !== selected.size) selected = next;
          if (next.size === 0) selectMode = false;
        }
      } catch {
        searchHits = null;
      } finally {
        searching = false;
      }
    };
    if (immediate) await exec();
    else searchTimer = setTimeout(exec, 200);
  }

  function closeSearch() {
    searchOpen = false;
    searchText = '';
    searchHits = null;
    if (selected.size > 0) exitSelectMode();
  }

  function goUp() {
    if (searchOpen || searchHits !== null) {
      closeSearch();
      return;
    }
    if (appStore.currentPath) {
      const segs = appStore.currentPath.split('/');
      segs.pop();
      loadDir(segs.join('/'));
    }
  }

  function entriesSignature(list: FileEntry[]): string {
    if (list.length === 0) return '0';
    let sig = String(list.length);
    for (let i = 0; i < list.length; i++) {
      const e = list[i];
      sig += `|${e.path}:${e.size}:${e.mtime}:${e.item_count ?? ''}`;
    }
    return sig;
  }

  async function refreshCurrent() {
    appStore.invalidateDirCache(appStore.currentMount, appStore.currentPath);
    if (searchHits !== null && searchText.trim()) {
      await runSearch(true);
    }
    await loadDir(appStore.currentPath, { force: true });
  }

  let dirLoading = $state(false);
  let loadDirSeq = 0;
  let loadDirAbort: AbortController | null = null;

  async function loadDir(path = appStore.currentPath, opts?: { force?: boolean }) {
    const seq = ++loadDirSeq;
    const prevPath = appStore.currentPath;
    const isSwitch = path !== prevPath;
    const mainEl = typeof document !== 'undefined' ? document.getElementById('korafs-main-scroll') : null;
    if (isSwitch && mainEl) {
      appStore.saveDirScroll(appStore.currentMount, prevPath, mainEl.scrollTop);
    }
    loadDirAbort?.abort();
    const ctrl = new AbortController();
    loadDirAbort = ctrl;
    exitSelectMode();

    const cached = !opts?.force ? appStore.getDirCache(appStore.currentMount, path) : null;
    if (isSwitch) {
      abortPendingThumbs();
      appStore.currentPath = path;
      if (cached) {
        // 命中目录缓存：零延迟秒开，不清空列表、不闪烁加载态，并恢复上次滚动位置
        appStore.entries = cached;
        dirLoading = false;
        const savedTop = appStore.getDirScroll(appStore.currentMount, path);
        if (mainEl) {
          requestAnimationFrame(() => {
            mainEl.scrollTop = savedTop;
          });
        }
      } else {
        appStore.entries = [];
        dirLoading = true;
        if (mainEl) mainEl.scrollTop = 0;
      }
    } else if (!cached) {
      dirLoading = true;
    }

    try {
      const nextEntries = await api<FileEntry[]>(
        `/fs/list?mount=${encodeURIComponent(appStore.currentMount)}&path=${encodeURIComponent(path)}`,
        { signal: ctrl.signal }
      );
      if (seq !== loadDirSeq) return;
      appStore.setDirCache(appStore.currentMount, path, nextEntries);
      appStore.currentPath = path;
      if (!cached || entriesSignature(cached) !== entriesSignature(nextEntries)) {
        appStore.entries = nextEntries;
      }
    } catch (err: any) {
      if (ctrl.signal.aborted || seq !== loadDirSeq) return;
      if (isSwitch && !cached) appStore.currentPath = prevPath;
      if (!cached) showNotice(appStore.err(err?.message), 'err');
    } finally {
      if (seq === loadDirSeq) dirLoading = false;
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
      const w = node.offsetWidth || node.getBoundingClientRect().width || 196;
      const h = node.offsetHeight || node.getBoundingClientRect().height || 260;

      let left = p.x;
      if (left + w + margin > vw) {
        left = p.x - w;
      }
      left = Math.max(margin, Math.min(left, Math.max(margin, vw - w - margin)));

      let top = p.y;
      if (top + h + margin > vh) {
        top = p.y - h;
      }
      top = Math.max(margin, Math.min(top, Math.max(margin, vh - h - margin)));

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
    selectMode = true;
    if (!lastSelectAnchor) lastSelectAnchor = path;
  }

  function onCheckboxClick(e: MouseEvent, entry: FileEntry & { mount?: string }) {
    e.stopPropagation();
    closePopovers();
    if (e.shiftKey) {
      selectRangeTo(entry.path, true);
      return;
    }
    selectMode = true;
    toggleSelect(entry.path, false);
  }

  async function refreshDiskUsage() {
    try {
      diskInfo = await api(`/fs/disk?mount=${encodeURIComponent(appStore.currentMount)}`);
    } catch {}
  }

  function openDocumentTab(mountName: string, relPath: string) {
    appStore.pushNavLayer('doc');
    appStore.activeDocument = { mount: mountName, path: relPath };
  }

  function executeOpenEntry(entry: FileEntry & { mount?: string }) {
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
      playingPath = entry.path;
    } else if (isArchive(entry)) {
      appStore.pushNavLayer('archive');
      archivePath = entry.path;
    } else if (isImage(entry)) {
      appStore.pushNavLayer('image');
      appStore.activeImage = { mount: targetMount, path: entry.path, name: entry.name };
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
      selectMode = true;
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
    const cx = e.clientX;
    const cy = e.clientY;
    longPressTimer = setTimeout(() => {
      longPressTimer = null;
      longPressStart = null;
      suppressNextClick = true;
      ignoreWindowClickUntil = Date.now() + 500;
      setTimeout(() => {
        suppressNextClick = false;
      }, 600);
      openCtxMenu(cx, cy, entry);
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
    openCtxMenu(e.clientX, e.clientY, entry);
  }

  function onSurfacePointerDown(e: PointerEvent) {
    if (e.pointerType !== 'mouse' || e.button !== 0) return;
    if ((e.target as HTMLElement)?.closest('[data-entry-path], button, input, a, textarea, select')) return;
    if (inputModal || deleteModal || shareModal || playingPath || archivePath || conflictModal || compressModal) return;
    suppressNextClick = false;
    marqueeStart = {
      x: e.clientX,
      y: e.clientY,
      additive: e.ctrlKey || e.metaKey || e.shiftKey,
      base: new Set(selected),
    };
  }

  function onWindowPointerMove(e: PointerEvent) {
    if (!marqueeStart) return;
    const dx = e.clientX - marqueeStart.x;
    const dy = e.clientY - marqueeStart.y;
    if (!marqueeBox && Math.hypot(dx, dy) < 6) return;

    const left = Math.min(marqueeStart.x, e.clientX);
    const top = Math.min(marqueeStart.y, e.clientY);
    const width = Math.abs(dx);
    const height = Math.abs(dy);
    marqueeBox = { left, top, width, height };
    selectMode = true;

    if (entriesSurfaceEl) {
      const right = left + width;
      const bottom = top + height;
      const next = marqueeStart.additive ? new Set(marqueeStart.base) : new Set<string>();
      const nodes = entriesSurfaceEl.querySelectorAll<HTMLElement>('[data-entry-path]');
      for (const el of nodes) {
        const r = el.getBoundingClientRect();
        if (r.right >= left && r.left <= right && r.bottom >= top && r.top <= bottom) {
          const p = el.dataset.entryPath;
          if (p) next.add(p);
        }
      }
      selected = next;
    }
  }

  function onWindowPointerUp() {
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

  function stageClipboard(mode: 'copy' | 'move', paths: string[]) {
    clipboard = { mode, mount: appStore.currentMount, paths };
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
    if (items.length > 1) {
      await api<{ task_id?: string; mode?: string }>('/fs/transfer-batch', {
        method: 'POST',
        body: JSON.stringify({
          mode,
          src_mount: srcMount,
          dst_mount: dstMount,
          items: items.map((it) => ({ src_path: it.src_path, dst_path: it.dst_path })),
          conflict,
        }),
      });
    } else if (items.length === 1) {
      const ep = mode === 'copy' ? '/fs/copy' : '/fs/move';
      const item = items[0];
      await api<{ task_id?: string; mode?: string }>(ep, {
        method: 'POST',
        body: JSON.stringify({
          src_mount: srcMount,
          src_path: item.src_path,
          dst_mount: dstMount,
          dst_path: item.dst_path,
          conflict,
        }),
      });
    }
    if (clearClipboard) clipboard = null;
    exitSelectMode();
    await refreshCurrent();
    await syncBgJobs();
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
          showNotice('不能将文件夹移动到自身或其子目录中', 'err');
          return;
        }
      }
      const dst_path = targetDir ? `${targetDir}/${name}` : name;
      items.push({ src_path, dst_path, name });
    }
    if (items.length === 0) return;

    try {
      let targetEntries: FileEntry[];
      if (dstMount === appStore.currentMount && targetDir === appStore.currentPath && searchHits === null) {
        targetEntries = appStore.entries;
      } else {
        targetEntries = await api<FileEntry[]>(
          `/fs/list?mount=${encodeURIComponent(dstMount)}&path=${encodeURIComponent(targetDir)}`,
        );
      }
      const existingNames = new Set(targetEntries.map((e) => e.name));
      const conflicts = items.filter((it) => existingNames.has(it.name)).map((it) => it.name);
      if (conflicts.length > 0) {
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
    } catch (err: any) {
      showNotice(appStore.err(err?.message), 'err');
    }
  }

  async function resolveConflictModal(action: ConflictAction) {
    if (!conflictModal || conflictModal.busy) return;
    const snap = conflictModal;
    conflictModal = { ...snap, busy: true };
    try {
      await executeTransfer(snap.mode, snap.srcMount, snap.dstMount, snap.items, action, snap.clearClipboard);
      conflictModal = null;
    } catch (err: any) {
      if (conflictModal) conflictModal = { ...conflictModal, busy: false };
      showNotice(appStore.err(err?.message), 'err');
    }
  }

  async function pasteHere() {
    if (!clipboard) return;
    await requestTransferWithConflictCheck(
      clipboard.mode,
      clipboard.mount,
      appStore.currentMount,
      appStore.currentPath,
      clipboard.paths,
      true,
    );
  }

  function askDelete(paths: string[]) {
    closePopovers();
    deleteModal = { paths, busy: false };
  }

  async function confirmDelete() {
    if (!deleteModal) return;
    deleteModal.busy = true;
    try {
      const paths = [...deleteModal.paths];
      if (paths.length === 1) {
        await api('/fs/delete', { method: 'POST', body: JSON.stringify({ mount: appStore.currentMount, path: paths[0] }) });
      } else {
        await api('/fs/delete-batch', { method: 'POST', body: JSON.stringify({ mount: appStore.currentMount, paths }) });
      }
      await syncBgJobs();
      deleteModal = null;
      exitSelectMode();
      await refreshCurrent();
      refreshDiskUsage();
    } catch (err: any) {
      showNotice(appStore.err(err?.message), 'err');
      if (deleteModal) deleteModal.busy = false;
    }
  }

  function jobKindLabel(kind: string): string {
    switch (kind) {
      case 'compress': return appStore.t('job.compress');
      case 'extract': return appStore.t('job.extract');
      case 'copy': return appStore.t('job.copy');
      case 'move': return appStore.t('job.move');
      case 'delete': return appStore.t('fs.delete');
      default: return appStore.t('job.task');
    }
  }

  async function cancelBgJob(taskId: string) {
    cancellingJobs = new Set([...cancellingJobs, taskId]);
    try {
      await api(`/tasks/${encodeURIComponent(taskId)}/cancel`, { method: 'POST' });
      showNotice(appStore.t('job.cancelSent'));
      await syncBgJobs();
      await refreshCurrent();
      refreshDiskUsage();
    } catch (err: any) {
      showNotice(appStore.err(err?.message), 'err');
    } finally {
      const next = new Set(cancellingJobs);
      next.delete(taskId);
      cancellingJobs = next;
    }
  }

  async function syncBgJobs() {
    try {
      const list = await api<BgJob[]>('/tasks');
      bgJobs = list;
      const nowRunning = new Set(list.filter((j) => j.status === 'running').map((j) => j.id));
      let justFinished = false;
      for (const id of lastRunningIds) {
        if (!nowRunning.has(id)) {
          justFinished = true;
          break;
        }
      }
      lastRunningIds = nowRunning;
      if (justFinished) {
        await refreshCurrent();
        refreshDiskUsage();
      }
      if (nowRunning.size > 0 && !jobPollTimer) {
        jobPollTimer = setInterval(() => { if (!document.hidden) syncBgJobs(); }, 850);
      } else if (nowRunning.size === 0 && jobPollTimer) {
        clearInterval(jobPollTimer);
        jobPollTimer = null;
      }
    } catch {
      // 忽略单次任务状态拉取失败
    }
  }

  function batchCompress(paths: string[]) {
    closePopovers();
    const baseName = paths.length === 1 ? (paths[0].split('/').pop() || 'archive') : 'archive';
    compressModal = {
      paths,
      name: `${baseName}.zip`,
      format: 'zip',
      password: '',
      busy: false,
    };
  }

  async function submitCompressModal(e: Event) {
    e.preventDefault();
    if (!compressModal || compressModal.busy) return;
    let outName = compressModal.name.trim();
    if (!outName) return;
    const extWanted = compressModal.format === '7z' ? '.7z' : '.zip';
    if (!outName.toLowerCase().endsWith(extWanted)) {
      outName = outName.replace(/\.(zip|7z)$/i, '') + extWanted;
    }
    compressModal = { ...compressModal, busy: true };
    try {
      const output_path = appStore.currentPath ? `${appStore.currentPath}/${outName}` : outName;
      const { paths, format, password } = compressModal;
      compressModal = null;
      exitSelectMode();
      await api<{ task_id: string }>('/fs/archive/compress', {
        method: 'POST',
        body: JSON.stringify({
          mount: appStore.currentMount,
          sources: paths,
          output_path,
          format,
          password: password.trim() || null,
        }),
      });
      await syncBgJobs();
    } catch (err: any) {
      if (compressModal) compressModal = { ...compressModal, busy: false };
      showNotice(appStore.err(err?.message), 'err');
    }
  }

  // 每次挂载生成的纯内存拖拽会话令牌：页面刷新后旧令牌自动失效，绝不触发意外移动
  const dragSessionId = `${Date.now().toString(36)}_${Math.random().toString(36).slice(2, 10)}`;
  let internalDragging = false;
  let internalDropHandled = false;
  let dragOutEntry: FileEntry | null = null;
  let dragPayload = $state<{ sessionId: string; mount: string; paths: string[] } | null>(null);
  let dropHoverTarget = $state<string | null>(null);

  function onEntryDragStart(e: DragEvent, entry: FileEntry) {
    if (!e.dataTransfer) return;
    internalDragging = true;
    internalDropHandled = false;
    dragOutEntry = entry;
    marqueeStart = null;
    marqueeBox = null;
    const dragPaths = selected.has(entry.path) && visibleSelectedPaths.length > 0 ? visibleSelectedPaths : [entry.path];
    dragPayload = isReadonly
      ? null
      : {
          sessionId: dragSessionId,
          mount: (entry as any).mount || appStore.currentMount,
          paths: dragPaths,
        };
    e.dataTransfer.effectAllowed = isReadonly ? 'copy' : 'copyMove';
    try {
      e.dataTransfer.setData('application/x-korafs-drag', JSON.stringify({ sessionId: dragSessionId, count: dragPaths.length }));
      // 不设置 DownloadURL，避免 Edge 在 HTTP 下拦截报“无法下载，已阻止”；改为拖出窗口松手即触发下载
      e.dataTransfer.setData('text/plain', dragPaths.length > 1 ? `${entry.name} 等 ${dragPaths.length} 项` : entry.name);
      if (dragPaths.length > 1 && typeof document !== 'undefined') {
        const badge = document.createElement('div');
        badge.textContent = `移动 ${dragPaths.length} 项`;
        badge.style.cssText = 'position:fixed;top:-9999px;left:-9999px;padding:6px 12px;border-radius:999px;background:#0a84ff;color:#fff;font-size:12px;font-weight:600;box-shadow:0 8px 20px rgba(0,0,0,0.28);pointer-events:none;';
        document.body.appendChild(badge);
        e.dataTransfer.setDragImage(badge, 14, 14);
        requestAnimationFrame(() => badge.remove());
      }
    } catch {}
  }

  function onEntryDragEnd(e: DragEvent) {
    const target = dragOutEntry;
    const handledInternally = internalDropHandled;
    dragOutEntry = null;
    dragPayload = null;
    dropHoverTarget = null;
    internalDragging = false;
    internalDropHandled = false;
    if (!target || handledInternally) return;
    const droppedOutside =
      e.clientX <= 0 ||
      e.clientY <= 0 ||
      e.clientX >= window.innerWidth ||
      e.clientY >= window.innerHeight;
    if (droppedOutside) {
      void downloadBrowserFiles([target.path]);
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

  function onDirDragOver(e: DragEvent, targetDir: string, hoverKey: string) {
    if (!canDropIntoDir(targetDir)) return;
    e.preventDefault();
    e.stopPropagation();
    if (e.dataTransfer) e.dataTransfer.dropEffect = 'move';
    dropHoverTarget = hoverKey;
  }

  function onDirDragLeave(e: DragEvent, hoverKey: string) {
    if (dropHoverTarget !== hoverKey) return;
    const cur = e.currentTarget as HTMLElement | null;
    const rel = e.relatedTarget as Node | null;
    if (cur && rel && cur.contains(rel)) return;
    dropHoverTarget = null;
  }

  function onDirDrop(e: DragEvent, targetDir: string) {
    if (!canDropIntoDir(targetDir) || !dragPayload) return;
    e.preventDefault();
    e.stopPropagation();
    const snap = dragPayload;
    internalDropHandled = true;
    dragPayload = null;
    dropHoverTarget = null;
    void requestTransferWithConflictCheck('move', snap.mount, appStore.currentMount, targetDir, snap.paths, false);
  }

  async function downloadBrowserFiles(paths: string[]) {
    const sourceList = searchHits !== null ? searchHits : appStore.entries;
    closePopovers();
    if (paths.length === 0) return;
    exitSelectMode();
    for (let idx = 0; idx < paths.length; idx++) {
      const p = paths[idx];
      const hit = sourceList.find((e) => e.path === p) as (FileEntry & { mount?: string }) | undefined;
      const m = hit?.mount || appStore.currentMount;
      const baseName = p.split('/').pop() || 'download';
      const fname = hit?.is_dir ? `${baseName}.zip` : baseName;
      try {
        const res = await api<{ ticket: string; url: string }>('/fs/direct-ticket', {
          method: 'POST',
          body: JSON.stringify({ mount: m, path: p }),
        });
        setTimeout(() => {
          const a = document.createElement('a');
          a.href = res.url;
          a.download = fname;
          a.rel = 'noopener';
          document.body.appendChild(a);
          a.click();
          a.remove();
        }, idx * 240);
      } catch (err: any) {
        showNotice(appStore.err(err?.message), 'err');
      }
    }
  }

  async function refreshShareModalLinks() {
    if (!shareModal) return;
    shareModal.loading = true;
    const ttlDays =
      shareModal.ttlPreset === -1
        ? Math.max(1, Math.min(3650, Math.round(Number(shareModal.customDays) || 7)))
        : shareModal.ttlPreset;
    const directLinks: string[] = [];
    for (const item of shareModal.items) {
      const res = await api<RichShareResult>('/shares', {
        method: 'POST',
        body: JSON.stringify({ mount: item.mount, path: item.path, ttl_hours: ttlDays > 0 ? ttlDays * 24 : 0 }),
      }).catch(() => null);
      if (res) {
        directLinks.push(res.direct_url);
      }
    }
    if (!shareModal) return;
    shareModal.loading = false;
    if (directLinks.length === 0) {
      shareModal = null;
      showNotice('生成分享链接失败', 'err');
      return;
    }
    shareModal.directLinks = directLinks;
  }

  async function batchShare(paths: string[]) {
    const sourceList = searchHits !== null ? searchHits : appStore.entries;
    closePopovers();
    if (paths.length === 0) {
      showNotice('请选择要分享的文件或文件夹', 'err');
      return;
    }
    const items = paths.map((p) => {
      const hit = sourceList.find((e) => e.path === p) as (FileEntry & { mount?: string }) | undefined;
      return { mount: hit?.mount || appStore.currentMount, path: p };
    });
    exitSelectMode();
    shareModal = {
      items,
      ttlPreset: 7,
      customDays: 14,
      loading: true,
      directLinks: [],
    };
    await refreshShareModalLinks();
  }

  function createFile() {
    closePopovers();
    inputModal = {
      title: '新建文件',
      placeholder: '输入文件名称（如 notes.md）',
      value: '',
      confirmText: '创建',
      onConfirm: async (val) => {
        const name = val.trim();
        if (!name) return;
        const path = appStore.currentPath ? `${appStore.currentPath}/${name}` : name;
        await api('/fs/text', { method: 'PUT', body: JSON.stringify({ mount: appStore.currentMount, path, content: '' }) });
        await refreshCurrent();
        showNotice(`已创建 ${name}`);
      },
    };
  }

  function createFolder() {
    closePopovers();
    inputModal = {
      title: '新建文件夹',
      placeholder: '输入文件夹名称',
      value: '',
      confirmText: '创建',
      onConfirm: async (val) => {
        const name = val.trim();
        if (!name) return;
        const path = appStore.currentPath ? `${appStore.currentPath}/${name}` : name;
        await api('/fs/mkdir', { method: 'POST', body: JSON.stringify({ mount: appStore.currentMount, path }) });
        await refreshCurrent();
      },
    };
  }

  function renamePath(oldPath: string) {
    closePopovers();
    const oldName = oldPath.split('/').pop() || '';
    inputModal = {
      title: '重命名',
      placeholder: '输入新名称',
      value: oldName,
      confirmText: '确定',
      onConfirm: async (val) => {
        const newName = val.trim();
        if (!newName || newName === oldName) return;
        const dir = oldPath.includes('/') ? oldPath.slice(0, oldPath.lastIndexOf('/')) : '';
        const to = dir ? `${dir}/${newName}` : newName;
        await api('/fs/rename', { method: 'POST', body: JSON.stringify({ mount: appStore.currentMount, from: oldPath, to }) });
        exitSelectMode();
        await refreshCurrent();
      },
    };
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

  function onDragEnter(e: DragEvent) {
    if (internalDragging || isReadonly || !e.dataTransfer?.types?.includes('Files')) return;
    e.preventDefault();
    dragDepth += 1;
  }

  function onDragOver(e: DragEvent) {
    if (internalDragging || isReadonly || !e.dataTransfer?.types?.includes('Files')) return;
    e.preventDefault();
    e.dataTransfer.dropEffect = 'copy';
  }

  function onDragLeave(e: DragEvent) {
    if (internalDragging || isReadonly) return;
    e.preventDefault();
    dragDepth = Math.max(0, dragDepth - 1);
  }

  async function onDropFiles(e: DragEvent) {
    dragDepth = 0;
    if (internalDragging || isReadonly || !e.dataTransfer) return;
    e.preventDefault();
    const items = await extractDroppedItems(e.dataTransfer);
    if (items.length > 0) {
      await uploadStore.enqueue(appStore.currentMount, appStore.currentPath, items);
    }
  }

  const fmtSize = (b: number) =>
    b >= 1073741824
      ? `${(b / 1073741824).toFixed(2)} GB`
      : b >= 1048576
        ? `${(b / 1048576).toFixed(1)} MB`
        : `${Math.max(1, Math.round(b / 1024))} KB`;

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
    if (!inputModal) return;
    const modal = inputModal;
    inputModal = null;
    try {
      await modal.onConfirm(modal.value);
    } catch (err: any) {
      showNotice(err?.message || '操作失败', 'err');
    }
  }

  let unsubUploadComplete: (() => void) | null = null;

  function registerFileBackHandler() {
    appStore.backHandler = () => {
      if (ctxMenu || appStore.activePopover !== 'none') { closePopovers(); return true; }
      if (playingPath) { playingPath = null; return true; }
      if (archivePath) { archivePath = null; return true; }
      if (shareModal) { shareModal = null; return true; }
      if (deleteModal && !deleteModal.busy) { deleteModal = null; return true; }
      if (conflictModal && !conflictModal.busy) { conflictModal = null; return true; }
      if (compressModal) { compressModal = null; return true; }
      if (inputModal) { inputModal = null; return true; }
      if (selectMode) { exitSelectMode(); return true; }
      if (searchText || searchHits !== null) { closeSearch(); return true; }
      if (appStore.currentPath) { goUp(); return true; }
      return false;
    };
  }

  $effect(() => {
    if (appStore.activeTab === 'files') {
      registerFileBackHandler();
    }
  });

  onMount(async () => {
    registerFileBackHandler();

    unsubUploadComplete = uploadStore.onComplete(() => {
      refreshCurrent();
      refreshDiskUsage();
    });

    let savedView: string | null = null;
    try { savedView = localStorage.getItem('korafs_view'); } catch {}
    if (savedView === 'list' || savedView === 'grid') viewMode = savedView;

    const mounts = await api<{ name: string; path?: string; readonly: boolean }[]>('/mounts').catch(() => [{ name: 'root', path: '', readonly: false }]);
    if (mounts.length && !mounts.some((m) => m.name === appStore.currentMount)) {
      appStore.currentMount = mounts[0].name;
    }
    await loadDir(appStore.currentPath || '').catch(() => loadDir(''));
    refreshDiskUsage();
    if (!isReadonly) {
      await syncBgJobs();
    }
  });

  onDestroy(() => {
    abortPendingThumbs();
    unsubUploadComplete?.();
    if (appStore.backHandler) appStore.backHandler = null;
    clearInterval(jobPollTimer);
    clearTimeout(noticeTimer);
    clearTimeout(searchTimer);
    clearTimeout(longPressTimer);
    for (const t of jobAutoCloseTimers.values()) clearTimeout(t);
    jobAutoCloseTimers.clear();
  });
</script>

<svelte:window
  onclick={() => {
    if (Date.now() < ignoreWindowClickUntil) return;
    closePopovers();
  }}
  onpointerdown={(e) => {
    lastPointerType = e.pointerType || 'mouse';
  }}
  onpointermove={onWindowPointerMove}
  onpointerup={onWindowPointerUp}
  onpointercancel={onWindowPointerUp}
  onblur={onWindowPointerUp}
  onkeydown={(e) => {
    const tag = (e.target as HTMLElement | null)?.tagName;
    const typing = tag === 'INPUT' || tag === 'TEXTAREA' || tag === 'SELECT';
    const hasOverlay = Boolean(inputModal || deleteModal || shareModal || playingPath || archivePath);
    if (e.key === 'Escape') {
      if (inputModal) inputModal = null;
      else if (deleteModal && !deleteModal.busy) deleteModal = null;
      else if (shareModal) shareModal = null;
      else if (appStore.activePopover !== 'none') closePopovers();
      else if (searchText || searchHits !== null) closeSearch();
      else if (selectMode) exitSelectMode();
      return;
    }
    if (typing || hasOverlay) return;
    if (e.key === 'F5') {
      e.preventDefault();
      refreshCurrent();
    } else if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 'a' && sortedEntries.length > 0) {
      e.preventDefault();
      selectMode = true;
      selected = new Set(sortedEntries.map((it) => it.path));
    } else if (e.key === 'Backspace' && appStore.currentPath) {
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
  class="relative mx-auto flex min-h-0 w-full max-w-[1920px] flex-1 flex-col space-y-2 overflow-x-hidden px-3 pt-2 pb-16 sm:space-y-2.5 sm:px-6 sm:pt-3.5 lg:px-10 2xl:px-12"
>
  {#if isDraggingOver}
    <div class="pointer-events-none fixed inset-3 z-[60] flex flex-col items-center justify-center gap-2 rounded-3xl border-2 border-dashed border-[var(--accent)] bg-black/55 text-white backdrop-blur-xs">
      <div class="text-base font-semibold">{appStore.t('upload.dropTitle')}</div>
      <div class="text-xs opacity-75">{appStore.t('upload.dropSubtitle')}</div>
    </div>
  {/if}
  <!-- 原生极简顶栏 -->
  {#if selectMode}
    <div class="flex h-11 items-center justify-between px-1 text-sm">
      <button onclick={exitSelectMode} class="k-pill k-tap h-8 rounded-full px-2 opacity-80 hover:opacity-100">取消</button>
      <span class="font-semibold tabular-nums">已选择 {visibleSelectedPaths.length} 项</span>
      <button onclick={toggleSelectAll} class="k-pill k-tap h-8 rounded-full px-2 font-medium text-[var(--accent)]">
        {allSelected ? '取消全选' : '全选'}
      </button>
    </div>
  {:else}
    <div class="relative flex h-11 min-w-0 max-w-full items-center justify-between gap-2">
      <div class="flex min-w-0 items-center gap-2">
        {#if appStore.currentPath}
          <button
            onclick={goUp}
            class="k-tap -ml-1 flex h-9 w-9 shrink-0 items-center justify-center rounded-full hover:bg-black/8 dark:hover:bg-white/10"
            title="返回上一级"
          >
            <svg viewBox="0 0 24 24" width="21" height="21" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M19 12H5M12 19l-7-7 7-7" /></svg>
          </button>
        {:else}
          <div class="-ml-1 flex h-9 w-9 shrink-0 items-center justify-center">
            <img src={getEffectiveSiteIcon(appStore.ui)} alt="logo" class="h-7 w-7 rounded-xl object-cover shadow-xs" />
          </div>
        {/if}
        <div class="min-w-0">
          <div class="truncate text-[17px] font-semibold leading-tight tracking-tight">{currentTitle}</div>
          <div class="text-[11px] opacity-50 tabular-nums">共 {sortedEntries.length} 项</div>
        </div>
      </div>

      <!-- 右上角动作栏：PC 端展示搜索、主操作与视图切换；移动端保持轻量化单排图标 -->
      <div class="relative flex shrink-0 items-center gap-1.5">
        <div class="relative hidden items-center md:flex">
          <svg viewBox="0 0 24 24" width="14" height="14" fill="none" stroke="currentColor" stroke-width="2" class="pointer-events-none absolute left-3 opacity-45">
            <circle cx="11" cy="11" r="7" />
            <path d="M20 20l-3.5-3.5" stroke-linecap="round" />
          </svg>
          <input
            bind:value={searchText}
            oninput={() => runSearch(false)}
            onkeydown={(e) => { if (e.key === 'Enter') runSearch(true); }}
            placeholder={`搜索 "${currentTitle}"...`}
            class="k-input h-8 w-44 rounded-lg py-1 pr-7 pl-8 text-xs lg:w-60"
          />
          {#if searchText}
            <button
              onclick={() => { searchText = ''; searchHits = null; }}
              class="k-pill k-tap absolute right-1.5 h-5 w-5 rounded-full text-[11px] opacity-55 hover:opacity-100"
            >✕</button>
          {/if}
        </div>

        {#if !isReadonly}
          <button
            onclick={() => { closePopovers(); appStore.activeTab = 'downloads'; }}
            class="k-tap flex h-9 w-9 items-center justify-center rounded-full hover:bg-black/8 sm:h-8 sm:w-auto sm:gap-1.5 sm:rounded-lg sm:border sm:border-[var(--hairline)] sm:bg-[var(--surface-card)] sm:px-3 sm:text-xs sm:font-medium sm:hover:bg-black/5 dark:hover:bg-white/10 dark:sm:hover:bg-white/8"
            title={appStore.t('fs.offlineDownload')}
          >
            <svg viewBox="0 0 24 24" width="17" height="17" class="sm:h-3.5 sm:w-3.5" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M21 15v4a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-4M7 10l5 5 5-5M12 15V3"/></svg>
            <span class="hidden sm:inline">{appStore.t('fs.offlineDownload')}</span>
          </button>
        {/if}

        <div class="glass-panel hidden h-8 items-center rounded-lg p-0.5 md:inline-flex">
          <button
            onclick={() => setViewMode('grid')}
            class="k-tap flex h-7 w-7 items-center justify-center rounded-md {viewMode === 'grid' ? 'bg-black/8 dark:bg-white/14' : 'opacity-55 hover:opacity-100'}"
            title="宫格视图"
          >
            <svg viewBox="0 0 24 24" width="15" height="15" fill="currentColor"><rect x="3" y="3" width="7.5" height="7.5" rx="1.5"/><rect x="13.5" y="3" width="7.5" height="7.5" rx="1.5"/><rect x="3" y="13.5" width="7.5" height="7.5" rx="1.5"/><rect x="13.5" y="13.5" width="7.5" height="7.5" rx="1.5"/></svg>
          </button>
          <button
            onclick={() => setViewMode('list')}
            class="k-tap flex h-7 w-7 items-center justify-center rounded-md {viewMode === 'list' ? 'bg-black/8 dark:bg-white/14' : 'opacity-55 hover:opacity-100'}"
            title="列表视图"
          >
            <svg viewBox="0 0 24 24" width="15" height="15" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round"><path d="M4 6h16M4 12h16M4 18h16"/></svg>
          </button>
        </div>

        {#if !isReadonly}
          <div class="relative">
            <button
              onclick={(e) => {
                e.stopPropagation();
                sortMenuOpen = false;
                appStore.activePopover = addMenuOpen ? 'none' : 'add';
              }}
              class="k-tap flex h-9 w-9 items-center justify-center rounded-full hover:bg-black/8 dark:hover:bg-white/10"
              title={appStore.t('fs.newOrUpload')}
            >
              <svg viewBox="0 0 24 24" width="21" height="21" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round"><path d="M12 5v14M5 12h14" /></svg>
            </button>
            {#if addMenuOpen}
              <div role="menu" tabindex="-1" onclick={(e) => e.stopPropagation()} onkeydown={(e) => e.stopPropagation()} class="glass-float k-anim-menu absolute top-11 right-0 z-40 w-44 divide-y divide-black/6 overflow-hidden rounded-2xl text-[14px] shadow-2xl dark:divide-white/8">
                <button onclick={createFolder} class="w-full px-4 py-2.5 text-left transition hover:bg-black/5 dark:hover:bg-white/8">{appStore.t('fs.newFolder')}</button>
                <button onclick={createFile} class="w-full px-4 py-2.5 text-left transition hover:bg-black/5 dark:hover:bg-white/8">{appStore.t('fs.newFile')}</button>
                <button onclick={() => { closePopovers(); uploadInput.click(); }} class="w-full px-4 py-2.5 text-left transition hover:bg-black/5 dark:hover:bg-white/8">{appStore.t('fs.uploadFile')}</button>
                <button onclick={() => { closePopovers(); folderUploadInput.click(); }} class="w-full px-4 py-2.5 text-left transition hover:bg-black/5 dark:hover:bg-white/8">{appStore.t('fs.uploadFolder')}</button>
              </div>
            {/if}
          </div>
        {/if}

        <TopMenuButton>
          {#snippet children(close)}
            <div class="md:hidden">
              <button
                onclick={() => { setViewMode('grid'); close(); }}
                class="flex w-full items-center justify-between px-4 py-2.5 text-left transition hover:bg-black/5 dark:hover:bg-white/8 {viewMode === 'grid' ? 'font-medium' : ''}"
              >
                <span class="flex items-center gap-2.5">
                  <svg viewBox="0 0 24 24" width="15" height="15" fill="currentColor" class="opacity-70"><rect x="3" y="3" width="7.5" height="7.5" rx="1.5"/><rect x="13.5" y="3" width="7.5" height="7.5" rx="1.5"/><rect x="3" y="13.5" width="7.5" height="7.5" rx="1.5"/><rect x="13.5" y="13.5" width="7.5" height="7.5" rx="1.5"/></svg>
                  <span>宫格视图</span>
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
                  <span>列表视图</span>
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
                    <span class="block leading-tight">排序</span>
                    <span class="block text-[11px] opacity-55">{sortSummary}</span>
                  </span>
                </span>
                <svg viewBox="0 0 24 24" width="15" height="15" fill="none" stroke="currentColor" stroke-width="1.8" class="opacity-55 transition-transform {sortMenuOpen ? 'rotate-180' : ''}"><path d="M6 9l6 6 6-6" stroke-linecap="round" stroke-linejoin="round" /></svg>
              </button>

              {#if sortMenuOpen}
                <div class="border-t border-black/6 bg-black/[0.03] px-2 py-1.5 text-xs dark:border-white/8 dark:bg-white/[0.03]">
                  {#each [['name', '名称'], ['mtime', '修改时间'], ['size', '文件大小']] as [k, lbl]}
                    <button
                      onclick={() => {
                        if (sortBy === k) sortDesc = !sortDesc;
                        else { sortBy = k as SortKey; sortDesc = false; }
                        sortMenuOpen = false;
                        close();
                      }}
                      class="flex w-full items-center justify-between rounded-lg px-2.5 py-1.5 text-left hover:bg-black/6 dark:hover:bg-white/10 {sortBy === k ? 'font-medium' : 'opacity-75'}"
                    >
                      <span>{lbl}</span>
                      <span>{sortBy === k ? (sortDesc ? '降序 ↓' : '升序 ↑') : ''}</span>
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
                <span>刷新</span>
              </button>
              <button
                onclick={() => { selectMode = !selectMode; if (!selectMode) exitSelectMode(); close(); }}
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
            </div>
          {/snippet}
        </TopMenuButton>

        <input bind:this={uploadInput} type="file" multiple class="hidden" onchange={onUpload} />
        <input bind:this={folderUploadInput} type="file" webkitdirectory multiple class="hidden" onchange={onUpload} />
      </div>
    </div>
  {/if}

  <!-- 移动端顶部常驻搜索栏 -->
  {#if !selectMode}
    <div class="relative flex items-center md:hidden">
      <svg viewBox="0 0 24 24" width="15" height="15" fill="none" stroke="currentColor" stroke-width="2" class="pointer-events-none absolute left-3.5 opacity-45">
        <circle cx="11" cy="11" r="7" />
        <path d="M20 20l-3.5-3.5" stroke-linecap="round" />
      </svg>
      <input
        bind:value={searchText}
        oninput={() => runSearch(false)}
        onkeydown={(e) => { if (e.key === 'Enter') runSearch(true); }}
        placeholder={`搜索 "${currentTitle}"...`}
        class="glass-panel h-9 w-full rounded-full py-1.5 pr-8 pl-9 text-xs transition focus:border-[var(--accent)] focus:outline-none"
      />
      {#if searchText}
        <button
          onclick={() => { searchText = ''; searchHits = null; }}
          class="k-pill k-tap absolute right-2 h-6 w-6 rounded-full text-xs opacity-55 hover:opacity-100"
        >✕</button>
      {/if}
    </div>
  {/if}

  <!-- 逐级目录面包屑 -->
  <div class="no-scrollbar flex w-full min-w-0 max-w-full items-center gap-0.5 overflow-x-auto py-0.5 text-[13px]">
    <button
      data-drop-dir=""
      onclick={() => { closeSearch(); loadDir(''); }}
      ondragover={(e) => onDirDragOver(e, '', '__ROOT__')}
      ondragleave={(e) => onDirDragLeave(e, '__ROOT__')}
      ondrop={(e) => onDirDrop(e, '')}
      class="k-tap inline-flex h-6 shrink-0 items-center rounded-md px-1.5 leading-none transition {dropHoverTarget === '__ROOT__' ? 'bg-[var(--accent-15)] text-[var(--accent)] ring-1.5 ring-[var(--accent)] opacity-100' : breadcrumbs.length === 0 ? 'pl-0 font-medium opacity-95' : 'pl-0 opacity-50 hover:opacity-95'}"
    >{appStore.t('fs.allFiles')}</button>
    {#each breadcrumbs as seg, i}
      {@const segDir = breadcrumbs.slice(0, i + 1).join('/')}
      <svg viewBox="0 0 24 24" width="13" height="13" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" class="shrink-0 opacity-35"><path d="m9 6 6 6-6 6" /></svg>
      <button
        data-drop-dir={segDir}
        onclick={() => { closeSearch(); loadDir(segDir); }}
        ondragover={(e) => onDirDragOver(e, segDir, segDir)}
        ondragleave={(e) => onDirDragLeave(e, segDir)}
        ondrop={(e) => onDirDrop(e, segDir)}
        class="k-tap inline-flex h-6 shrink-0 items-center rounded-md px-1.5 leading-none transition {dropHoverTarget === segDir ? 'bg-[var(--accent-15)] text-[var(--accent)] ring-1.5 ring-[var(--accent)] opacity-100' : i === breadcrumbs.length - 1 ? 'font-medium opacity-95' : 'opacity-50 hover:opacity-95'}"
      >{seg}</button>
    {/each}
  </div>

  {#if notice}
    <div
      class="glass-float k-anim-dock pointer-events-none fixed left-1/2 z-[85] max-w-[calc(100vw-2rem)] -translate-x-1/2 rounded-full border px-4 py-2 text-xs font-medium shadow-2xl {notice.kind === 'err' ? 'border-red-500/45 text-red-400' : 'border-[var(--accent-40)] text-[var(--accent)]'}"
      style="top: calc(0.85rem + env(safe-area-inset-top, 0px));"
    >
      {notice.text}
    </div>
  {/if}



  {#if dirLoading}
    <div class="k-loading-bar" aria-hidden="true"></div>
  {/if}

  <!-- 空目录 / 文件网格 / 列表（安卓一屏紧凑自适应 + PC 高分屏宽屏展示） -->
  <div
    bind:this={entriesSurfaceEl}
    onpointerdown={onSurfacePointerDown}
    style="-webkit-touch-callout: none;"
    class="min-h-0 min-w-0 max-w-full flex-1 select-none transition-opacity duration-150 {dirLoading ? 'opacity-55' : 'opacity-100'}"
  >
  <div>
  {#if sortedEntries.length === 0}
    <div class="flex flex-col items-center justify-center gap-2 py-24 text-center text-xs">
      <div class="opacity-45">{dirLoading ? '正在加载目录...' : searching ? '正在搜索当前目录...' : searchHits !== null ? '当前目录下未找到匹配项' : '暂无文件'}</div>
    </div>
  {:else if viewMode === 'grid'}
    <!-- 宫格视图（高分屏自适应 8~11 列紧凑桌面布局） -->
    <div class="grid w-full min-w-0 grid-cols-3 gap-x-2 gap-y-3.5 pt-1 select-none min-[480px]:grid-cols-4 sm:grid-cols-[repeat(auto-fill,minmax(118px,1fr))] sm:gap-x-3 sm:gap-y-4 xl:grid-cols-[repeat(auto-fill,minmax(128px,1fr))] 2xl:grid-cols-[repeat(auto-fill,minmax(136px,1fr))]">
      {#each sortedEntries as entry (entry.path)}
        <div
          role="button"
          tabindex="0"
          data-entry-path={entry.path}
          draggable={true}
          ondragstart={(e) => onEntryDragStart(e, entry)}
          ondragend={onEntryDragEnd}
          ondragover={(e) => { if (entry.is_dir) onDirDragOver(e, entry.path, entry.path); }}
          ondragleave={(e) => { if (entry.is_dir) onDirDragLeave(e, entry.path); }}
          ondrop={(e) => { if (entry.is_dir) onDirDrop(e, entry.path); }}
          class="k-cv-card k-tap group relative flex min-w-0 cursor-pointer flex-col items-center overflow-hidden rounded-xl p-2 text-center transition {dropHoverTarget === entry.path ? 'bg-[var(--accent-18)] ring-2 ring-[var(--accent)]' : selected.has(entry.path) ? 'bg-[var(--accent-14)] ring-1.5 ring-[var(--accent)]' : 'hover:bg-black/[0.04] dark:hover:bg-white/[0.05]'}"
          onclick={(e) => openEntry(entry, e)}
          onkeydown={(e) => { if (e.key === 'Enter' || e.key === ' ') { e.preventDefault(); openEntry(entry, e as unknown as MouseEvent); } }}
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
            class="absolute top-1.5 right-1.5 z-10 flex h-5 w-5 items-center justify-center rounded-md border transition {selected.has(entry.path) ? 'border-[var(--accent)] bg-[var(--accent)] text-white opacity-100' : selectMode ? 'border-black/25 bg-white/75 opacity-100 dark:border-white/30 dark:bg-black/45' : 'border-black/25 bg-white/75 opacity-0 pointer-events-none sm:group-hover:pointer-events-auto sm:group-hover:opacity-100 dark:border-white/30 dark:bg-black/45'}"
            title="勾选（按住 Shift 点击可连选范围）"
            aria-label="勾选"
          >
            {#if selected.has(entry.path)}
              <svg viewBox="0 0 24 24" width="12" height="12" fill="none" stroke="currentColor" stroke-width="3" stroke-linecap="round" stroke-linejoin="round"><path d="M5 13l4 4L19 7" /></svg>
            {/if}
          </button>

          {#if !entry.is_dir && (isImage(entry) || isVideo(entry))}
            <img
              draggable="false"
              use:lazyThumb={`/api/v1/fs/thumb?mount=${encodeURIComponent((entry as any).mount || appStore.currentMount)}&path=${encodeURIComponent(entry.path)}&w=320`}
              alt=""
              class="h-15 w-15 rounded-xl bg-black/15 object-cover sm:h-16 sm:w-16"
            />
          {:else}
            <FileIcon isDir={entry.is_dir} name={entry.name} mime={entry.mime} pack={appStore.ui.icon_pack} size="lg" />
          {/if}

          <div class="mt-1.5 line-clamp-2 w-full text-[12.5px] font-medium leading-snug [overflow-wrap:anywhere]">{entry.name}</div>
          <div class="mt-0.5 text-[11px] opacity-45 tabular-nums">
            {#if entry.is_dir}
              {entry.item_count !== undefined && entry.item_count !== null ? `${entry.item_count} 项` : '文件夹'}
            {:else}
              {fmtSize(entry.size)}
            {/if}
          </div>
        </div>
      {/each}
    </div>
  {:else}
    <!-- 列表视图：PC 端显示桌面级可点击排序表头与悬停快捷动作，移动端保持双行简洁卡片 -->
    <div class="glass-panel w-full min-w-0 max-w-full divide-y divide-black/6 overflow-hidden rounded-xl select-none dark:divide-white/8">
      <div class="hidden items-center gap-3 bg-black/[0.02] px-3.5 py-2 text-[11.5px] font-medium opacity-60 md:grid md:grid-cols-[minmax(0,1fr)_150px_110px_96px] dark:bg-white/[0.02]">
        <button onclick={() => toggleSort('name')} class="flex items-center gap-1 pl-7 text-left hover:opacity-100">
          <span>名称</span>
          {#if sortBy === 'name'}<span>{sortDesc ? '↓' : '↑'}</span>{/if}
        </button>
        <button onclick={() => toggleSort('mtime')} class="flex items-center gap-1 text-left hover:opacity-100">
          <span>修改时间</span>
          {#if sortBy === 'mtime'}<span>{sortDesc ? '↓' : '↑'}</span>{/if}
        </button>
        <button onclick={() => toggleSort('size')} class="flex items-center justify-end gap-1 text-right hover:opacity-100">
          <span>大小</span>
          {#if sortBy === 'size'}<span>{sortDesc ? '↓' : '↑'}</span>{/if}
        </button>
        <span class="text-right pr-1">操作</span>
      </div>
      {#each sortedEntries as entry (entry.path)}
        <div
          role="button"
          tabindex="0"
          data-entry-path={entry.path}
          draggable={true}
          ondragstart={(e) => onEntryDragStart(e, entry)}
          ondragend={onEntryDragEnd}
          ondragover={(e) => { if (entry.is_dir) onDirDragOver(e, entry.path, entry.path); }}
          ondragleave={(e) => { if (entry.is_dir) onDirDragLeave(e, entry.path); }}
          ondrop={(e) => { if (entry.is_dir) onDirDrop(e, entry.path); }}
          class="k-cv-row k-tap group flex cursor-pointer items-center gap-3 px-3.5 py-2 transition md:grid md:grid-cols-[minmax(0,1fr)_150px_110px_96px] {dropHoverTarget === entry.path ? 'bg-[var(--accent-18)] ring-2 ring-inset ring-[var(--accent)]' : selected.has(entry.path) ? 'bg-[var(--accent-12)]' : 'hover:bg-black/[0.03] dark:hover:bg-white/[0.05]'}"
          onclick={(e) => openEntry(entry, e)}
          onkeydown={(e) => { if (e.key === 'Enter' || e.key === ' ') { e.preventDefault(); openEntry(entry, e as unknown as MouseEvent); } }}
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
              class="flex h-4.5 w-4.5 shrink-0 items-center justify-center rounded border transition {selected.has(entry.path) ? 'border-[var(--accent)] bg-[var(--accent)] text-white' : selectMode ? 'border-black/25 dark:border-white/30' : 'hidden border-black/25 sm:flex sm:opacity-0 sm:group-hover:opacity-100 dark:border-white/30'}"
              title="勾选（按住 Shift 点击可连选范围）"
              aria-label="勾选"
            >
              {#if selected.has(entry.path)}
                <svg viewBox="0 0 24 24" width="11" height="11" fill="none" stroke="currentColor" stroke-width="3" stroke-linecap="round" stroke-linejoin="round"><path d="M5 13l4 4L19 7" /></svg>
              {/if}
            </button>
            {#if !entry.is_dir && (isImage(entry) || isVideo(entry))}
              <img draggable="false" use:lazyThumb={`/api/v1/fs/thumb?mount=${encodeURIComponent((entry as any).mount || appStore.currentMount)}&path=${encodeURIComponent(entry.path)}&w=160`} alt="" class="h-9 w-11 shrink-0 rounded-lg bg-black/15 object-cover" />
            {:else}
              <FileIcon isDir={entry.is_dir} name={entry.name} mime={entry.mime} pack={appStore.ui.icon_pack} size="sm" />
            {/if}
            <div class="min-w-0 flex-1">
              <div class="truncate text-[13.5px] font-medium">{entry.name}</div>
              <div class="truncate text-[11px] opacity-50 tabular-nums md:hidden">
                {entry.is_dir
                  ? (entry.item_count !== undefined && entry.item_count !== null ? `${entry.item_count} 项` : '文件夹')
                  : fmtSize(entry.size)}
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
            {entry.is_dir
              ? (entry.item_count !== undefined && entry.item_count !== null ? `${entry.item_count} 项` : '文件夹')
              : fmtSize(entry.size)}
          </div>
          <div
            role="presentation"
            class="hidden items-center justify-end gap-1 opacity-0 transition group-hover:opacity-100 md:flex"
            onclick={(e) => e.stopPropagation()}
            onkeydown={(e) => e.stopPropagation()}
          >
            <button
              onclick={() => downloadBrowserFiles([entry.path])}
              class="k-tap flex h-7 w-7 items-center justify-center rounded-md hover:bg-black/8 dark:hover:bg-white/12"
              title="下载"
            >
              <svg viewBox="0 0 24 24" width="14" height="14" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M21 15v4a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-4M7 10l5 5 5-5M12 15V3"/></svg>
            </button>
            <button
              onclick={() => batchShare([entry.path])}
              class="k-tap flex h-7 w-7 items-center justify-center rounded-md hover:bg-black/8 dark:hover:bg-white/12"
              title="分享"
            >
              <svg viewBox="0 0 24 24" width="14" height="14" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><circle cx="18" cy="5" r="3"/><circle cx="6" cy="12" r="3"/><circle cx="18" cy="19" r="3"/><path d="M8.59 13.51l6.83 3.98M15.41 6.51l-6.82 3.98"/></svg>
            </button>
            {#if !isReadonly}
              <button
                onclick={() => askDelete([entry.path])}
                class="k-tap flex h-7 w-7 items-center justify-center rounded-md text-red-500 hover:bg-red-500/12"
                title="删除"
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
  </div>
</div>

<!-- 固定在左下角的无外圈紧凑磁盘空间显示（仅进度条固定四色状态，文本跟随主题色并位于进度条下方） -->
{#if appStore.activeTab === 'files' && diskInfo && diskInfo.total_bytes > 0 && !(selectMode && visibleSelectedPaths.length > 0) && !(clipboard && !isReadonly)}
  {@const diskColor = diskInfo.used_percent >= 90 ? '#ef4444' : diskInfo.used_percent >= 80 ? '#f97316' : diskInfo.used_percent >= 60 ? '#eab308' : '#22c55e'}
  <div
    use:portal
    data-disk-usage="true"
    class="pointer-events-none fixed z-0 flex flex-col items-start gap-1 text-[10px] leading-none tabular-nums select-none"
    style="left: calc(0.75rem + env(safe-area-inset-left, 0px)); bottom: calc(0.55rem + env(safe-area-inset-bottom, 0px));"
  >
    <div class="h-1 w-16 overflow-hidden rounded-full bg-black/15 sm:w-20 dark:bg-white/22">
      <div
        class="h-full rounded-full transition-all duration-300"
        style="width: {Math.min(100, Math.max(2, diskInfo.used_percent))}%; background: {diskColor};"
      ></div>
    </div>
    <span class="font-medium opacity-75">{fmtSize(diskInfo.used_bytes)} / {fmtSize(diskInfo.total_bytes)}</span>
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
  <div class="k-anim-dock fixed inset-x-4 z-40 mx-auto max-w-md" style="bottom: calc(1rem + env(safe-area-inset-bottom, 0px));">
    {#if moreActionOpen && !isReadonly}
      <div role="menu" tabindex="-1" onclick={(e) => e.stopPropagation()} onkeydown={(e) => e.stopPropagation()} class="glass-float k-anim-menu mb-2 ml-auto w-44 divide-y divide-black/6 overflow-hidden rounded-2xl text-xs dark:divide-white/8">
        <button onclick={() => { closePopovers(); stageClipboard('copy', [...visibleSelectedPaths]); }} class="w-full px-4 py-2.5 text-left transition hover:bg-black/5 dark:hover:bg-white/8">复制到...</button>
        {#if visibleSelectedPaths.length === 1}
          <button onclick={() => { closePopovers(); renamePath(visibleSelectedPaths[0]); }} class="w-full px-4 py-2.5 text-left transition hover:bg-black/5 dark:hover:bg-white/8">重命名</button>
        {/if}
        <button onclick={() => { closePopovers(); batchCompress([...visibleSelectedPaths]); }} class="w-full px-4 py-2.5 text-left transition hover:bg-black/5 dark:hover:bg-white/8">{appStore.t('fs.compressZip')}</button>
      </div>
    {/if}
    <div class="glass-float flex h-12 items-center justify-around rounded-full px-2 text-xs font-medium">
      <button onclick={() => downloadBrowserFiles([...visibleSelectedPaths])} class="k-pill k-tap h-8 rounded-full px-3 hover:bg-black/8 dark:hover:bg-white/10">下载</button>
      <button onclick={() => batchShare([...visibleSelectedPaths])} class="k-pill k-tap h-8 rounded-full px-3 hover:bg-black/8 dark:hover:bg-white/10">分享</button>
      {#if !isReadonly}
        <button onclick={() => stageClipboard('move', [...visibleSelectedPaths])} class="k-pill k-tap h-8 rounded-full px-3 hover:bg-black/8 dark:hover:bg-white/10">移动</button>
        <button onclick={() => askDelete([...visibleSelectedPaths])} class="k-pill k-tap h-8 rounded-full px-3 text-red-500 hover:bg-red-500/10">删除</button>
        <button onclick={(e) => { e.stopPropagation(); appStore.activePopover = moreActionOpen ? 'none' : 'more'; }} class="k-pill k-tap h-8 rounded-full px-3 hover:bg-black/8 dark:hover:bg-white/10">更多</button>
      {/if}
    </div>
  </div>
{/if}

<!-- 底部粘贴胶囊 -->
{#if clipboard && !isReadonly && !(selectMode && visibleSelectedPaths.length > 0)}
  <div class="glass-float k-anim-dock fixed inset-x-4 z-40 mx-auto flex h-12 max-w-md items-center justify-between gap-2 rounded-full pr-2 pl-4 text-xs" style="bottom: calc(1rem + env(safe-area-inset-bottom, 0px));">
    <span class="truncate font-medium">待{clipboard.mode === 'copy' ? '复制' : '移动'} {clipboard.paths.length} 项</span>
    <div class="flex shrink-0 items-center gap-1">
      <button onclick={() => createFolder()} class="k-pill k-tap h-8 rounded-full px-2.5 hover:bg-black/8 dark:hover:bg-white/10">新建目录</button>
      <button onclick={() => (clipboard = null)} class="k-pill k-tap h-8 rounded-full px-2.5 opacity-70 hover:opacity-100">取消</button>
      <button onclick={pasteHere} class="k-pill k-tap h-8 rounded-full bg-[var(--accent)] px-4 font-medium text-white shadow">粘贴</button>
    </div>
  </div>
{/if}

<!-- PC 右键 / 手机长按菜单（一次定位无闪烁，含「选择」入口） -->
{#if ctxMenu}
  {@const ctxTargets = selected.has(ctxMenu.entry.path) && visibleSelectedPaths.length > 1 ? [...visibleSelectedPaths] : [ctxMenu.entry.path]}
  <div
    role="menu"
    tabindex="-1"
    use:portal
    use:fitViewportMenu={{ x: ctxMenu.x, y: ctxMenu.y }}
    onclick={(e) => e.stopPropagation()}
    onkeydown={(e) => e.stopPropagation()}
    style="visibility: hidden;"
    class="glass-float k-anim-menu fixed z-50 max-h-[calc(100dvh-16px)] w-48 divide-y divide-black/6 overflow-y-auto rounded-2xl py-1 text-[13px] shadow-2xl dark:divide-white/8"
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
          selectMode = true;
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
        <span>下载{ctxTargets.length > 1 ? ` (${ctxTargets.length})` : ''}</span>
      </button>
      <button
        class="flex w-full items-center gap-2.5 px-3.5 py-2.5 text-left transition hover:bg-black/5 sm:py-2 dark:hover:bg-white/8"
        onclick={() => batchShare(ctxTargets)}
      >
        <svg viewBox="0 0 24 24" width="15" height="15" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round" class="opacity-70"><circle cx="18" cy="5" r="3"/><circle cx="6" cy="12" r="3"/><circle cx="18" cy="19" r="3"/><path d="M8.59 13.51l6.83 3.98M15.41 6.51l-6.82 3.98"/></svg>
        <span>分享{ctxTargets.length > 1 ? ` (${ctxTargets.length})` : ''}</span>
      </button>
    </div>
    {#if !isReadonly}
      <div class="py-0.5">
        {#if ctxTargets.length === 1}
          <button
            class="flex w-full items-center gap-2.5 px-3.5 py-2.5 text-left transition hover:bg-black/5 sm:py-2 dark:hover:bg-white/8"
            onclick={() => renamePath(ctxMenu!.entry.path)}
          >
            <svg viewBox="0 0 24 24" width="15" height="15" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round" class="opacity-70"><path d="M12 20h9"/><path d="M16.5 3.5a2.12 2.12 0 1 1 3 3L7 19l-4 1 1-4Z"/></svg>
            <span>重命名</span>
          </button>
        {/if}
        <button
          class="flex w-full items-center gap-2.5 px-3.5 py-2.5 text-left transition hover:bg-black/5 sm:py-2 dark:hover:bg-white/8"
          onclick={() => stageClipboard('copy', ctxTargets)}
        >
          <svg viewBox="0 0 24 24" width="15" height="15" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round" class="opacity-70"><rect x="9" y="9" width="13" height="13" rx="2"/><path d="M5 15H4a2 2 0 0 1-2-2V4a2 2 0 0 1 2-2h9a2 2 0 0 1 2 2v1"/></svg>
          <span>复制{ctxTargets.length > 1 ? ` (${ctxTargets.length})` : ''}</span>
        </button>
        <button
          class="flex w-full items-center gap-2.5 px-3.5 py-2.5 text-left transition hover:bg-black/5 sm:py-2 dark:hover:bg-white/8"
          onclick={() => stageClipboard('move', ctxTargets)}
        >
          <svg viewBox="0 0 24 24" width="15" height="15" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round" class="opacity-70"><path d="M5 12h14M13 5l7 7-7 7"/></svg>
          <span>移动{ctxTargets.length > 1 ? ` (${ctxTargets.length})` : ''}</span>
        </button>
        <button
          class="flex w-full items-center gap-2.5 px-3.5 py-2.5 text-left transition hover:bg-black/5 sm:py-2 dark:hover:bg-white/8"
          onclick={() => batchCompress(ctxTargets)}
        >
          <svg viewBox="0 0 24 24" width="15" height="15" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round" class="opacity-70"><path d="M21 8v13H3V8"/><path d="M1 3h22v5H1z"/><path d="M10 12h4"/></svg>
          <span>{appStore.t('fs.compressZip')}{ctxTargets.length > 1 ? ` (${ctxTargets.length})` : ''}</span>
        </button>
      </div>
      <div class="py-0.5">
        <button
          class="flex w-full items-center gap-2.5 px-3.5 py-2.5 text-left text-red-500 transition hover:bg-red-500/10 sm:py-2"
          onclick={() => askDelete(ctxTargets)}
        >
          <svg viewBox="0 0 24 24" width="15" height="15" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round"><path d="M3 6h18"/><path d="M8 6V4h8v2"/><path d="M19 6l-1 14a2 2 0 0 1-2 2H8a2 2 0 0 1-2-2L5 6"/></svg>
          <span>删除{ctxTargets.length > 1 ? ` (${ctxTargets.length})` : ''}</span>
        </button>
      </div>
    {/if}
  </div>
{/if}

<!-- PC 桌面端空白处右键菜单（简洁桌面资源管理器风格，触屏长按不触发） -->
{#if blankCtxMenu}
  <!-- svelte-ignore a11y_no_static_element_interactions -->
  <!-- svelte-ignore a11y_click_events_have_key_events -->
  <div
    use:fitViewportMenu={{ x: blankCtxMenu.x, y: blankCtxMenu.y }}
    onclick={(e) => e.stopPropagation()}
    oncontextmenu={(e) => e.preventDefault()}
    style="left: {blankCtxMenu.x}px; top: {blankCtxMenu.y}px;"
    class="glass-float k-anim-menu fixed z-50 max-h-[calc(100dvh-16px)] w-56 divide-y divide-black/6 overflow-y-auto rounded-2xl py-1 text-[12.5px] shadow-2xl dark:divide-white/8"
  >
    <div class="py-0.5">
      <button
        class="flex w-full items-center justify-between px-3.5 py-2 text-left transition hover:bg-black/5 dark:hover:bg-white/8"
        onclick={() => { closePopovers(); refreshCurrent(); }}
      >
        <span class="flex items-center gap-2">
          <svg viewBox="0 0 24 24" width="14" height="14" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round" class="opacity-70"><path d="M21 12a9 9 0 1 1-2.64-6.36L21 8"/><path d="M21 3v5h-5"/></svg>
          <span>刷新</span>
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
            <span>返回上一级</span>
          </span>
          <span class="text-[11px] opacity-40">⌫</span>
        </button>
      {/if}
    </div>

    {#if !isReadonly}
      <div class="py-0.5">
        {#if clipboard}
          <button
            class="flex w-full items-center gap-2 px-3.5 py-2 text-left font-medium text-[var(--accent)] transition hover:bg-black/5 dark:hover:bg-white/8"
            onclick={() => { closePopovers(); pasteHere(); }}
          >
            <svg viewBox="0 0 24 24" width="14" height="14" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round"><path d="M16 4h2a2 2 0 0 1 2 2v14a2 2 0 0 1-2 2H6a2 2 0 0 1-2-2V6a2 2 0 0 1 2-2h2"/><rect x="8" y="2" width="8" height="4" rx="1"/></svg>
            <span>粘贴 ({clipboard.paths.length} 项)</span>
          </button>
        {/if}
        <button class="flex w-full items-center gap-2 px-3.5 py-2 text-left transition hover:bg-black/5 dark:hover:bg-white/8" onclick={createFolder}>
          <svg viewBox="0 0 24 24" width="14" height="14" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round" class="opacity-70"><path d="M3 7a2 2 0 0 1 2-2h4l2 2h8a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V7z"/><path d="M12 11v6M9 14h6"/></svg>
          <span>{appStore.t('fs.newFolder')}</span>
        </button>
        <button class="flex w-full items-center gap-2 px-3.5 py-2 text-left transition hover:bg-black/5 dark:hover:bg-white/8" onclick={createFile}>
          <svg viewBox="0 0 24 24" width="14" height="14" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round" class="opacity-70"><path d="M14 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V8z"/><path d="M14 2v6h6M12 12v6M9 15h6"/></svg>
          <span>{appStore.t('fs.newFile')}</span>
        </button>
        <button class="flex w-full items-center gap-2 px-3.5 py-2 text-left transition hover:bg-black/5 dark:hover:bg-white/8" onclick={() => { closePopovers(); uploadInput.click(); }}>
          <svg viewBox="0 0 24 24" width="14" height="14" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round" class="opacity-70"><path d="M21 15v4a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-4M17 8l-5-5-5 5M12 3v12"/></svg>
          <span>{appStore.t('fs.uploadFile')}</span>
        </button>
        <button class="flex w-full items-center gap-2 px-3.5 py-2 text-left transition hover:bg-black/5 dark:hover:bg-white/8" onclick={() => { closePopovers(); folderUploadInput.click(); }}>
          <svg viewBox="0 0 24 24" width="14" height="14" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round" class="opacity-70"><path d="M3 7a2 2 0 0 1 2-2h4l2 2h8a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V7z"/><path d="M12 16v-5M9.5 13.5L12 11l2.5 2.5"/></svg>
          <span>{appStore.t('fs.uploadFolder')}</span>
        </button>
      </div>
    {/if}

    <div class="space-y-1.5 px-3 py-2">
      <div class="grid grid-cols-2 gap-1 rounded-lg bg-black/5 p-0.5 text-[11.5px] dark:bg-white/8">
        <button
          class="rounded-md py-1 text-center transition {viewMode === 'grid' ? 'bg-[var(--surface-card)] font-medium shadow-xs' : 'opacity-65 hover:opacity-100'}"
          onclick={() => { setViewMode('grid'); closePopovers(); }}
        >宫格视图</button>
        <button
          class="rounded-md py-1 text-center transition {viewMode === 'list' ? 'bg-[var(--surface-card)] font-medium shadow-xs' : 'opacity-65 hover:opacity-100'}"
          onclick={() => { setViewMode('list'); closePopovers(); }}
        >列表视图</button>
      </div>
      <div class="grid grid-cols-3 gap-1 text-[11px]">
        {#each [['name', '名称'], ['mtime', '时间'], ['size', '大小']] as [k, lbl]}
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
            selectMode = true;
            selected = new Set(sortedEntries.map((it) => it.path));
          }}
        >
          <span>全选</span>
          <span class="text-[11px] opacity-40">Ctrl+A</span>
        </button>
      </div>
    {/if}
  </div>
{/if}

<!-- 输入弹窗（防拖出误关） -->
{#if inputModal}
  <div use:backdropClose={() => (inputModal = null)} class="k-anim-backdrop fixed inset-0 z-50 flex items-center justify-center bg-black/55 p-4 backdrop-blur-sm">
    <form
      onsubmit={submitInputModal}
      class="glass-float k-anim-sheet w-full max-w-sm space-y-3.5 rounded-3xl p-5 text-xs shadow-2xl"
    >
      <div class="flex items-center justify-between gap-2">
        <span class="text-[15px] font-semibold">{inputModal.title}</span>
        <button
          type="button"
          onclick={() => (inputModal = null)}
          class="k-tap flex h-8 w-8 shrink-0 items-center justify-center rounded-full bg-black/6 hover:bg-black/10 dark:bg-white/10 dark:hover:bg-white/15"
          title={appStore.t('common.close')}
          aria-label={appStore.t('common.close')}
        >
          <svg viewBox="0 0 24 24" width="16" height="16" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round"><path d="M18 6L6 18M6 6l12 12" /></svg>
        </button>
      </div>
      <!-- svelte-ignore a11y_autofocus -->
      <input
        autofocus
        bind:value={inputModal.value}
        placeholder={inputModal.placeholder}
        class="k-input w-full rounded-xl px-3 py-2 text-sm"
      />
      <div class="flex justify-end gap-2">
        <button type="button" onclick={() => (inputModal = null)} class="k-pill k-tap h-8 rounded-full px-4 opacity-70 hover:opacity-100">{appStore.t('common.cancel')}</button>
        <button type="submit" class="k-pill k-tap h-8 rounded-full bg-[var(--accent)] px-4 font-medium text-white shadow">{inputModal.confirmText}</button>
      </div>
    </form>
  </div>
{/if}

<!-- 删除确认弹窗 -->
{#if deleteModal}
  <div use:backdropClose={() => { if (!deleteModal?.busy) deleteModal = null; }} class="k-anim-backdrop fixed inset-0 z-50 flex items-center justify-center bg-black/55 p-4 backdrop-blur-sm">
    <div class="glass-float k-anim-sheet w-full max-w-sm space-y-3.5 rounded-3xl p-5 text-xs shadow-2xl">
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
      <p class="opacity-75">确定要永久删除选中的 {deleteModal.paths.length} 个项目吗？</p>
      <div class="flex justify-end gap-2">
        <button onclick={() => (deleteModal = null)} disabled={deleteModal.busy} class="k-pill k-tap h-8 rounded-full px-4 opacity-70 hover:opacity-100">{appStore.t('common.cancel')}</button>
        <button onclick={confirmDelete} disabled={deleteModal.busy} class="k-pill k-tap h-8 rounded-full bg-red-600 px-4 font-medium text-white shadow hover:bg-red-500 disabled:opacity-50">
          {deleteModal.busy ? '删除中...' : appStore.t('fs.confirmDeleteTitle')}
        </button>
      </div>
    </div>
  </div>
{/if}

{#if playingPath}<MediaPlayer mount={appStore.currentMount} path={playingPath} onClose={() => (playingPath = null)} />{/if}
{#if archivePath}<ArchiveModal mount={appStore.currentMount} path={archivePath} onClose={() => (archivePath = null)} onExtracted={() => { refreshCurrent(); refreshDiskUsage(); syncBgJobs(); }} />{/if}

<!-- 分享弹窗 -->
{#if shareModal}
  {@const normalUrls = shareModal.directLinks}
  <div use:backdropClose={() => (shareModal = null)} class="k-anim-backdrop fixed inset-0 z-50 flex items-center justify-center bg-black/60 p-4 backdrop-blur-sm">
    <div class="glass-float k-anim-sheet max-h-[88vh] w-full max-w-lg space-y-3 overflow-y-auto rounded-3xl p-5 text-xs shadow-2xl">
      <div class="flex items-center justify-between gap-2">
        <span class="text-[15px] font-semibold">{appStore.t('share.title')}</span>
        <button
          type="button"
          onclick={() => (shareModal = null)}
          class="k-tap flex h-8 w-8 shrink-0 items-center justify-center rounded-full bg-black/6 hover:bg-black/10 dark:bg-white/10 dark:hover:bg-white/15"
          title={appStore.t('common.close')}
          aria-label={appStore.t('common.close')}
        >
          <svg viewBox="0 0 24 24" width="16" height="16" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round"><path d="M18 6L6 18M6 6l12 12" /></svg>
        </button>
      </div>

      <!-- 有效期选择 -->
      <div class="space-y-1.5">
        <div class="text-[11px] opacity-65">{appStore.t('share.expiryLabel')}</div>
        <div class="flex flex-wrap items-center gap-1.5">
          {#each [[1, appStore.t('share.days1')], [7, appStore.t('share.days7')], [30, appStore.t('share.days30')], [0, appStore.t('share.forever')], [-1, appStore.t('share.custom')]] as [val, label]}
            <button
              type="button"
              onclick={() => {
                if (!shareModal) return;
                shareModal.ttlPreset = val as any;
                if (val !== -1) refreshShareModalLinks();
              }}
              class="k-pill k-tap h-7 rounded-full px-3 font-medium {shareModal.ttlPreset === val
                ? 'bg-[var(--accent)] text-white shadow-xs'
                : 'bg-black/6 dark:bg-white/10'}"
            >{label}</button>
          {/each}
        </div>
        {#if shareModal.ttlPreset === -1}
          <div class="flex items-center gap-2 pt-1">
            <input
              type="number"
              min="1"
              max="3650"
              bind:value={shareModal.customDays}
              class="k-input h-8 w-28 rounded-xl px-3 text-xs"
            />
            <span class="opacity-65">{appStore.t('share.daysUnit')}</span>
            <button
              type="button"
              onclick={refreshShareModalLinks}
              class="k-pill k-tap h-8 rounded-full bg-[var(--accent)] px-3.5 font-medium text-white"
            >{appStore.t('share.updateExpiry')}</button>
          </div>
        {/if}
      </div>

      <!-- 分享链接 -->
      <div class="space-y-1.5 rounded-2xl border border-black/8 bg-black/[0.025] p-3 dark:border-white/10 dark:bg-white/[0.03]">
        <div class="flex items-center justify-between gap-2">
          <span class="font-medium">分享链接</span>
          <div class="flex items-center gap-1.5">
            <button
              type="button"
              disabled={shareModal.loading || normalUrls.length === 0}
              onclick={() => {
                normalUrls.forEach((url, idx) => {
                  setTimeout(() => {
                    const a = document.createElement('a');
                    a.href = url;
                    a.rel = 'noopener';
                    a.style.display = 'none';
                    document.body.appendChild(a);
                    a.click();
                    a.remove();
                  }, idx * 240);
                });
              }}
              class="k-pill k-tap h-6 rounded-full bg-black/8 px-2.5 text-[11px] font-medium dark:bg-white/12"
            >{appStore.t('share.directDownload')}</button>
            <button
              type="button"
              disabled={shareModal.loading || normalUrls.length === 0}
              onclick={async () => {
                const ok = await copyText(normalUrls.join('\n'));
                showNotice(ok ? '已复制分享链接' : appStore.t('common.copyFailed'), ok ? 'info' : 'err');
              }}
              class="k-pill k-tap h-6 rounded-full bg-[var(--accent)] px-2.5 text-[11px] font-medium text-white"
            >复制链接</button>
          </div>
        </div>
        <textarea
          readonly
          rows="2"
          value={shareModal.loading ? appStore.t('app.loading') : normalUrls.join('\n')}
          class="k-input w-full rounded-xl p-2 font-mono text-[11px]"
        ></textarea>
      </div>
    </div>
  </div>
{/if}

<!-- 独立悬浮任务进度提示层（多任务同时展示，进行中刷新/切页保留，完成后 3 秒自动消失） -->
{#if visibleJobs.length > 0}
  <div
    use:portal
    data-bg-jobs-dock="true"
    class="pointer-events-none fixed right-3 z-[80] flex max-h-[65vh] w-[min(340px,calc(100vw-1.5rem))] flex-col gap-2 overflow-y-auto sm:right-5"
    style="top: calc(3.6rem + env(safe-area-inset-top, 0px));"
  >
    {#each visibleJobs.slice(0, 6) as job (job.id)}
      <div class="glass-float k-anim-dock pointer-events-auto space-y-1.5 rounded-2xl px-3.5 py-2.5 text-xs shadow-2xl">
        <div class="flex items-center justify-between gap-2">
          <div class="flex min-w-0 items-center gap-2">
            <span
              class="k-pill h-5 shrink-0 rounded-full px-2 text-[10px] font-medium {job.status === 'done'
                ? 'bg-emerald-500/15 text-emerald-500 dark:text-emerald-400'
                : job.status === 'failed' || job.status === 'cancelled'
                  ? 'bg-red-500/15 text-red-400'
                  : 'bg-[var(--accent-15)] text-[var(--accent)]'}"
            >{jobKindLabel(job.kind)}</span>
            <span class="truncate font-medium opacity-90">{job.status === 'failed' ? appStore.err(job.message) : job.message}</span>
          </div>
          <div class="flex shrink-0 items-center gap-1.5">
            <span class="tabular-nums text-[11px] opacity-70">{job.progress}%</span>
            {#if job.status === 'running'}
              <button
                type="button"
                disabled={cancellingJobs.has(job.id)}
                onclick={() => cancelBgJob(job.id)}
                class="k-pill k-tap h-5 rounded-full bg-red-500/15 px-2.5 text-[10px] font-medium text-red-400 hover:bg-red-500/25 disabled:opacity-45"
              >{appStore.t('common.cancel')}</button>
            {:else}
              <button
                type="button"
                onclick={() => (appStore.dismissJob(job.id))}
                class="k-pill k-tap h-5 w-5 rounded-full bg-black/6 text-[10px] opacity-65 hover:opacity-100 dark:bg-white/10"
                title={appStore.t('common.close')}
              >✕</button>
            {/if}
          </div>
        </div>
        <div class="h-1 w-full overflow-hidden rounded-full bg-black/8 dark:bg-white/10">
          <div
            class="h-full rounded-full transition-all duration-300 {job.status === 'done' ? 'bg-emerald-500' : job.status === 'failed' || job.status === 'cancelled' ? 'bg-red-500' : 'bg-[var(--accent)]'}"
            style="width: {Math.min(100, Math.max(job.status === 'done' ? 100 : 4, job.progress || 0))}%"
          ></div>
        </div>
      </div>
    {/each}
  </div>
{/if}

<!-- 压缩与自定义加密密码弹窗 -->
{#if compressModal}
  <div
    use:portal
    use:backdropClose={() => { if (!compressModal?.busy) compressModal = null; }}
    class="k-anim-backdrop fixed inset-0 z-50 flex items-end justify-center bg-black/60 backdrop-blur-sm sm:items-center sm:p-4"
  >
    <form
      onsubmit={submitCompressModal}
      class="glass-float k-anim-sheet w-full max-w-sm space-y-3.5 rounded-t-3xl p-5 text-xs shadow-2xl sm:rounded-3xl"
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

      <div class="space-y-1">
        <span class="opacity-70">{appStore.t('archive.format')}</span>
        <div class="grid grid-cols-2 gap-2">
          {#each (['zip', '7z'] as const) as fmt}
            <button
              type="button"
              onclick={() => {
                if (!compressModal) return;
                const nextName = compressModal.name.replace(/\.(zip|7z)$/i, '') + '.' + fmt;
                compressModal = { ...compressModal, format: fmt, name: nextName };
              }}
              class="k-pill k-tap h-8 rounded-xl border font-medium uppercase {compressModal.format === fmt
                ? 'border-[var(--accent)] bg-[var(--accent-15)] text-[var(--accent)]'
                : 'border-black/10 bg-black/[0.03] dark:border-white/10 dark:bg-white/[0.05]'}"
            >.{fmt}</button>
          {/each}
        </div>
      </div>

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
{#if conflictModal}
  <div
    use:portal
    use:backdropClose={() => { if (!conflictModal?.busy) conflictModal = null; }}
    class="k-anim-backdrop fixed inset-0 z-[70] flex items-end justify-center bg-black/60 backdrop-blur-sm sm:items-center sm:p-4"
  >
    <div class="glass-float k-anim-sheet w-full max-w-md space-y-3.5 rounded-t-3xl p-5 text-xs shadow-2xl sm:rounded-3xl">
      <div class="flex items-center justify-between gap-2">
        <h3 class="text-[15px] font-semibold">目标目录中已存在同名项</h3>
        <button
          type="button"
          disabled={conflictModal.busy}
          onclick={() => (conflictModal = null)}
          class="k-tap flex h-7 w-7 items-center justify-center rounded-full bg-black/6 hover:bg-black/10 disabled:opacity-40 dark:bg-white/10"
          aria-label={appStore.t('common.close')}
        >✕</button>
      </div>

      <p class="leading-relaxed opacity-75">
        目标目录 <span class="font-mono font-medium opacity-100">/{conflictModal.targetDir || ''}</span> 中已存在 {conflictModal.conflicts.length} 个同名文件或文件夹：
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
          class="k-pill k-tap flex h-9 w-full items-center justify-between rounded-xl bg-[var(--accent)] px-3.5 font-medium text-white shadow hover:brightness-110 disabled:opacity-50"
        >
          <span>替换目标中的文件</span>
          <span class="text-[11px] opacity-85">覆盖原有内容</span>
        </button>
        <button
          type="button"
          disabled={conflictModal.busy}
          data-conflict-action="rename"
          onclick={() => resolveConflictModal('rename')}
          class="k-pill k-tap flex h-9 w-full items-center justify-between rounded-xl border border-black/10 bg-black/[0.04] px-3.5 font-medium hover:bg-black/[0.08] disabled:opacity-50 dark:border-white/12 dark:bg-white/[0.06] dark:hover:bg-white/[0.1]"
        >
          <span>保留两者（自动改名）</span>
          <span class="text-[11px] opacity-60">如 名称 (1)</span>
        </button>
        <button
          type="button"
          disabled={conflictModal.busy}
          data-conflict-action="skip"
          onclick={() => resolveConflictModal('skip')}
          class="k-pill k-tap flex h-9 w-full items-center justify-between rounded-xl border border-black/10 bg-black/[0.04] px-3.5 font-medium hover:bg-black/[0.08] disabled:opacity-50 dark:border-white/12 dark:bg-white/[0.06] dark:hover:bg-white/[0.1]"
        >
          <span>跳过同名项</span>
          <span class="text-[11px] opacity-60">保留目标不变</span>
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
