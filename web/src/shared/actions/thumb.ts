/**
 * 双优先级全速目录拉取 + 视口优先 + 可中断 + 可恢复缩略图 Action
 * - 打开目录时：视口内/附近项目优先进入高优队列（秒开），其余目录内项目同步进入次优预拉取队列，
 *   视口加载完成后自动全速拉取整个当前目录的所有缩略图（并发 6）；用户滚动时新进入视口的项目立即提权插队
 * - 切目录、切标签页或打开视频播放器时调用 abortPendingThumbs() 立即中止所有在途与待发请求并释放后端 ffmpeg
 * - 返回文件列表或关闭播放器后调用 resumePendingThumbs() 自动恢复尚未加载完成的缩略图
 * - 内置 512 条 LRU Blob 缓存，返回已访问目录时零网络秒开
 */

const MAX_CONCURRENT = 6;
const MAX_CACHE = 512;

interface QueueTask {
  url: string;
  node: HTMLImageElement;
  cancelled: boolean;
  priority: 'high' | 'low';
  onDone: (ok: boolean, aborted: boolean, retryable?: boolean) => void;
}

interface ThumbInstance {
  resume: (retryFailed?: boolean) => void;
  cancelRetry: () => void;
}

const blobCache = new Map<string, string>();
const highPriorityQueue: QueueTask[] = [];
const folderPreloadQueue: QueueTask[] = [];
const inFlightControllers = new Set<AbortController>();
const mountedThumbs = new Set<ThumbInstance>();
let activeCount = 0;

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
    if (old !== blobUrl) URL.revokeObjectURL(old);
    blobCache.delete(url);
  } else if (blobCache.size >= MAX_CACHE) {
    const oldestKey = blobCache.keys().next().value;
    if (oldestKey !== undefined) {
      const oldestUrl = blobCache.get(oldestKey);
      if (oldestUrl) URL.revokeObjectURL(oldestUrl);
      blobCache.delete(oldestKey);
    }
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
    inFlightControllers.add(ctrl);
    let timedOut = false;
    const timeoutId = setTimeout(() => {
      timedOut = true;
      ctrl.abort();
    }, 90000);

    fetch(task.url, { credentials: 'include', signal: ctrl.signal })
      .then((res) => {
        if (!res.ok) {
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
          task.onDone(true, false, false);
        } else {
          task.onDone(false, true, false);
        }
      })
      .catch((err: unknown) => {
        const aborted = !timedOut && (ctrl.signal.aborted || task.cancelled);
        const status = Number((err as { status?: unknown } | null)?.status || 0);
        const nonRetryable = status === 403 || status === 404 || status === 415 || status === 422 || status === 425;
        if (!aborted && task.node.isConnected) {
          task.node.dataset.thumbState = 'error';
          task.node.dispatchEvent(new Event('error'));
        }
        task.onDone(false, aborted, !nonRetryable);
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

/** 删除、重命名或移动文件/目录后，同步清除前端内存中的缩略图 Blob 缓存，防止旧缩略图残留 */
export function evictThumbCache(mount: string, paths?: string[]) {
  const mountNeedle = `mount=${encodeURIComponent(mount)}`;
  const prefixes = (paths ?? [])
    .filter(Boolean)
    .map((p) => {
      const clean = p.replace(/^\/+|\/+$/g, '');
      const enc = encodeURIComponent(clean);
      return [`path=${enc}&`, `path=${enc}%2F`, `path=${enc}%2f`];
    })
    .flat();

  for (const [key, blobUrl] of [...blobCache.entries()]) {
    if (!key.includes(mountNeedle)) continue;
    if (prefixes.length === 0 || prefixes.some((pref) => key.includes(pref) || key.endsWith(pref.slice(0, -1)))) {
      URL.revokeObjectURL(blobUrl);
      blobCache.delete(key);
    }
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
      currentTask = null;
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
      onDone: (ok, aborted, retryable = true) => {
        if (currentTask === task) {
          currentTask = null;
        }
        inQueue = false;
        if (ok) {
          loaded = true;
          failed = false;
          retryCount = 0;
          clearRetryTimer();
        } else if (!aborted) {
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
                  if (isNow && !wasIntersecting && failed && !loaded) {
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
    resume(retryFailed = false) {
      if (retryFailed && failed) {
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
        currentTask = null;
      }
    },
  };
}

if (typeof document !== 'undefined') {
  document.addEventListener('visibilitychange', () => {
    if (document.visibilityState === 'visible') {
      resumePendingThumbs(true);
    }
  });
}
