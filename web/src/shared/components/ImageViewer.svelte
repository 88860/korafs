<script lang="ts">
  import { onDestroy } from 'svelte';
  import { appStore } from '../stores/app.svelte';
  import { portal } from '../actions/portal';
  import { isIosTouchDevice } from '../utils/platform';
  import ActivitySpinner from './ActivitySpinner.svelte';

  const SLIDE_GAP = 24;
  const DOUBLE_TAP_ZOOM = 2.5;
  const SLIDE_EASE = 'transform 260ms cubic-bezier(0.22, 1, 0.36, 1)';

  let stageEl = $state<HTMLDivElement | null>(null);
  let trackEl = $state<HTMLDivElement | null>(null);

  let imgScale = $state(1);
  let imgTx = $state(0);
  let imgTy = $state(0);
  let zoomAnimating = $state(false);
  let zoomTimer: ReturnType<typeof setTimeout> | null = null;

  // 滑动衔接动画状态（拖拽期直接操作 GPU transform + rAF，零 Svelte 逐帧重渲染）
  let currentTrackX = 0;
  let pendingTrackX = 0;
  let dragRafId: number | null = null;
  let animatingDir = 0;
  let isSettlingTrack = false;
  let slideTimer: ReturnType<typeof setTimeout> | null = null;

  // 图片加载状态（按 URL 记录，切图后复用 DOM 零闪烁，未加载显示加载指示器）
  let loadedUrls = $state<Record<string, boolean>>({});
  let errorUrls = $state<Record<string, boolean>>({});
  let retryVersions = $state<Record<string, number>>({});

  // 交互手势状态（PC 鼠标拖拽/缩放 + 移动端单指滑动/双指捏合/双击）
  let mouseMode: 'none' | 'pan' | 'swipe' = 'none';
  let dragStartX = 0;
  let dragStartY = 0;
  let swipeOriginX = 0;
  let dragStartTs = 0;
  let lastSampleX = 0;
  let lastSampleTs = 0;
  let swipeVelocity = 0;
  let dragOriginX = 0;
  let dragOriginY = 0;
  let pinchStartDist = 0;
  let pinchStartScale = 1;
  let lastTap = { at: 0, x: 0, y: 0 };
  let touchMoved = false;
  let touchHadMulti = false;
  let suppressDblClickUntil = 0;
  let touchMode: 'none' | 'pan' | 'swipe' | 'pinch' = 'none';
  let touchAxisLocked: 'none' | 'x' | 'y' = 'none';
  let cachedStageW = 0;
  let cachedStageH = 0;
  let transformRafId: number | null = null;
  let pendingTransform: { scale?: number; tx: number; ty: number } | null = null;

  function cacheStageMetrics() {
    if (stageEl) {
      cachedStageW = stageEl.clientWidth;
      cachedStageH = stageEl.clientHeight;
    }
  }
  function cancelTransformRaf() {
    if (transformRafId !== null) {
      cancelAnimationFrame(transformRafId);
      transformRafId = null;
    }
    pendingTransform = null;
  }
  function flushPendingTransform() {
    const p = pendingTransform;
    cancelTransformRaf();
    if (!p) return;
    if (p.scale !== undefined) imgScale = p.scale;
    imgTx = p.tx;
    imgTy = p.ty;
  }
  function scheduleTransform(tx: number, ty: number, scale?: number) {
    pendingTransform = { scale, tx, ty };
    if (transformRafId !== null) return;
    transformRafId = requestAnimationFrame(() => {
      transformRafId = null;
      const p = pendingTransform;
      pendingTransform = null;
      if (!p) return;
      if (p.scale !== undefined) imgScale = p.scale;
      imgTx = p.tx;
      imgTy = p.ty;
    });
  }

  type GalleryItem = { mount: string; path: string; name: string };
  type SlideSlot = { offset: -1 | 0 | 1; url: string; item: GalleryItem };

  const active = $derived(appStore.activeImage);
  const gallery = $derived(active?.list || []);
  const currentIdx = $derived.by(() => {
    if (!active) return -1;
    if (typeof active.index === 'number' && active.index >= 0 && active.index < gallery.length) {
      return active.index;
    }
    return gallery.findIndex((x) => x.path === active.path && x.mount === active.mount);
  });
  const canPrev = $derived(gallery.length > 1 && currentIdx > 0);
  const canNext = $derived(gallery.length > 1 && currentIdx >= 0 && currentIdx < gallery.length - 1);

  const prevItem = $derived(canPrev ? gallery[currentIdx - 1] : null);
  const curItem = $derived(
    currentIdx >= 0 && gallery[currentIdx]
      ? gallery[currentIdx]
      : active
        ? { mount: active.mount, path: active.path, name: active.name }
        : null
  );
  const nextItem = $derived(canNext ? gallery[currentIdx + 1] : null);

  function rawUrl(item: { mount: string; path: string }) {
    return `/api/v1/fs/raw?mount=${encodeURIComponent(item.mount)}&path=${encodeURIComponent(item.path)}&download=0`;
  }

  // 以图片 URL 为唯一 key 维持三槽虚拟轨道：切图时下一张已解码的 <img> DOM 原位复用，不销毁重建、不重新解码
  const visibleSlides = $derived.by((): SlideSlot[] => {
    const out: SlideSlot[] = [];
    if (prevItem) out.push({ offset: -1, url: rawUrl(prevItem), item: prevItem });
    if (curItem) out.push({ offset: 0, url: rawUrl(curItem), item: curItem });
    if (nextItem) out.push({ offset: 1, url: rawUrl(nextItem), item: nextItem });
    return out;
  });

  function cancelDragRaf() {
    if (dragRafId !== null) {
      cancelAnimationFrame(dragRafId);
      dragRafId = null;
    }
  }

  function applyTrackTransformImmediate(x: number, withTransition = false) {
    cancelDragRaf();
    currentTrackX = x;
    pendingTrackX = x;
    if (!trackEl) return;
    trackEl.style.transition = withTransition ? SLIDE_EASE : 'none';
    trackEl.style.transform = `translate3d(${x}px, 0, 0)`;
  }

  function scheduleTrackDrag(x: number) {
    pendingTrackX = x;
    if (dragRafId !== null) return;
    dragRafId = requestAnimationFrame(() => {
      dragRafId = null;
      currentTrackX = pendingTrackX;
      if (trackEl) {
        trackEl.style.transition = 'none';
        trackEl.style.transform = `translate3d(${pendingTrackX}px, 0, 0)`;
      }
    });
  }

  function markLoaded(url: string) {
    if (!loadedUrls[url]) {
      loadedUrls = { ...loadedUrls, [url]: true };
    }
    if (errorUrls[url]) {
      const next = { ...errorUrls };
      delete next[url];
      errorUrls = next;
    }
  }

  function markError(url: string) {
    errorUrls = { ...errorUrls, [url]: true };
  }

  function retrySlide(url: string) {
    if (errorUrls[url]) {
      const nextErr = { ...errorUrls };
      delete nextErr[url];
      errorUrls = nextErr;
    }
    if (loadedUrls[url]) {
      const nextLoaded = { ...loadedUrls };
      delete nextLoaded[url];
      loadedUrls = nextLoaded;
    }
    retryVersions = { ...retryVersions, [url]: (retryVersions[url] || 0) + 1 };
  }

  function slideImgSrc(url: string): string {
    const rev = retryVersions[url] || 0;
    return rev > 0 ? `${url}&_r=${rev}` : url;
  }

  function checkImgComplete(node: HTMLImageElement, url: string) {
    if (node.complete && node.naturalWidth > 0) {
      markLoaded(url);
    }
  }

  function clearZoomTimer() {
    if (zoomTimer) {
      clearTimeout(zoomTimer);
      zoomTimer = null;
    }
  }

  function triggerZoomTransition() {
    clearZoomTimer();
    zoomAnimating = true;
    zoomTimer = setTimeout(() => {
      zoomAnimating = false;
      zoomTimer = null;
    }, 250);
  }

  function clampPan(tx: number, ty: number, scale: number): { x: number; y: number } {
    const w = cachedStageW || stageEl?.clientWidth || 0;
    const h = cachedStageH || stageEl?.clientHeight || 0;
    if (scale <= 1 || (!w && !h)) return { x: 0, y: 0 };
    const maxX = (w * (scale - 1)) / 2;
    const maxY = (h * (scale - 1)) / 2;
    return {
      x: Math.max(-maxX, Math.min(maxX, tx)),
      y: Math.max(-maxY, Math.min(maxY, ty)),
    };
  }

  function resetImgTransform(animated = false) {
    if (animated) triggerZoomTransition();
    else {
      clearZoomTimer();
      zoomAnimating = false;
    }
    imgScale = 1;
    imgTx = 0;
    imgTy = 0;
  }

  // 手机相册风格双击缩放：已放大时平滑还原 1x；未放大时以双击落点为中心平滑放大
  function toggleDoubleTapZoom(clientX: number, clientY: number) {
    if (imgScale > 1.05) {
      resetImgTransform(true);
      return;
    }
    const target = DOUBLE_TAP_ZOOM;
    let nextTx = 0;
    let nextTy = 0;
    if (stageEl) {
      const rect = stageEl.getBoundingClientRect();
      const cx = rect.left + rect.width / 2;
      const cy = rect.top + rect.height / 2;
      const clamped = clampPan((cx - clientX) * (target - 1), (cy - clientY) * (target - 1), target);
      nextTx = clamped.x;
      nextTy = clamped.y;
    }
    triggerZoomTransition();
    imgScale = target;
    imgTx = nextTx;
    imgTy = nextTy;
  }

  function clampScale(s: number) {
    return Math.min(6, Math.max(0.5, Number(s.toFixed(3))));
  }

  function stepImgZoom(delta: number) {
    const next = clampScale(imgScale * (delta > 0 ? 1.2 : 1 / 1.2));
    triggerZoomTransition();
    imgScale = next;
    const clamped = clampPan(imgTx, imgTy, next);
    imgTx = clamped.x;
    imgTy = clamped.y;
  }

  function stageStepWidth(): number {
    return (stageEl?.clientWidth || (typeof window !== 'undefined' ? window.innerWidth : 800)) + SLIDE_GAP;
  }

  function commitIndexDelta(delta: number) {
    const cur = appStore.activeImage;
    if (!cur?.list || cur.list.length <= 1) return;
    const idx = cur.index ?? cur.list.findIndex((x) => x.path === cur.path && x.mount === cur.mount);
    const targetIdx = idx + delta;
    if (targetIdx < 0 || targetIdx >= cur.list.length) return;
    const item = cur.list[targetIdx];
    appStore.activeImage = {
      mount: item.mount,
      path: item.path,
      name: item.name,
      list: cur.list,
      index: targetIdx,
    };
  }

  function clearSlideTimer() {
    if (slideTimer) {
      clearTimeout(slideTimer);
      slideTimer = null;
    }
  }

  function finalizeTrackSettlement() {
    if (!isSettlingTrack && animatingDir === 0) return;
    const dir = animatingDir;
    animatingDir = 0;
    isSettlingTrack = false;
    clearSlideTimer();
    applyTrackTransformImmediate(0, false);
    if (dir !== 0) {
      commitIndexDelta(dir);
      resetImgTransform();
    }
  }

  function onTrackTransitionEnd(e: TransitionEvent) {
    if (e.target !== trackEl || e.propertyName !== 'transform') return;
    finalizeTrackSettlement();
  }

  function animateToSlide(delta: number) {
    if (isSettlingTrack || animatingDir !== 0) {
      finalizeTrackSettlement();
      if (trackEl) void trackEl.offsetWidth;
    }

    if (delta < 0 && !canPrev) delta = 0;
    if (delta > 0 && !canNext) delta = 0;

    const targetX = delta === 0 ? 0 : delta > 0 ? -stageStepWidth() : stageStepWidth();
    if (Math.abs(currentTrackX - targetX) < 0.5) {
      if (delta !== 0) {
        commitIndexDelta(delta);
        resetImgTransform();
      }
      applyTrackTransformImmediate(0, false);
      return;
    }

    if (delta !== 0) resetImgTransform();
    animatingDir = delta;
    isSettlingTrack = true;
    applyTrackTransformImmediate(targetX, true);
    clearSlideTimer();
    // 兜底定时器，正常情况下由 onTrackTransitionEnd 在动画结束帧精准提交
    slideTimer = setTimeout(() => {
      slideTimer = null;
      finalizeTrackSettlement();
    }, 310);
  }

  function applyRubberBand(dx: number): number {
    if ((dx > 0 && !canPrev) || (dx < 0 && !canNext)) {
      return dx * 0.28;
    }
    return dx;
  }

  function recordVelocitySample(clientX: number) {
    const now = performance.now();
    const dt = now - lastSampleTs;
    if (dt >= 8) {
      const inst = (clientX - lastSampleX) / dt;
      swipeVelocity = swipeVelocity * 0.3 + inst * 0.7;
      lastSampleX = clientX;
      lastSampleTs = now;
    }
  }

  function onImageWheel(e: WheelEvent) {
    e.preventDefault();
    clearZoomTimer();
    zoomAnimating = false;
    const factor = e.deltaY < 0 ? 1.15 : 1 / 1.15;
    const next = clampScale(imgScale * factor);
    imgScale = next;
    const clamped = clampPan(imgTx, imgTy, next);
    imgTx = clamped.x;
    imgTy = clamped.y;
  }

  // PC 端鼠标交互：放大时拖拽平移；1x 时水平拖拽可直接衔接滑切图片
  function onStagePointerDown(e: PointerEvent) {
    if (e.pointerType === 'touch' || e.button !== 0) return;
    if ((e.target as HTMLElement | null)?.closest('button, a')) return;
    if (isSettlingTrack || animatingDir !== 0) finalizeTrackSettlement();
    clearZoomTimer();
    zoomAnimating = false;
    dragStartX = e.clientX;
    dragStartY = e.clientY;
    swipeOriginX = e.clientX;
    dragStartTs = performance.now();
    lastSampleX = e.clientX;
    lastSampleTs = dragStartTs;
    swipeVelocity = 0;
    cacheStageMetrics();
    if (imgScale > 1) {
      mouseMode = 'pan';
      dragOriginX = imgTx;
      dragOriginY = imgTy;
    } else if (gallery.length > 1) {
      mouseMode = 'swipe';
    } else {
      mouseMode = 'none';
      return;
    }
    (e.currentTarget as HTMLElement)?.setPointerCapture?.(e.pointerId);
  }

  function onStagePointerMove(e: PointerEvent) {
    if (e.pointerType === 'touch' || mouseMode === 'none') return;
    if (mouseMode === 'pan') {
      const clamped = clampPan(dragOriginX + (e.clientX - dragStartX), dragOriginY + (e.clientY - dragStartY), imgScale);
      scheduleTransform(clamped.x, clamped.y);
    } else if (mouseMode === 'swipe') {
      recordVelocitySample(e.clientX);
      const dx = e.clientX - swipeOriginX;
      scheduleTrackDrag(applyRubberBand(dx));
    }
  }

  function onStagePointerUp(e: PointerEvent) {
    if (e.pointerType === 'touch' || mouseMode === 'none') return;
    const mode = mouseMode;
    mouseMode = 'none';
    flushPendingTransform();
    try { (e.currentTarget as HTMLElement)?.releasePointerCapture?.(e.pointerId); } catch {}
    if (mode === 'swipe') {
      cancelDragRaf();
      const dx = e.clientX - swipeOriginX;
      currentTrackX = applyRubberBand(dx);
      const threshold = Math.min(120, stageStepWidth() * 0.18);
      if ((dx < -threshold || (dx < -20 && swipeVelocity < -0.32)) && canNext) {
        animateToSlide(1);
      } else if ((dx > threshold || (dx > 20 && swipeVelocity > 0.32)) && canPrev) {
        animateToSlide(-1);
      } else {
        animateToSlide(0);
      }
    }
  }

  function onStageDblClick(e: MouseEvent) {
    if (Date.now() < suppressDblClickUntil) return;
    if ((e.target as HTMLElement | null)?.closest('button, a')) return;
    toggleDoubleTapZoom(e.clientX, e.clientY);
  }

  function touchDistance(t1: Touch, t2: Touch) {
    return Math.hypot(t1.clientX - t2.clientX, t1.clientY - t2.clientY);
  }

  // 移动端触摸交互：双指捏合缩放、放大拖拽、1x 实时跟手无缝滑切、相册级双击落点缩放
  function onStageTouchStart(e: TouchEvent) {
    if ((e.target as HTMLElement | null)?.closest('button, a')) return;
    if (isSettlingTrack || animatingDir !== 0) finalizeTrackSettlement();
    clearZoomTimer();
    zoomAnimating = false;
    cacheStageMetrics();
    if (e.touches.length >= 2) {
      e.preventDefault();
      touchHadMulti = true;
      touchMoved = true;
      touchMode = 'pinch';
      applyTrackTransformImmediate(0, false);
      pinchStartDist = touchDistance(e.touches[0], e.touches[1]);
      pinchStartScale = imgScale;
    } else if (e.touches.length === 1) {
      const tx = e.touches[0].clientX;
      if (isIosTouchDevice() && e.cancelable && (tx <= 24 || tx >= window.innerWidth - 24)) {
        e.preventDefault();
      }
      touchHadMulti = false;
      touchMoved = false;
      dragStartX = e.touches[0].clientX;
      dragStartY = e.touches[0].clientY;
      swipeOriginX = dragStartX;
      dragStartTs = performance.now();
      lastSampleX = dragStartX;
      lastSampleTs = dragStartTs;
      swipeVelocity = 0;
      touchAxisLocked = 'none';
      if (imgScale > 1) {
        touchMode = 'pan';
        dragOriginX = imgTx;
        dragOriginY = imgTy;
      } else {
        touchMode = 'swipe';
      }
    }
  }

  function onStageTouchMove(e: TouchEvent) {
    if (e.touches.length >= 2 && pinchStartDist > 0) {
      e.preventDefault();
      touchHadMulti = true;
      touchMoved = true;
      touchMode = 'pinch';
      const dist = touchDistance(e.touches[0], e.touches[1]);
      const next = clampScale(pinchStartScale * (dist / pinchStartDist));
      const clamped = clampPan(imgTx, imgTy, next);
      scheduleTransform(clamped.x, clamped.y, next);
      return;
    }
    if (e.touches.length !== 1) return;
    const x = e.touches[0].clientX;
    const y = e.touches[0].clientY;
    const dx = x - dragStartX;
    const dy = y - dragStartY;
    if (Math.hypot(dx, dy) > 8) {
      touchMoved = true;
    }
    if (touchMode === 'pan' && imgScale > 1) {
      e.preventDefault();
      const clamped = clampPan(dragOriginX + dx, dragOriginY + dy, imgScale);
      scheduleTransform(clamped.x, clamped.y);
    } else if (touchMode === 'swipe' && imgScale <= 1) {
      if (touchAxisLocked === 'none' && Math.hypot(dx, dy) > 8) {
        touchAxisLocked = Math.abs(dx) >= Math.abs(dy) ? 'x' : 'y';
        if (touchAxisLocked === 'x') {
          // 锁定水平轴时重锚起点，消除首帧 8px 跳变
          swipeOriginX = x;
          lastSampleX = x;
          lastSampleTs = performance.now();
        }
      }
      if (touchAxisLocked === 'x') {
        e.preventDefault();
        recordVelocitySample(x);
        scheduleTrackDrag(applyRubberBand(x - swipeOriginX));
      }
    }
  }

  function onStageTouchEnd(e: TouchEvent) {
    if (e.touches.length < 2) pinchStartDist = 0;
    if (e.touches.length === 0) {
      flushPendingTransform();
      const now = Date.now();
      const touch = e.changedTouches[0];
      const dt = performance.now() - dragStartTs;

      // 仅在单指、无滑动、无双指捏合的干净轻触时判定双击（屏蔽随后浏览器合成 dblclick）
      if (!touchHadMulti && !touchMoved && dt < 280 && touch) {
        if (now - lastTap.at < 300 && Math.hypot(touch.clientX - lastTap.x, touch.clientY - lastTap.y) < 48) {
          lastTap = { at: 0, x: 0, y: 0 };
          suppressDblClickUntil = now + 500;
          toggleDoubleTapZoom(touch.clientX, touch.clientY);
          touchMode = 'none';
          touchAxisLocked = 'none';
          return;
        }
        lastTap = { at: now, x: touch.clientX, y: touch.clientY };
      } else {
        lastTap = { at: 0, x: 0, y: 0 };
      }

      // 捏合缩放小于 1x 时平滑回弹到 1x
      if (touchHadMulti && imgScale < 1) {
        resetImgTransform(true);
      }

      if (touchMode === 'swipe' && touchAxisLocked === 'x' && imgScale <= 1 && touch) {
        cancelDragRaf();
        const dx = touch.clientX - swipeOriginX;
        currentTrackX = applyRubberBand(dx);
        const threshold = Math.min(110, stageStepWidth() * 0.2);
        if ((dx < -threshold || (dx < -16 && swipeVelocity < -0.3)) && canNext) {
          animateToSlide(1);
        } else if ((dx > threshold || (dx > 16 && swipeVelocity > 0.3)) && canPrev) {
          animateToSlide(-1);
        } else {
          animateToSlide(0);
        }
      } else if (currentTrackX !== 0) {
        animateToSlide(0);
      }
      touchMode = 'none';
      touchAxisLocked = 'none';
      touchHadMulti = false;
      touchMoved = false;
    }
  }

  function onStageTouchCancel() {
    pinchStartDist = 0;
    flushPendingTransform();
    cancelDragRaf();
    if (touchHadMulti && imgScale < 1) {
      resetImgTransform(true);
    }
    if (currentTrackX !== 0) {
      animateToSlide(0);
    }
    touchMode = 'none';
    touchAxisLocked = 'none';
    touchHadMulti = false;
    touchMoved = false;
    lastTap = { at: 0, x: 0, y: 0 };
  }

  function onWindowKeyDown(e: KeyboardEvent) {
    if (e.defaultPrevented || !active || appStore.welcomeNoticeOpen) return;
    if (e.key === 'Escape') {
      e.preventDefault();
      appStore.activeImage = null;
    } else if (e.key === 'ArrowLeft' && canPrev) {
      e.preventDefault();
      animateToSlide(-1);
    } else if (e.key === 'ArrowRight' && canNext) {
      e.preventDefault();
      animateToSlide(1);
    } else if ((e.metaKey || e.ctrlKey) && (e.key === '+' || e.key === '=')) {
      e.preventDefault();
      const next = clampScale(Math.round((imgScale + 0.35) * 100) / 100);
      imgScale = next;
      const p = clampPan(imgTx, imgTy, next);
      imgTx = p.x;
      imgTy = p.y;
    } else if ((e.metaKey || e.ctrlKey) && e.key === '-') {
      e.preventDefault();
      const next = clampScale(Math.round((imgScale - 0.35) * 100) / 100);
      if (Math.abs(next - 1) < 0.05) resetImgTransform(true);
      else {
        imgScale = next;
        const p = clampPan(imgTx, imgTy, next);
        imgTx = p.x;
        imgTy = p.y;
      }
    } else if ((e.metaKey || e.ctrlKey) && e.key === '0') {
      e.preventDefault();
      resetImgTransform(true);
    }
  }

  $effect(() => {
    if (!active) {
      clearSlideTimer();
      clearZoomTimer();
      cancelDragRaf();
      cancelTransformRaf();
      animatingDir = 0;
      isSettlingTrack = false;
      currentTrackX = 0;
      pendingTrackX = 0;
      resetImgTransform();
      lastTap = { at: 0, x: 0, y: 0 };
      loadedUrls = {};
      errorUrls = {};
      retryVersions = {};
    }
  });

  $effect(() => {
    const el = stageEl;
    if (!el || !active) return;
    el.addEventListener('touchstart', onStageTouchStart, { passive: false });
    el.addEventListener('touchmove', onStageTouchMove, { passive: false });
    return () => {
      el.removeEventListener('touchstart', onStageTouchStart);
      el.removeEventListener('touchmove', onStageTouchMove);
    };
  });

  onDestroy(() => {
    clearSlideTimer();
    clearZoomTimer();
    cancelDragRaf();
    cancelTransformRaf();
  });
</script>

<svelte:window onkeydown={onWindowKeyDown} />

{#if active && curItem}
  <div
    use:portal
    class="k-overlay-in fixed inset-0 z-[75] flex flex-col bg-black text-white"
    role="dialog"
    aria-modal="true"
  >
    <!-- 顶部栏 -->
    <div class="flex shrink-0 items-center justify-between gap-2 px-3 pt-[env(safe-area-inset-top,0px)] sm:px-5" style="min-height: calc(3rem + env(safe-area-inset-top, 0px));">
      <button
        type="button"
        onclick={() => (appStore.activeImage = null)}
        class="k-tap flex h-9 w-9 shrink-0 items-center justify-center rounded-full hover:bg-white/10"
        title={appStore.t('common.back')}
      >
        <svg viewBox="0 0 24 24" width="20" height="20" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M19 12H5M12 19l-7-7 7-7" /></svg>
      </button>
      <div class="flex min-w-0 flex-1 items-center justify-center gap-2">
        <span class="truncate text-sm font-medium">{curItem.name}</span>
        {#if gallery.length > 1 && currentIdx >= 0}
          <span class="shrink-0 rounded-full bg-white/12 px-2 py-0.5 text-[11px] tabular-nums opacity-80">{currentIdx + 1} / {gallery.length}</span>
        {/if}
      </div>
      <div class="flex shrink-0 items-center gap-1 text-xs">
        <button
          type="button"
          onclick={() => stepImgZoom(-1)}
          class="k-tap hidden h-8 w-8 items-center justify-center rounded-full hover:bg-white/12 sm:flex"
          title="-"
        >−</button>
        <button
          type="button"
          onclick={() => resetImgTransform(true)}
          class="k-pill k-tap h-7 rounded-full bg-white/10 px-2.5 text-[11px] tabular-nums hover:bg-white/15"
          title="100%"
        >{Math.round(imgScale * 100)}%</button>
        <button
          type="button"
          onclick={() => stepImgZoom(1)}
          class="k-tap hidden h-8 w-8 items-center justify-center rounded-full hover:bg-white/12 sm:flex"
          title="+"
        >+</button>
        <a
          href={`/api/v1/fs/raw?mount=${encodeURIComponent(curItem.mount)}&path=${encodeURIComponent(curItem.path)}&download=1`}
          download={curItem.name}
          class="k-tap flex h-8 w-8 items-center justify-center rounded-full hover:bg-white/12"
          title={appStore.t('office.download')}
          aria-label={appStore.t('office.download')}
        >
          <svg viewBox="0 0 24 24" width="16" height="16" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M21 15v4a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-4M7 10l5 5 5-5M12 15V3"/></svg>
        </a>
      </div>
    </div>

    <!-- 主画布：以图片 URL 为 key 的三槽虚拟轨道（切图原位复用 GPU 纹理，零 DOM 销毁重建） -->
    <!-- svelte-ignore a11y_no_static_element_interactions -->
    <div
      bind:this={stageEl}
      class="relative min-h-0 flex-1 overflow-hidden select-none"
      style="touch-action: none;"
      onwheel={onImageWheel}
      onpointerdown={onStagePointerDown}
      onpointermove={onStagePointerMove}
      onpointerup={onStagePointerUp}
      onpointercancel={onStagePointerUp}
      ondblclick={onStageDblClick}
      ontouchend={onStageTouchEnd}
      ontouchcancel={onStageTouchCancel}
    >
      <div
        bind:this={trackEl}
        ontransitionend={onTrackTransitionEnd}
        class="relative h-full w-full"
        style="transform: translate3d(0px, 0, 0);"
      >
        {#each visibleSlides as slide (slide.url)}
          {@const isCur = slide.offset === 0}
          <div
            class="absolute inset-0 flex items-center justify-center p-3 sm:p-6"
            style="contain: layout paint; transform: translate3d({slide.offset === 0 ? '0px' : slide.offset < 0 ? `calc(-100% - ${SLIDE_GAP}px)` : `calc(100% + ${SLIDE_GAP}px)`}, 0, 0);"
          >
            {#if !loadedUrls[slide.url] && !errorUrls[slide.url]}
              <ActivitySpinner class="pointer-events-none absolute h-7 w-7 text-white/92" />
            {/if}
            {#if errorUrls[slide.url]}
              <div
                class="z-10 flex flex-col items-center gap-3 rounded-2xl bg-white/10 px-6 py-5 text-center text-white"
                onpointerdown={(e) => e.stopPropagation()}
                ontouchstart={(e) => e.stopPropagation()}
              >
                <span class="text-sm font-medium opacity-90">{appStore.t('image.loadFailed')}</span>
                <button
                  type="button"
                  onclick={(e) => { e.stopPropagation(); retrySlide(slide.url); }}
                  class="k-pill k-tap h-8 rounded-full bg-white/20 px-4 text-xs font-medium text-white hover:bg-white/30"
                >{appStore.t('common.retry')}</button>
              </div>
            {:else}
              <img
                use:checkImgComplete={slide.url}
                src={slideImgSrc(slide.url)}
                alt={slide.item.name}
                decoding="async"
                draggable="false"
                onload={() => markLoaded(slide.url)}
                onerror={() => markError(slide.url)}
                class="max-h-full max-w-full rounded-xl object-contain select-none {isCur && zoomAnimating ? 'transition-[transform,opacity] duration-[240ms] ease-[cubic-bezier(0.22,1,0.36,1)]' : 'transition-opacity duration-150'} {loadedUrls[slide.url] ? 'opacity-100' : 'opacity-0'} {isCur ? (imgScale > 1 || gallery.length > 1 ? 'cursor-grab active:cursor-grabbing' : 'cursor-zoom-in') : ''}"
                style={isCur ? `transform: translate3d(${imgTx}px, ${imgTy}px, 0) scale(${imgScale});` : undefined}
              />
            {/if}
          </div>
        {/each}
      </div>

      <!-- 左右切换悬浮按钮 -->
      {#if canPrev}
        <button
          type="button"
          onclick={(e) => { e.stopPropagation(); animateToSlide(-1); }}
          class="k-tap absolute top-1/2 z-10 flex h-10 w-10 -translate-y-1/2 items-center justify-center rounded-full bg-black/55 text-white/90 transition hover:bg-black/75"
          style="left: calc(0.75rem + env(safe-area-inset-left, 0px));"
          aria-label={appStore.t('image.prev')}
        >
          <svg viewBox="0 0 24 24" width="20" height="20" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="m15 18-6-6 6-6"/></svg>
        </button>
      {/if}
      {#if canNext}
        <button
          type="button"
          onclick={(e) => { e.stopPropagation(); animateToSlide(1); }}
          class="k-tap absolute top-1/2 z-10 flex h-10 w-10 -translate-y-1/2 items-center justify-center rounded-full bg-black/55 text-white/90 transition hover:bg-black/75"
          style="right: calc(0.75rem + env(safe-area-inset-right, 0px));"
          aria-label={appStore.t('image.next')}
        >
          <svg viewBox="0 0 24 24" width="20" height="20" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="m9 18 6-6-6-6"/></svg>
        </button>
      {/if}
    </div>
  </div>
{/if}
