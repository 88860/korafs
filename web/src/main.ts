import { mount } from 'svelte';
import './app.css';
import App from './App.svelte';

// 移动端软键盘弹出时不压缩/顶起自定义壁纸；严格区分旋转、分屏、地址栏与桌面缩放，避免误判
function installMobileWallpaperLock() {
  if (typeof window === 'undefined' || !window.matchMedia) return;
  const coarseQuery = window.matchMedia('(pointer: coarse)');
  const rootStyle = document.documentElement.style;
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

  const readViewport = () => {
    const vv = window.visualViewport;
    return {
      w: vv?.width ?? window.innerWidth,
      h: vv?.height ?? window.innerHeight,
    };
  };

  let { w: lastW, h: lockedH } = readViewport();
  let lastEditableFocusAt = 0;
  let blurTimer: ReturnType<typeof setTimeout> | null = null;
  let syncRaf = 0;

  const applyLock = (h: number) => {
    const rounded = Math.round(h);
    if (lockedH === rounded && rootStyle.getPropertyValue('--bg-lock-h') === `${rounded}px`) return;
    lockedH = rounded;
    rootStyle.setProperty('--bg-lock-h', `${rounded}px`);
  };

  const setKbFlag = (open: boolean) => {
    document.documentElement.toggleAttribute('data-kb-open', open);
  };

  const sync = () => {
    const { w, h } = readViewport();
    if (!coarseQuery.matches) {
      rootStyle.removeProperty('--bg-lock-h');
      setKbFlag(false);
      lastW = w;
      lockedH = h;
      return;
    }
    // 宽度变化代表横竖屏切换或平板分屏，立即解除旧高度锁定并同步新尺寸
    if (Math.abs(w - lastW) > 2) {
      lastW = w;
      setKbFlag(false);
      applyLock(h);
      return;
    }
    // 高度变大（地址栏收起/键盘关闭）立即跟进
    if (h >= lockedH) {
      setKbFlag(false);
      applyLock(h);
      return;
    }
    // 仅在“宽度未变 + 可编辑输入框处于聚焦态 + 高度骤降 >= 120px”三条件同时成立时判定为软键盘
    const kbOpen =
      (isEditable(document.activeElement) || Date.now() - lastEditableFocusAt < 700) &&
      lockedH - h >= 120;
    setKbFlag(kbOpen);
    if (!kbOpen) {
      applyLock(h);
    }
  };

  if (coarseQuery.matches) applyLock(lockedH);

  document.addEventListener('focusin', (e) => {
    if (isEditable(e.target)) lastEditableFocusAt = Date.now();
  }, true);

  document.addEventListener('focusout', () => {
    if (blurTimer) clearTimeout(blurTimer);
    blurTimer = setTimeout(() => {
      if (!isEditable(document.activeElement)) sync();
    }, 240);
  }, true);

  const scheduleSync = () => {
    if (syncRaf) return;
    syncRaf = requestAnimationFrame(() => {
      syncRaf = 0;
      sync();
    });
  };

  window.addEventListener('resize', scheduleSync, { passive: true });
  window.addEventListener('orientationchange', () => {
    setTimeout(() => {
      const { w, h } = readViewport();
      lastW = w;
      setKbFlag(false);
      if (coarseQuery.matches) applyLock(h);
    }, 180);
  }, { passive: true });
  window.visualViewport?.addEventListener('resize', scheduleSync, { passive: true });
}

installMobileWallpaperLock();
mount(App, { target: document.getElementById('app')! });
