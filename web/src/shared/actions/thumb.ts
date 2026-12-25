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
const permanentFailedUrls = new Set<string>();
const highPriorityQueue: QueueTask[] = [];
const folderPreloadQueue: QueueTask[] = [];
const inFlightControllers = new Set<AbortController>();
const mountedThumbs = new Set<ThumbInstance>();
let activeCount = 0;

function isBlobUrlInUse(blobUrl: string): boolean {
  for (const inst of mountedThumbs) {
    if (inst.node.isConnected && inst.node.src === blobUrl) return true;
  }
  return false;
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
  while (blobCache.size >= MAX_CACHE) {
    // 优先驱逐当前不在 DOM 中展示的最老缓存，并在离开超大目录后持续回收至上限以内
    let evicted = false;
    for (const [k, v] of blobCache.entries()) {
      if (!isBlobUrlInUse(v)) {
        URL.revokeObjectURL(v);
        blobCache.delete(k);
        evicted = true;
        break;
      }
    }
    if (!evicted) break;
  }
  blobCache.set(url, blobUrl);
}

function isNodeNearViewport(node: HTMLElement, root: HTMLElement | null): boolean {
  if (!node.isConnected) return false;
  const rect = node.getBoundingClientRect();
  if (rect.width === 0 && rect.height === 0) return false;
  const margin = 320;
  if (root) {
    const r = root.getBoundingClientRect();
    return rect.bottom >= r.top - margin && rect.top <= r.bottom + margin;
  }
  const vh = window.innerHeight || document.documentElement.clientHeight || 900;
  return rect.bottom >= -margin && rect.top <= vh + margin;
}

function dequeueNextTask(): QueueTask | undefined {
  if (highPriorityQueue.length > 0) return highPriorityQueue.shift();
  if (folderPreloadQueue.length > 0) return folderPreloadQueue.shift();
  return undefined;
}

function removeFromQueue(queue: QueueTask[], task: QueueTask): boolean {
  const idx = queue.indexOf(task);
  if (idx >= 0) {
    queue.splice(idx, 1);
    return true;
  }
  return false;
}

function pumpQueue() {
  while (activeCount < MAX_CONCURRENT) {
    const task = dequeueNextTask();
    if (!task) break;
    if (task.cancelled || !task.node.isConnected) {
      task.onDone(false, true);
      continue;
    }

    const cached = getCached(task.url);
    if (cached) {
      task.node.src = cached;
      task.node.dataset.thumbState = 'loaded';
      task.onDone(true, false);
      continue;
    }

    activeCount += 1;
    const ctrl = new AbortController();
    task.controller = ctrl;
    inFlightControllers.add(ctrl);
    let timedOut = false;
    const timeoutId = setTimeout(() => {
      timedOut = true;
      ctrl.abort();
    }, 90000);

    fetch(task.url, { credentials: 'include', signal: ctrl.signal })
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
        const objUrl = URL.createObjectURL(blob);
        setCached(task.url, objUrl);
        if (!task.cancelled && task.node.isConnected) {
          task.node.src = objUrl;
          task.node.dataset.thumbState = 'loaded';
          task.onDone(true, false, false, false);
        } else {
          task.onDone(false, true, false, false);
        }
      })
      .catch((err: unknown) => {
        const aborted = !timedOut && (ctrl.signal.aborted || task.cancelled);
        const status = Number((err as { status?: unknown } | null)?.status || 0);
        const permanent = status === 415 || status === 422;
        const nonRetryable = status === 403 || status === 404 || permanent || status === 425;
        if (permanent) {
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
  highPriorityQueue.length = 0;
  for (const t of folderPreloadQueue) {
    t.cancelled = true;
    t.onDone(false, true);
  }
  folderPreloadQueue.length = 0;
  for (const ctrl of inFlightControllers) {
    ctrl.abort();
  }
  inFlightControllers.clear();
}

/** 返回文件页、目录刷新或关闭播放器后，自动恢复尚未完成加载的缩略图 */
export function resumePendingThumbs(retryFailed = false) {
  for (const inst of mountedThumbs) {
    inst.resume(retryFailed);
  }
}

/** 退出登录或切换账号时彻底清空私有缩略图 Blob 缓存并释放内存 */
export function clearAllThumbCache() {
  abortPendingThumbs();
  for (const blobUrl of blobCache.values()) {
    URL.revokeObjectURL(blobUrl);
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
      URL.revokeObjectURL(blobUrl);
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
  let observer: IntersectionObserver | null = null;
  let loaded = false;
  let failed = false;
  let inQueue = false;
  let retryCount = 0;
  let retryTimer: ReturnType<typeof setTimeout> | null = null;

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
    node.src = src;
    node.dataset.thumbState = 'loaded';
  };

  const schedule = (targetUrl: string, priority: 'high' | 'low') => {
    if (loaded || !targetUrl) return;
    if (currentTask && !currentTask.cancelled && currentTask.url === targetUrl) {
      // 已在次优预拉取队列中且用户滚动到视口时，立即提权到高优队列插队
      if (priority === 'high' && currentTask.priority === 'low') {
        if (removeFromQueue(folderPreloadQueue, currentTask)) {
          currentTask.priority = 'high';
          highPriorityQueue.push(currentTask);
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
              const scrollRoot = typeof document !== 'undefined' ? document.getElementById('korafs-main-scroll') : null;
              observer?.disconnect();
              let wasIntersecting = isNodeNearViewport(node, scrollRoot);
              observer = new IntersectionObserver(
                (entries) => {
                  const isNow = entries.some((e) => e.isIntersecting);
                  if (isNow && !wasIntersecting && failed && !loaded && !permanentFailedUrls.has(currentUrl)) {
                    observer?.disconnect();
                    observer = null;
                    failed = false;
                    retryCount = 0;
                    observe(currentUrl);
                  }
                  wasIntersecting = isNow;
                },
                { root: scrollRoot, rootMargin: '200px 0px', threshold: 0 }
              );
              observer.observe(node);
            }
          }
        }
      },
    };
    currentTask = task;
    if (priority === 'high') {
      highPriorityQueue.push(task);
    } else {
      folderPreloadQueue.push(task);
    }
    pumpQueue();
  };

  const observe = (targetUrl: string) => {
    observer?.disconnect();
    observer = null;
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
    node.dataset.thumbState = 'loading';
    const scrollRoot = typeof document !== 'undefined' ? document.getElementById('korafs-main-scroll') : null;
    if (typeof IntersectionObserver === 'undefined' || isNodeNearViewport(node, scrollRoot)) {
      schedule(targetUrl, 'high');
      return;
    }
    // 当前打开文件夹内的视口外缩略图先入次优队列（待视口加载完自动全速拉取），
    // 同时保持 IntersectionObserver 监听：一旦滚动进入视口立即提权插队
    schedule(targetUrl, 'low');
    observer = new IntersectionObserver(
      (entries) => {
        if (entries.some((e) => e.isIntersecting)) {
          observer?.disconnect();
          observer = null;
          schedule(targetUrl, 'high');
        }
      },
      { root: scrollRoot, rootMargin: '320px 0px', threshold: 0 }
    );
    observer.observe(node);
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
      node.removeAttribute('src');
      observe(nextUrl);
    },
    destroy() {
      mountedThumbs.delete(inst);
      clearRetryTimer();
      observer?.disconnect();
      observer = null;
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
    if (document.visibilityState === 'visible' && canAutoResumeOnVisible()) {
      resumePendingThumbs(true);
    }
  });
}
