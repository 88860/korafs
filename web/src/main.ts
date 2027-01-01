import { mount } from 'svelte';
import './app.css';
import App from './App.svelte';
import { isMobileDevice } from './shared/utils/platform';
import {
  readViewportLockCache,
  resolveLockedHeight,
  viewportBucketKey,
  writeViewportLockCache,
} from './shared/utils/viewport';

function installCompatShims() {
  if (typeof (Promise as any).withResolvers !== 'function') {
    Object.defineProperty(Promise, 'withResolvers', {
      configurable: true,
      writable: true,
      value<T>() {
        let resolve!: (value: T | PromiseLike<T>) => void;
        let reject!: (reason?: unknown) => void;
        const promise = new Promise<T>((res, rej) => {
          resolve = res;
          reject = rej;
        });
        return { promise, resolve, reject };
      },
    });
  }
  if (typeof (Object as any).hasOwn !== 'function') {
    Object.defineProperty(Object, 'hasOwn', {
      configurable: true,
      writable: true,
      value(obj: object, prop: PropertyKey) {
        return Object.prototype.hasOwnProperty.call(obj, prop);
      },
    });
  }
}

installCompatShims();

// 移动端软键盘弹出或浏览器重启地址栏展开时锁定壁纸尺寸，避免缩放跳动；旋转与桌面缩放正常更新
function installMobileWallpaperLock() {
  if (typeof window === 'undefined' || !window.matchMedia) return;
  const coarseQuery = window.matchMedia('(pointer: coarse)');
  const rootEl = document.documentElement;
  const rootStyle = rootEl.style;
  const NON_TEXT_TYPES = new Set([
    'checkbox', 'radio', 'button', 'submit', 'reset', 'file', 'range', 'color', 'hidden', 'image',
  ]);
  const isEditable = (el: EventTarget | null): boolean => {
    if (!(el instanceof HTMLElement)) return false;
    if (el.isContentEditable) return true;
    if (el instanceof HTMLTextAreaElement) return !el.readOnly && !el.disabled;
    if (el instanceof HTMLInputElement) {
      return !el.readOnly && !el.disabled && !NON_TEXT_TYPES.has((el.type || 'text').toLowerCase());
    }
    return false;
  };

  const safeStorage = (() => {
    try {
      return window.localStorage;
    } catch {
      return null;
    }
  })();

  // 仅在触屏移动设备上按需挂载 CSS 100lvh 探针，桌面端零 DOM 注入与零同步布局读取
  let probe: HTMLDivElement | null = null;
  const ensureProbe = () => {
    if (probe && probe.isConnected) return probe;
    probe = document.createElement('div');
    probe.setAttribute('aria-hidden', 'true');
    probe.style.cssText =
      'position:fixed;top:0;left:0;width:100vw;height:100vh;height:100lvh;pointer-events:none;visibility:hidden;z-index:-1;';
    (document.body || rootEl).appendChild(probe);
    return probe;
  };
  let memLockCache: Record<string, number> | null = null;
  const lockStorageShim = safeStorage
    ? {
        getItem(k: string) {
          if (k === 'korafs_bg_lock_v1' && memLockCache !== null) return null;
          const raw = safeStorage.getItem(k);
          if (k === 'korafs_bg_lock_v1') {
            try { memLockCache = raw ? JSON.parse(raw) : {}; } catch { memLockCache = {}; }
          }
          return raw;
        },
        setItem(k: string, v: string) {
          if (k === 'korafs_bg_lock_v1') {
            try { memLockCache = JSON.parse(v); } catch { memLockCache = null; }
          }
          safeStorage.setItem(k, v);
        },
      }
    : null;

  const readViewport = () => {
    const vv = window.visualViewport;
    const rect = ensureProbe().getBoundingClientRect();
    const lvw = Number.isFinite(rect.width) ? rect.width : 0;
    const lvh = Number.isFinite(rect.height) ? rect.height : 0;
    const w = Math.round(window.innerWidth || lvw || rootEl.clientWidth || 0);
    const innerH = Math.round(window.innerHeight || 0);
    const rawH = Math.round(vv?.height ?? innerH);
    const clientH = Math.round(rootEl.clientHeight || 0);
    const screenW = Math.round(window.screen?.width || 0);
    const screenH = Math.round(window.screen?.height || 0);
    const screenMax = Math.max(screenW, screenH);
    const bucket = viewportBucketKey(w, screenW, screenH);
    const cachedH = memLockCache?.[bucket] ?? readViewportLockCache(lockStorageShim, bucket);
    const stableH = resolveLockedHeight({
      innerH,
      visualH: rawH,
      clientH,
      lvh,
      cachedH,
      screenMax,
    });
    return { w, rawH, lvh: Math.round(lvh), stableH, screenMax, bucket };
  };

  let lastW = 0;
  let lockedW = 0;
  let lockedH = 0;
  let lastEditableFocusAt = 0;
  let blurTimer: ReturnType<typeof setTimeout> | null = null;
  let orientTimer: ReturnType<typeof setTimeout> | null = null;
  let syncRaf = 0;

  const isValidMobileWidth = (w: number, screenMax: number) =>
    w > 0 && !(screenMax > 0 && w > screenMax + 120);

  const applyLock = (w: number, h: number, bucket: string, lvh: number) => {
    const rw = Math.round(w);
    const rh = Math.round(h);
    if (lockedW !== rw || rootStyle.getPropertyValue('--bg-lock-w') !== `${rw}px`) {
      lockedW = rw;
      rootStyle.setProperty('--bg-lock-w', `${rw}px`);
    }
    if (lockedH !== rh || rootStyle.getPropertyValue('--bg-lock-h') !== `${rh}px`) {
      lockedH = rh;
      rootStyle.setProperty('--bg-lock-h', `${rh}px`);
    }
    if (!isEditable(document.activeElement) && rh >= lvh) {
      writeViewportLockCache(lockStorageShim, bucket, rh);
    }
  };

  const setKbFlag = (open: boolean) => {
    rootEl.toggleAttribute('data-kb-open', open);
  };

  const sync = () => {
    if (!isMobileDevice()) {
      if (probe) {
        probe.remove();
        probe = null;
      }
      if (lockedW !== 0 || lockedH !== 0) {
        rootStyle.removeProperty('--bg-lock-w');
        rootStyle.removeProperty('--bg-lock-h');
        setKbFlag(false);
        lastW = 0;
        lockedW = 0;
        lockedH = 0;
      }
      return;
    }
    const { w, rawH, lvh, stableH, screenMax, bucket } = readViewport();
    if (!isValidMobileWidth(w, screenMax) || stableH <= 0) return;

    // 仅在首次初始化或布局宽度变化（横竖屏/分屏）时重置高度锁；同方向下保持单调不缩
    if (lastW === 0 || Math.abs(w - lastW) > 2) {
      lastW = w;
      setKbFlag(false);
      applyLock(w, stableH, bucket, lvh);
      return;
    }
    if (stableH > lockedH) {
      applyLock(w, stableH, bucket, lvh);
    }
    const kbOpen =
      (isEditable(document.activeElement) || Date.now() - lastEditableFocusAt < 1200) &&
      lockedH - rawH >= 100;
    setKbFlag(kbOpen);
  };

  sync();

  document.addEventListener('focusin', (e) => {
    if (isEditable(e.target)) lastEditableFocusAt = Date.now();
  }, true);

  document.addEventListener('focusout', () => {
    if (blurTimer) clearTimeout(blurTimer);
    blurTimer = setTimeout(() => {
      if (!isEditable(document.activeElement)) sync();
    }, 380);
  }, true);

  const scheduleSync = () => {
    if (syncRaf) return;
    syncRaf = requestAnimationFrame(() => {
      syncRaf = 0;
      sync();
    });
  };

  window.addEventListener('resize', scheduleSync, { passive: true });
  window.addEventListener('pageshow', scheduleSync, { passive: true });
  window.addEventListener('orientationchange', () => {
    scheduleSync();
    if (orientTimer) clearTimeout(orientTimer);
    orientTimer = setTimeout(sync, 180);
  }, { passive: true });
  document.addEventListener('visibilitychange', () => {
    if (document.visibilityState === 'visible') scheduleSync();
  });
  window.visualViewport?.addEventListener('resize', scheduleSync, { passive: true });
  coarseQuery.addEventListener?.('change', scheduleSync);
}

installMobileWallpaperLock();
mount(App, { target: document.getElementById('app')! });
