export const VIEWPORT_LOCK_CACHE_KEY = 'korafs_bg_lock_v1';
const MAX_LOCK_CACHE_ENTRIES = 6;
const MIN_TOOLBAR_HEIGHT_RATIO = 0.72;
const MAX_SCREEN_OVERSHOOT_PX = 120;

export interface LockedHeightInput {
  innerH: number;
  visualH: number;
  clientH: number;
  lvh: number;
  cachedH?: number | null;
  screenMax?: number;
}

function positiveFinite(value: number | null | undefined): number {
  return typeof value === 'number' && Number.isFinite(value) && value > 0 ? value : 0;
}

export function viewportBucketKey(w: number, screenW: number, screenH: number): string {
  const rw = Math.max(0, Math.round(positiveFinite(w)));
  const sw = Math.max(0, Math.round(positiveFinite(screenW)));
  const sh = Math.max(0, Math.round(positiveFinite(screenH)));
  return `${rw}x${Math.min(sw, sh)}x${Math.max(sw, sh)}`;
}

export function resolveLockedHeight(input: LockedHeightInput): number {
  const baseH = Math.round(
    Math.max(
      positiveFinite(input.lvh),
      positiveFinite(input.innerH),
      positiveFinite(input.visualH),
      positiveFinite(input.clientH)
    )
  );
  if (baseH <= 0) return 0;
  const cached = Math.round(positiveFinite(input.cachedH));
  const screenMax = Math.round(positiveFinite(input.screenMax));
  if (
    cached > baseH &&
    baseH >= cached * MIN_TOOLBAR_HEIGHT_RATIO &&
    (!screenMax || cached <= screenMax + MAX_SCREEN_OVERSHOOT_PX)
  ) {
    return cached;
  }
  return baseH;
}

function parseCacheMap(storage: Pick<Storage, 'getItem'> | null | undefined): Record<string, number> {
  if (!storage) return {};
  try {
    const raw = storage.getItem(VIEWPORT_LOCK_CACHE_KEY);
    if (!raw) return {};
    const parsed: unknown = JSON.parse(raw);
    if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) return {};
    const out: Record<string, number> = {};
    for (const [k, v] of Object.entries(parsed as Record<string, unknown>)) {
      if (typeof v === 'number' && Number.isFinite(v) && v > 0) {
        out[k] = Math.round(v);
      }
    }
    return out;
  } catch {
    return {};
  }
}

export function readViewportLockCache(
  storage: Pick<Storage, 'getItem'> | null | undefined,
  key: string
): number | null {
  const map = parseCacheMap(storage);
  const val = map[key];
  return typeof val === 'number' && Number.isFinite(val) && val > 0 ? Math.round(val) : null;
}

export function writeViewportLockCache(
  storage: Pick<Storage, 'getItem' | 'setItem'> | null | undefined,
  key: string,
  h: number
): void {
  const rh = Math.round(positiveFinite(h));
  if (!storage || !key || rh <= 0) return;
  try {
    const map = parseCacheMap(storage);
    delete map[key];
    map[key] = rh;
    const keys = Object.keys(map);
    if (keys.length > MAX_LOCK_CACHE_ENTRIES) {
      for (const oldKey of keys.slice(0, keys.length - MAX_LOCK_CACHE_ENTRIES)) {
        delete map[oldKey];
      }
    }
    storage.setItem(VIEWPORT_LOCK_CACHE_KEY, JSON.stringify(map));
  } catch {
    // Ignore storage quota or privacy-mode errors.
  }
}
