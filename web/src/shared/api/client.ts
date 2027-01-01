export interface FileEntry {
  name: string; path: string; is_dir: boolean; is_hidden?: boolean; size: number; mtime: number; mime: string; item_count?: number | null;
}
export interface DownloadTask {
  id: string; engine: 'qb' | 'aria2' | 'transmission' | 'xunlei'; name: string; status: string;
  progress: number; total_size: number; completed_size: number;
  dl_speed: number; ul_speed: number; save_path: string; has_video?: boolean; created_at?: number; seen_complete?: number | null; error_message?: string | null; info_hash?: string | null;
}

let onUnauthorizedCallback: (() => void) | null = null;

export function setUnauthorizedHandler(fn: (() => void) | null) {
  onUnauthorizedCallback = fn;
}

export function notifyUnauthorized() {
  onUnauthorizedCallback?.();
}

export type ApiInit = RequestInit & { timeoutMs?: number };

export async function api<T>(path: string, init?: ApiInit): Promise<T> {
  const { headers: customHeaders, timeoutMs, signal, ...restInit } = init || {};
  const mergedHeaders = new Headers(customHeaders);
  const body = restInit.body;
  const isBinaryBody =
    body instanceof FormData ||
    body instanceof Blob ||
    body instanceof ArrayBuffer ||
    ArrayBuffer.isView(body) ||
    body instanceof ReadableStream ||
    body instanceof URLSearchParams;
  if (body !== undefined && body !== null && !mergedHeaders.has('Content-Type') && !isBinaryBody) {
    mergedHeaders.set('Content-Type', 'application/json');
  }
  let timeoutCtrl: AbortController | null = null;
  let timer: ReturnType<typeof setTimeout> | null = null;
  let finalSignal = signal ?? undefined;
  let onParentAbort: (() => void) | null = null;
  if (timeoutMs && timeoutMs > 0) {
    timeoutCtrl = new AbortController();
    finalSignal = timeoutCtrl.signal;
    if (signal) {
      if (signal.aborted) {
        timeoutCtrl.abort(signal.reason);
      } else {
        onParentAbort = () => timeoutCtrl?.abort(signal.reason);
        signal.addEventListener('abort', onParentAbort, { once: true });
      }
    }
    timer = setTimeout(() => timeoutCtrl?.abort(new DOMException('Request timeout', 'TimeoutError')), timeoutMs);
  }
  try {
    const res = await fetch(`/api/v1${path}`, {
      credentials: 'include',
      cache: 'no-store',
      ...restInit,
      signal: finalSignal,
      headers: mergedHeaders,
    });
    if (!res.ok) {
      if (
        res.status === 401 &&
        !path.startsWith('/auth/login') &&
        !path.startsWith('/auth/me') &&
        !path.startsWith('/auth/account')
      ) {
        onUnauthorizedCallback?.();
      }
      const err = await res.json().catch(() => ({ message: res.statusText }));
      throw new Error(err.message || res.statusText);
    }
    return await res.json();
  } finally {
    if (timer) clearTimeout(timer);
    if (signal && onParentAbort) signal.removeEventListener('abort', onParentAbort);
  }
}
