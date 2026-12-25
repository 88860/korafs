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

export async function api<T>(path: string, init?: RequestInit): Promise<T> {
  const { headers: customHeaders, ...restInit } = init || {};
  const mergedHeaders = new Headers(customHeaders);
  if (!mergedHeaders.has('Content-Type') && !(restInit.body instanceof FormData)) {
    mergedHeaders.set('Content-Type', 'application/json');
  }
  const res = await fetch(`/api/v1${path}`, {
    credentials: 'include',
    cache: 'no-store',
    ...restInit,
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
  return res.json();
}
