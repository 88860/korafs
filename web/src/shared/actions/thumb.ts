/**
 * 双优先级全速目录拉取 + 视口优先 + 可中断 + 可恢复缩略图 Action
 * - 打开目录时：视口内/附近项目优先进入高优队列（秒开），其余目录内项目同步进入次优预拉取队列，
 *   视口加载完成后自动全速拉取整个当前目录的所有缩略图（并发 6）；用户滚动时新进入视口的项目立即提权插队
 * - 切目录、切标签页或打开视频播放器时调用 abortPendingThumbs() 立即中止所有在途与待发请求并释放后端 ffmpeg
 * - 返回文件列表或关闭播放器后调用 resumePendingThumbs() 自动恢复尚未加载完成的缩略图
 * - 内置 512 条 LRU Blob 缓存，返回已访问目录时零网络秒开
 */

import { notifyUnauthorized } from '../api/client';

const MAX_CONCURRENT = 6;
const MAX_CACHE = 512;

interface QueueTask {
  url: string;
  node: HTMLImageElement;
  cancelled: boolean;
  priority: 'high' | 'low';
  controller?: AbortController;
  onDone: (ok: boolean, aborted: boolean, retryable?: boolean, permanent?: boolean) => void;
}

interface ThumbInstance {
  node: HTMLImageElement;
  resume: (retryFailed?: boolean) => void;
  cancelRetry: () => void;
}

const blobCache = new Map<string, string>();
const activeBlobRefs = new Map<string, number>();
const pendingRevoke = new Set<string>();
const nodeBlobSrc = new WeakMap<HTMLImageElement, string>();
const permanentFailedUrls = new Set<string>();
const highPriorityQueue = new Set<QueueTask>();
const folderPreloadQueue = new Set<QueueTask>();
const inFlightControllers = new Map<AbortController, QueueTask>();
const mountedThumbs = new Set<ThumbInstance>();
let activeCount = 0;
let suspendCount = 0;
let cacheEpoch = 0;

function bindNodeBlob(node: HTMLImageElement, nextUrl: string | null) {
  const prev = nodeBlobSrc.get(node);
  if (prev === nextUrl) return;
  if (prev) {
    const cnt = (activeBlobRefs.get(prev) ?? 1) - 1;
    if (cnt <= 0) {
      activeBlobRefs.delete(prev);
      if (pendingRevoke.delete(prev)) {
        URL.revokeObjectURL(prev);
      }
    } else {
      activeBlobRefs.set(prev, cnt);
    }
    nodeBlobSrc.delete(node);
  }
  if (nextUrl) {
    activeBlobRefs.set(nextUrl, (activeBlobRefs.get(nextUrl) ?? 0) + 1);
    nodeBlobSrc.set(node, nextUrl);
    node.src = nextUrl;
  } else {
    node.removeAttribute('src');
  }
}

function isBlobUrlInUse(blobUrl: string): boolean {
  return (activeBlobRefs.get(blobUrl) ?? 0) > 0;
}

function getCached(url: string): string | undefined {
  const hit = blobCache.get(url);
  if (hit !== undefined) {
    blobCache.delete(url);
    blobCache.set(url, hit);
  }
  return hit;
}

function setCached(url: string, blobUrl: string) {
  if (blobCache.has(url)) {
    const old = blobCache.get(url)!;
    if (old !== blobUrl && !isBlobUrlInUse(old)) URL.revokeObjectURL(old);
    blobCache.delete(url);
  }
  if (blobCache.size >= MAX_CACHE && blobCache.size > activeBlobRefs.size) {
    for (const [k, v] of blobCache.entries()) {
      if (blobCache.size < MAX_CACHE) break;
      if (!isBlobUrlInUse(v)) {
        URL.revokeObjectURL(v);
        blobCache.delete(k);
      }
    }
  }
  blobCache.set(url, blobUrl);
}

// 每种 (scrollRoot, rootMargin) 共享单一 IntersectionObserver，消除数千个实例与同步 getBoundingClientRect() 强制重排
type SharedIoEntry = {
  io: IntersectionObserver;
  callbacks: WeakMap<Element, (isIntersecting: boolean) => void>;
};
const sharedObservers = new WeakMap<Element, Map<string, SharedIoEntry>>();
const windowObservers = new Map<string, SharedIoEntry>();

function getSharedObserver(root: Element | null, rootMargin: string): SharedIoEntry {
  const table = root
    ? (sharedObservers.get(root) ?? (() => { const m = new Map<string, SharedIoEntry>(); sharedObservers.set(root, m); return m; })())
    : windowObservers;
  const hit = table.get(rootMargin);
  if (hit) return hit;
  const callbacks = new WeakMap<Element, (isIntersecting: boolean) => void>();
  const io = new IntersectionObserver(
    (entries) => {
      for (const entry of entries) {
        const cb = callbacks.get(entry.target);
        if (cb) cb(entry.isIntersecting);
      }
    },
    { root, rootMargin, threshold: 0 }
  );
  const created: SharedIoEntry = { io, callbacks };
  table.set(rootMargin, created);
  return created;
}

function dequeueNextTask(): QueueTask | undefined {
  const hi = highPriorityQueue.values().next().value;
  if (hi) {
    highPriorityQueue.delete(hi);
    return hi;
  }
  const lo = folderPreloadQueue.values().next().value;
  if (lo) {
    folderPreloadQueue.delete(lo);
    return lo;
  }
  return undefined;
}

function removeFromQueue(queue: Set<QueueTask>, task: QueueTask): boolean {
  return queue.delete(task);
}

function pumpQueue() {
  if (suspendCount > 0) return;
  while (activeCount < MAX_CONCURRENT) {
    const task = dequeueNextTask();
    if (!task) break;
    if (task.cancelled || !task.node.isConnected) {
      task.onDone(false, true);
      continue;
    }

    const cached = getCached(task.url);
    if (cached) {
      bindNodeBlob(task.node, cached);
      task.node.dataset.thumbState = 'loaded';
      task.onDone(true, false);
      continue;
    }

    activeCount += 1;
    const epoch = cacheEpoch;
    const ctrl = new AbortController();
    task.controller = ctrl;
    inFlightControllers.set(ctrl, task);
    let timedOut = false;
    const timeoutId = setTimeout(() => {
      timedOut = true;
      ctrl.abort();
    }, 90000);

    fetch(task.url, {
      credentials: 'include',
      signal: ctrl.signal,
      ...({ priority: 'low' } as Record<string, unknown>),
    })
      .then((res) => {
        if (!res.ok) {
          if (res.status === 401) notifyUnauthorized();
          const err = new Error(String(res.status)) as Error & { status?: number };
          err.status = res.status;
          throw err;
        }
        return res.blob();
      })
      .then((blob) => {
        if (blob.size === 0) throw new Error('empty thumb');
        if (epoch !== cacheEpoch || task.cancelled || !task.node.isConnected) {
          task.onDone(false, true, false, false);
          return;
        }
        const objUrl = URL.createObjectURL(blob);
        setCached(task.url, objUrl);
        bindNodeBlob(task.node, objUrl);
        task.node.dataset.thumbState = 'loaded';
        task.onDone(true, false, false, false);
      })
      .catch((err: unknown) => {
        const aborted = !timedOut && (ctrl.signal.aborted || task.cancelled);
        const status = Number((err as { status?: unknown } | null)?.status || 0);
        const permanent = status === 415 || status === 422;
        const nonRetryable = status === 401 || status === 403 || status === 404 || permanent || status === 425;
        if (permanent && epoch === cacheEpoch) {
          if (permanentFailedUrls.size > 2048) permanentFailedUrls.clear();
          permanentFailedUrls.add(task.url);
        }
        if (!aborted && task.node.isConnected) {
          task.node.dataset.thumbState = 'error';
          task.node.dispatchEvent(new Event('error'));
        }
        task.onDone(false, aborted, !nonRetryable, permanent);
      })
      .finally(() => {
        clearTimeout(timeoutId);
        inFlightControllers.delete(ctrl);
        activeCount = Math.max(0, activeCount - 1);
        pumpQueue();
      });
  }
}

/** 切换目录、切标签页或打开视频播放器时立即取消所有待发与在途缩略图请求 */
export function abortPendingThumbs() {
  for (const inst of mountedThumbs) {
    inst.cancelRetry();
  }
  for (const t of highPriorityQueue) {
    t.cancelled = true;
    t.onDone(false, true);
  }
  highPriorityQueue.clear();
  for (const t of folderPreloadQueue) {
    t.cancelled = true;
    t.onDone(false, true);
  }
  folderPreloadQueue.clear();
  const inFlight = [...inFlightControllers.entries()];
  inFlightControllers.clear();
  for (const [ctrl, task] of inFlight) {
    task.cancelled = true;
    ctrl.abort();
    task.onDone(false, true);
  }
}

/** 引用计数暂停缩略图队列（播放视频等高优先场景下彻底拦截入队与重试） */
export function suspendThumbs() {
  suspendCount += 1;
  abortPendingThumbs();
}

/** 释放一次暂停计数，仅当归零且页面允许时恢复尚未完成加载的缩略图 */
export function resumeThumbs(retryFailed = false) {
  suspendCount = Math.max(0, suspendCount - 1);
  if (suspendCount === 0 && canAutoResumeOnVisible()) {
    resumePendingThumbs(retryFailed);
  }
}

/** 返回文件页、目录刷新或关闭播放器后，自动恢复尚未完成加载的缩略图 */
export function resumePendingThumbs(retryFailed = false) {
  if (suspendCount > 0) return;
  for (const inst of mountedThumbs) {
    inst.resume(retryFailed);
  }
}

/** 退出登录或切换账号时彻底清空私有缩略图 Blob 缓存并释放内存 */
export function clearAllThumbCache() {
  cacheEpoch += 1;
  abortPendingThumbs();
  for (const blobUrl of blobCache.values()) {
    if (isBlobUrlInUse(blobUrl)) pendingRevoke.add(blobUrl);
    else URL.revokeObjectURL(blobUrl);
  }
  blobCache.clear();
  permanentFailedUrls.clear();
}

function parseThumbKeyParams(url: string): { mount: string; path: string } | null {
  try {
    const u = new URL(url, typeof window !== 'undefined' ? window.location.origin : 'http://localhost');
    return {
      mount: u.searchParams.get('mount') || '',
      path: (u.searchParams.get('path') || '').replace(/^\/+|\/+$/g, ''),
    };
  } catch {
    return null;
  }
}

/** 删除、重命名或移动文件/目录后，同步清除前端内存中的缩略图 Blob 缓存，防止旧缩略图残留 */
export function evictThumbCache(mount: string, paths?: string[]) {
  const cleanPaths = (paths ?? [])
    .filter(Boolean)
    .map((p) => p.replace(/^\/+|\/+$/g, ''));

  const matches = (key: string): boolean => {
    const parsed = parseThumbKeyParams(key);
    if (!parsed || parsed.mount !== mount) return false;
    if (cleanPaths.length === 0) return true;
    return cleanPaths.some((cp) => parsed.path === cp || parsed.path.startsWith(`${cp}/`));
  };

  for (const [key, blobUrl] of [...blobCache.entries()]) {
    if (matches(key)) {
      if (isBlobUrlInUse(blobUrl)) pendingRevoke.add(blobUrl);
      else URL.revokeObjectURL(blobUrl);
      blobCache.delete(key);
    }
  }
  for (const key of [...permanentFailedUrls]) {
    if (matches(key)) permanentFailedUrls.delete(key);
  }
}

export function lazyThumb(node: HTMLImageElement, url: string) {
  let currentUrl = url;
  let currentTask: QueueTask | null = null;
  let unwatchIo: (() => void) | null = null;
  let loaded = false;
  let failed = false;
  let inQueue = false;
  let retryCount = 0;
  let retryTimer: ReturnType<typeof setTimeout> | null = null;

  const detachIo = () => {
    if (unwatchIo) {
      unwatchIo();
      unwatchIo = null;
    }
  };

  const watchIo = (margin: string, cb: (isIntersecting: boolean) => void) => {
    detachIo();
    if (typeof IntersectionObserver === 'undefined') return;
    const scrollRoot = typeof document !== 'undefined' ? document.getElementById('korafs-main-scroll') : null;
    const shared = getSharedObserver(scrollRoot, margin);
    shared.callbacks.set(node, cb);
    shared.io.observe(node);
    unwatchIo = () => {
      shared.callbacks.delete(node);
      shared.io.unobserve(node);
    };
  };

  const clearRetryTimer = () => {
    if (retryTimer !== null) {
      clearTimeout(retryTimer);
      retryTimer = null;
    }
  };

  const setLoaded = (src: string) => {
    loaded = true;
    failed = false;
    inQueue = false;
    bindNodeBlob(node, src);
    node.dataset.thumbState = 'loaded';
  };

  const schedule = (targetUrl: string, priority: 'high' | 'low') => {
    if (loaded || !targetUrl) return;
    if (currentTask && !currentTask.cancelled && currentTask.url === targetUrl) {
      // 已在次优预拉取队列中且用户滚动到视口时，立即提权到高优队列插队
      if (priority === 'high' && currentTask.priority === 'low') {
        if (removeFromQueue(folderPreloadQueue, currentTask)) {
          currentTask.priority = 'high';
          highPriorityQueue.add(currentTask);
          pumpQueue();
        }
      }
      return;
    }
    if (currentTask) {
      currentTask.cancelled = true;
      currentTask.controller?.abort();
      removeFromQueue(highPriorityQueue, currentTask);
      removeFromQueue(folderPreloadQueue, currentTask);
      currentTask = null;
    }
    if (permanentFailedUrls.has(targetUrl)) {
      failed = true;
      node.dataset.thumbState = 'error';
      node.dispatchEvent(new Event('error'));
      return;
    }
    const cached = getCached(targetUrl);
    if (cached) {
      setLoaded(cached);
      return;
    }
    if (suspendCount > 0) return;
    inQueue = true;
    node.dataset.thumbState = 'loading';
    const task: QueueTask = {
      url: targetUrl,
      node,
      cancelled: false,
      priority,
      onDone: (ok, aborted, retryable = true, permanent = false) => {
        // 若已被更新的 task 取代，禁止旧回调覆盖新任务的 inQueue / failed 状态
        if (currentTask !== task) return;
        currentTask = null;
        inQueue = false;
        if (ok) {
          loaded = true;
          failed = false;
          retryCount = 0;
          clearRetryTimer();
        } else if (!aborted) {
          if (permanent) {
            failed = true;
            return;
          }
          const delays = [2000, 5000, 12000, 25000];
          if (retryable && retryCount < delays.length && node.isConnected && currentUrl === targetUrl) {
            const delay = delays[retryCount];
            retryCount += 1;
            clearRetryTimer();
            retryTimer = setTimeout(() => {
              retryTimer = null;
              if (!loaded && !inQueue && node.isConnected && currentUrl === targetUrl) {
                observe(currentUrl);
              }
            }, delay);
          } else {
            failed = true;
            if (typeof IntersectionObserver !== 'undefined' && node.isConnected && currentUrl === targetUrl) {
              let sawInitial = false;
              let wasIntersecting = false;
              watchIo('200px 0px', (isNow) => {
                if (!sawInitial) {
                  sawInitial = true;
                  wasIntersecting = isNow;
                  return;
                }
                if (isNow && !wasIntersecting && failed && !loaded && !permanentFailedUrls.has(currentUrl)) {
                  detachIo();
                  failed = false;
                  retryCount = 0;
                  observe(currentUrl);
                }
                wasIntersecting = isNow;
              });
            }
          }
        }
      },
    };
    currentTask = task;
    if (priority === 'high') {
      highPriorityQueue.add(task);
    } else {
      folderPreloadQueue.add(task);
    }
    pumpQueue();
  };

  const observe = (targetUrl: string) => {
    detachIo();
    if (!targetUrl || loaded) return;
    if (permanentFailedUrls.has(targetUrl)) {
      failed = true;
      node.dataset.thumbState = 'error';
      node.dispatchEvent(new Event('error'));
      return;
    }
    const cached = getCached(targetUrl);
    if (cached) {
      setLoaded(cached);
      return;
    }
    if (suspendCount > 0) return;
    node.dataset.thumbState = 'loading';
    if (typeof IntersectionObserver === 'undefined') {
      schedule(targetUrl, 'high');
      return;
    }
    // 先入次优队列并用共享 IntersectionObserver 异步提权视口内项，彻底消除数千次同步 getBoundingClientRect() 重排
    schedule(targetUrl, 'low');
    watchIo('320px 0px', (isNow) => {
      if (isNow) {
        detachIo();
        schedule(targetUrl, 'high');
      }
    });
  };

  const inst: ThumbInstance = {
    node,
    resume(retryFailed = false) {
      if (retryFailed && failed && !permanentFailedUrls.has(currentUrl)) {
        failed = false;
        retryCount = 0;
      }
      if (!loaded && !failed && !inQueue && node.isConnected && currentUrl) {
        observe(currentUrl);
      }
    },
    cancelRetry() {
      clearRetryTimer();
    },
  };
  mountedThumbs.add(inst);

  observe(url);

  return {
    update(nextUrl: string) {
      if (nextUrl === currentUrl) {
        if (!loaded && !failed && !inQueue && node.isConnected) {
          observe(currentUrl);
        }
        return;
      }
      currentUrl = nextUrl;
      loaded = false;
      failed = false;
      inQueue = false;
      retryCount = 0;
      clearRetryTimer();
      if (currentTask) {
        currentTask.cancelled = true;
        currentTask.controller?.abort();
        removeFromQueue(highPriorityQueue, currentTask);
        removeFromQueue(folderPreloadQueue, currentTask);
        currentTask = null;
      }
      bindNodeBlob(node, null);
      observe(nextUrl);
    },
    destroy() {
      mountedThumbs.delete(inst);
      clearRetryTimer();
      detachIo();
      bindNodeBlob(node, null);
      if (currentTask) {
        currentTask.cancelled = true;
        currentTask.controller?.abort();
        removeFromQueue(highPriorityQueue, currentTask);
        removeFromQueue(folderPreloadQueue, currentTask);
        currentTask = null;
      }
    },
  };
}

let canAutoResumeOnVisible: () => boolean = () => true;

export function setThumbVisibilityGuard(fn: () => boolean) {
  canAutoResumeOnVisible = fn;
}

if (typeof document !== 'undefined') {
  document.addEventListener('visibilitychange', () => {
    if (document.visibilityState === 'visible' && suspendCount === 0 && canAutoResumeOnVisible()) {
      resumePendingThumbs(true);
    }
  });
}
