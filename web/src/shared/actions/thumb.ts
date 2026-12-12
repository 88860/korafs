/**
 * 并发受控 + 可中断 + 视口懒加载缩略图 Action
 * - 严格限制同时在途请求数为 2，确保 HTTP/1.1 6 连接池中始终留出 4 条通道给目录切换、返回与视频起播
 * - 切换目录时调用 abortPendingThumbs() 立即中止全部旧目录缩略图请求，联动后端 kill_on_drop 释放 ffmpeg
 * - 内置 256 条 LRU Blob 缓存，返回已访问目录时零网络秒开
 */

const MAX_CONCURRENT = 2;
const MAX_CACHE = 256;

interface QueueTask {
  url: string;
  node: HTMLImageElement;
  cancelled: boolean;
}

const blobCache = new Map<string, string>();
const pendingQueue: QueueTask[] = [];
const inFlightControllers = new Set<AbortController>();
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

function pumpQueue() {
  while (activeCount < MAX_CONCURRENT && pendingQueue.length > 0) {
    const task = pendingQueue.shift()!;
    if (task.cancelled || !task.node.isConnected) continue;

    const cached = getCached(task.url);
    if (cached) {
      task.node.src = cached;
      continue;
    }

    activeCount += 1;
    const ctrl = new AbortController();
    inFlightControllers.add(ctrl);

    fetch(task.url, { credentials: 'include', signal: ctrl.signal })
      .then((res) => {
        if (!res.ok) throw new Error(String(res.status));
        return res.blob();
      })
      .then((blob) => {
        const objUrl = URL.createObjectURL(blob);
        setCached(task.url, objUrl);
        if (!task.cancelled && task.node.isConnected) {
          task.node.src = objUrl;
        }
      })
      .catch(() => {
        // 中止或缩略图生成失败时静默保持占位，触发 onerror 兜底逻辑（仅非 AbortError）
        if (!ctrl.signal.aborted && !task.cancelled && task.node.isConnected) {
          task.node.dispatchEvent(new Event('error'));
        }
      })
      .finally(() => {
        inFlightControllers.delete(ctrl);
        activeCount = Math.max(0, activeCount - 1);
        pumpQueue();
      });
  }
}

/** 切换目录或返回上一级时立即取消所有待发与在途缩略图请求 */
export function abortPendingThumbs() {
  for (const t of pendingQueue) {
    t.cancelled = true;
  }
  pendingQueue.length = 0;
  for (const ctrl of inFlightControllers) {
    ctrl.abort();
  }
  inFlightControllers.clear();
}

export function lazyThumb(node: HTMLImageElement, url: string) {
  let currentUrl = url;
  let currentTask: QueueTask | null = null;
  let observer: IntersectionObserver | null = null;

  const schedule = (targetUrl: string) => {
    if (currentTask) {
      currentTask.cancelled = true;
      currentTask = null;
    }
    if (!targetUrl) return;
    const cached = getCached(targetUrl);
    if (cached) {
      node.src = cached;
      return;
    }
    const task: QueueTask = { url: targetUrl, node, cancelled: false };
    currentTask = task;
    pendingQueue.push(task);
    pumpQueue();
  };

  const observe = (targetUrl: string) => {
    observer?.disconnect();
    observer = null;
    if (!targetUrl) return;
    const cached = getCached(targetUrl);
    if (cached) {
      node.src = cached;
      return;
    }
    if (typeof IntersectionObserver === 'undefined') {
      schedule(targetUrl);
      return;
    }
    observer = new IntersectionObserver(
      (entries) => {
        if (entries.some((e) => e.isIntersecting)) {
          observer?.disconnect();
          observer = null;
          schedule(targetUrl);
        }
      },
      { rootMargin: '240px 0px' }
    );
    observer.observe(node);
  };

  observe(currentUrl);

  return {
    update(nextUrl: string) {
      if (nextUrl === currentUrl) return;
      currentUrl = nextUrl;
      observe(nextUrl);
    },
    destroy() {
      observer?.disconnect();
      observer = null;
      if (currentTask) {
        currentTask.cancelled = true;
        currentTask = null;
      }
    },
  };
}
