<script lang="ts">
  import { onDestroy, onMount } from 'svelte';
  import { api } from './shared/api/client';
  import { appStore, getEffectiveSiteIcon } from './shared/stores/app.svelte';
  import { uploadStore } from './shared/stores/uploads.svelte';
  import { backdropClose } from './shared/actions/backdrop';
  import { abortPendingThumbs } from './shared/actions/thumb';
  import UploadDock from './shared/components/UploadDock.svelte';
  import Login from './modules/auth/Login.svelte';
  import FileBrowser from './modules/fs/FileBrowser.svelte';
  import DownloaderPanel from './modules/downloader/DownloaderPanel.svelte';
  import SettingsPage from './modules/settings/SettingsPage.svelte';
  import DocumentWorkspace from './modules/office/DocumentWorkspace.svelte';

  let loading = $state(true);
  let routeRestored = $state(false);
  let filesEverVisited = $state(false);
  let docParams = $state<{ mount: string; path: string } | null>(null);
  let guardArmed = false;
  let navSeq = 0;
  let lastBackAt = 0;
  let promptTimer: any = null;
  let rearmTimer: any = null;

  // 图片预览跨端缩放状态（PC 滚轮 + 移动端双指捏合 + 拖拽平移 + 双击重置）
  let imgScale = $state(1);
  let imgTx = $state(0);
  let imgTy = $state(0);
  let draggingImg = false;
  let dragStartX = 0;
  let dragStartY = 0;
  let dragOriginX = 0;
  let dragOriginY = 0;
  let pinchStartDist = 0;
  let pinchStartScale = 1;
  let lastTapAt = 0;

  const currentDoc = $derived(appStore.activeDocument || docParams);

  function resetImgTransform() {
    imgScale = 1;
    imgTx = 0;
    imgTy = 0;
  }

  function clampScale(s: number) {
    return Math.min(6, Math.max(0.5, Number(s.toFixed(3))));
  }

  function stepImgZoom(delta: number) {
    const next = clampScale(imgScale * (delta > 0 ? 1.2 : 1 / 1.2));
    imgScale = next;
    if (next <= 1) {
      imgTx = 0;
      imgTy = 0;
    }
  }

  function onImageWheel(e: WheelEvent) {
    e.preventDefault();
    const factor = e.deltaY < 0 ? 1.15 : 1 / 1.15;
    const next = clampScale(imgScale * factor);
    imgScale = next;
    if (next <= 1) {
      imgTx = 0;
      imgTy = 0;
    }
  }

  function onImagePointerDown(e: PointerEvent) {
    if (e.pointerType === 'touch') return;
    if (imgScale <= 1) return;
    draggingImg = true;
    dragStartX = e.clientX;
    dragStartY = e.clientY;
    dragOriginX = imgTx;
    dragOriginY = imgTy;
    (e.currentTarget as HTMLElement)?.setPointerCapture?.(e.pointerId);
  }

  function onImagePointerMove(e: PointerEvent) {
    if (!draggingImg || e.pointerType === 'touch') return;
    imgTx = dragOriginX + (e.clientX - dragStartX);
    imgTy = dragOriginY + (e.clientY - dragStartY);
  }

  function onImagePointerUp() {
    draggingImg = false;
  }

  function touchDistance(t1: Touch, t2: Touch) {
    const dx = t1.clientX - t2.clientX;
    const dy = t1.clientY - t2.clientY;
    return Math.hypot(dx, dy);
  }

  function onImageTouchStart(e: TouchEvent) {
    if (e.touches.length === 2) {
      e.preventDefault();
      draggingImg = false;
      pinchStartDist = touchDistance(e.touches[0], e.touches[1]);
      pinchStartScale = imgScale;
    } else if (e.touches.length === 1) {
      const now = Date.now();
      if (now - lastTapAt < 280) {
        if (imgScale > 1.05) resetImgTransform();
        else imgScale = 2.2;
        lastTapAt = 0;
        return;
      }
      lastTapAt = now;
      if (imgScale > 1) {
        draggingImg = true;
        dragStartX = e.touches[0].clientX;
        dragStartY = e.touches[0].clientY;
        dragOriginX = imgTx;
        dragOriginY = imgTy;
      }
    }
  }

  function onImageTouchMove(e: TouchEvent) {
    if (e.touches.length === 2 && pinchStartDist > 0) {
      e.preventDefault();
      const dist = touchDistance(e.touches[0], e.touches[1]);
      const next = clampScale(pinchStartScale * (dist / pinchStartDist));
      imgScale = next;
      if (next <= 1) {
        imgTx = 0;
        imgTy = 0;
      }
    } else if (e.touches.length === 1 && draggingImg && imgScale > 1) {
      e.preventDefault();
      imgTx = dragOriginX + (e.touches[0].clientX - dragStartX);
      imgTy = dragOriginY + (e.touches[0].clientY - dragStartY);
    }
  }

  function onImageTouchEnd(e: TouchEvent) {
    if (e.touches.length < 2) pinchStartDist = 0;
    if (e.touches.length === 0) draggingImg = false;
  }

  $effect(() => {
    if (appStore.activeImage) {
      resetImgTransform();
    }
  });

  function closeCurrentDoc() {
    appStore.activeDocument = null;
    docParams = null;
    if (typeof document !== 'undefined') {
      document.title = appStore.ui.site_title || 'KoraFS';
    }
    if (typeof window !== 'undefined' && window.location.search.includes('doc=1')) {
      try {
        window.history.replaceState(window.history.state, '', '/');
      } catch {}
    }
  }

  /**
   * 在真实用户手势中维护充足的历史哨兵，避免 Chrome/Android History Manipulation Intervention
   * 在连续逐级返回时跳过无手势 pushState 而直接退出网盘。
   */
  function isMobileDevice(): boolean {
    if (typeof window === 'undefined') return false;
    return (
      window.matchMedia('(pointer: coarse)').matches ||
      /Android|iPhone|iPad|iPod|Mobile|HarmonyOS/i.test(navigator.userAgent)
    );
  }

  function armBackGuardOnGesture() {
    if (!appStore.user || typeof window === 'undefined') return;
    const isDeepRoute = appStore.activeTab !== 'files' || Boolean(appStore.currentPath);
    // 刷新后停留在深层目录或子页面时，首次手势补齐历史哨兵确保浏览器返回可逐级回退
    if (isDeepRoute && !window.history.state?.kfsLayer) {
      appStore.pushNavLayer('deep-guard');
      return;
    }
    // 仅在移动端最主界面压入根退出哨兵；PC 端在最主界面允许直接返回退出
    if (!isMobileDevice()) return;
    if (appStore.backPrompt) return;
    if (guardArmed && (window.history.state?.kfsGuard || window.history.state?.kfsLayer)) return;
    guardArmed = true;
    try {
      navSeq += 1;
      window.history.pushState({ kfsGuard: true, root: true, seq: navSeq }, '');
    } catch {}
  }

  let prevActiveTab = 'files';
  let suppressDepthPush = false;
  $effect(() => {
    const tab = appStore.activeTab;
    if (routeRestored && tab === 'files') {
      filesEverVisited = true;
    }
    if (prevActiveTab === 'files' && tab !== 'files') {
      abortPendingThumbs();
    }
    if (routeRestored && appStore.user && !suppressDepthPush && prevActiveTab === 'files' && tab !== 'files') {
      appStore.pushNavLayer(`tab:${tab}`);
    }
    prevActiveTab = tab;
    suppressDepthPush = false;
  });

  // 实时同步当前视图到 URL Hash（replaceState 不新增多余历史记录，刷新留在当前页且不破坏逐级返回）
  $effect(() => {
    if (!routeRestored || !appStore.user || currentDoc || typeof window === 'undefined') return;
    const nextHash = appStore.buildRouteHash();
    if (window.location.hash !== nextHash) {
      try {
        window.history.replaceState(window.history.state, '', nextHash);
      } catch {}
    }
  });

  function onPopState() {
    if (!appStore.user) return;
    suppressDepthPush = true;
    // 严格逐级弹出：欢迎弹窗 -> 图片预览 -> 文档预览 -> 当前页面内部弹窗/播放器/各级目录 -> 返回主界面
    if (appStore.welcomeNoticeOpen) {
      appStore.dismissWelcomeNotice();
      return;
    }
    if (appStore.activeImage) {
      appStore.activeImage = null;
      return;
    }
    if (currentDoc) {
      closeCurrentDoc();
      return;
    }
    if (appStore.backHandler?.()) {
      return;
    }
    if (appStore.activeTab !== 'files') {
      appStore.activeTab = 'files';
      return;
    }

    // 已位于最主页面（files 根目录且无任何弹窗/预览器）
    if (!isMobileDevice()) {
      // PC 端主页面不需要按两次返回，交由浏览器默认返回上一页
      return;
    }

    // 移动端主页面：首次返回提示「再按一次返回退出」，2.2 秒内再次返回放行退出
    const now = Date.now();
    if (now - lastBackAt < 2200) {
      appStore.backPrompt = '';
      clearTimeout(promptTimer);
      clearTimeout(rearmTimer);
      guardArmed = false;
      try {
        if (window.history.state?.kfsGuard || window.history.state?.kfsLayer) {
          window.history.back();
        }
      } catch {}
      return;
    }
    lastBackAt = now;
    guardArmed = false;
    appStore.backPrompt = appStore.t('app.exitPrompt', { title: appStore.ui.site_title || 'KoraFS' });
    clearTimeout(promptTimer);
    clearTimeout(rearmTimer);
    try {
      navSeq += 1;
      window.history.pushState({ kfsGuard: true, root: true, seq: navSeq }, '');
      guardArmed = true;
    } catch {}
    promptTimer = setTimeout(() => {
      appStore.backPrompt = '';
    }, 2200);
  }

  onMount(async () => {
    if (typeof window !== 'undefined') {
      // 主动刷新网页后清空所有页面数据缓存，切换至其他页面或目录时均重新从服务端加载
      const navEntry = performance.getEntriesByType?.('navigation')?.[0] as PerformanceNavigationTiming | undefined;
      if (navEntry?.type === 'reload') {
        appStore.clearAllPageCaches();
      }
      const qs = new URLSearchParams(window.location.search);
      if (qs.get('doc') === '1' && qs.get('mount') && qs.get('path')) {
        docParams = {
          mount: qs.get('mount')!,
          path: qs.get('path')!,
        };
      }
      appStore.restoreFromHash(window.location.hash);
      prevActiveTab = appStore.activeTab;
      filesEverVisited = appStore.activeTab === 'files';
    }

    try {
      const cachedUi = localStorage.getItem('korafs_ui');
      if (cachedUi) appStore.applyUi(JSON.parse(cachedUi));
    } catch {}

    const [remoteUi, me] = await Promise.all([
      api<any>('/public/ui').catch(() => null),
      api<any>('/auth/me').catch(() => null),
    ]);
    if (remoteUi) {
      appStore.applyUi(remoteUi, { saveCache: true });
    } else {
      appStore.applyUi({});
    }
    appStore.user = me;
    if (me) {
      if (me.readonly && me.role !== 'admin' && appStore.activeTab === 'downloads') {
        appStore.activeTab = 'files';
        prevActiveTab = 'files';
        filesEverVisited = true;
      }
      if (appStore.activeTab !== 'files' || Boolean(appStore.currentPath)) {
        appStore.pushNavLayer('restored');
      }
      uploadStore.initLifecycle();
      appStore.maybeShowWelcomeNotice(me.username);
    }
    routeRestored = true;
    loading = false;
  });

  const isReadonly = $derived(Boolean(appStore.user?.readonly) && appStore.user?.role !== 'admin');

  $effect(() => {
    if (isReadonly && appStore.activeTab === 'downloads') {
      appStore.activeTab = 'files';
    }
  });

  onDestroy(() => {
    clearTimeout(promptTimer);
    clearTimeout(rearmTimer);
  });
</script>

<svelte:window
  onpopstate={onPopState}
  onpointerdown={armBackGuardOnGesture}
  ontouchstart={armBackGuardOnGesture}
  onkeydown={armBackGuardOnGesture}
/>

{#if loading}
  <div class="flex h-dvh items-center justify-center text-sm opacity-60">{appStore.t('app.loading')}</div>
{:else if !appStore.user}
  <Login />
{:else if currentDoc}
  <DocumentWorkspace mount={currentDoc.mount} path={currentDoc.path} onClose={closeCurrentDoc} />
{:else}
  <div class="relative z-10 flex h-dvh w-full max-w-full flex-col overflow-hidden">
    <main id="korafs-main-scroll" class="flex min-h-0 w-full max-w-full flex-1 flex-col overflow-x-hidden overflow-y-auto overscroll-y-contain">
      {#if filesEverVisited}
        <div class={appStore.activeTab === 'files' ? 'flex min-h-full w-full max-w-full flex-1 flex-col overflow-x-hidden' : 'hidden'}>
          <FileBrowser />
        </div>
      {/if}
      {#if appStore.activeTab === 'downloads' && !isReadonly}
        <div class="k-anim-page flex min-h-full w-full max-w-full flex-1 flex-col overflow-x-hidden">
          <DownloaderPanel />
        </div>
      {:else if appStore.activeTab === 'settings'}
        <div class="k-anim-page flex min-h-full w-full max-w-full flex-1 flex-col overflow-x-hidden">
          <SettingsPage />
        </div>
      {/if}
    </main>
  </div>

  <!-- 图片预览器：支持 PC 鼠标滚轮缩放、拖拽平移与移动端双指捏合缩放 -->
  {#if appStore.activeImage}
    <div
      class="fixed inset-0 z-[75] flex flex-col bg-black/95 text-white backdrop-blur-md"
      role="dialog"
      aria-modal="true"
    >
      <div class="flex h-12 shrink-0 items-center justify-between gap-2 px-3 sm:px-5">
        <button
          type="button"
          onclick={() => (appStore.activeImage = null)}
          class="k-tap flex h-9 w-9 shrink-0 items-center justify-center rounded-full hover:bg-white/10"
          title={appStore.t('common.back')}
        >
          <svg viewBox="0 0 24 24" width="20" height="20" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M19 12H5M12 19l-7-7 7-7" /></svg>
        </button>
        <span class="min-w-0 flex-1 truncate text-center text-sm font-medium">{appStore.activeImage.name}</span>
        <div class="flex shrink-0 items-center gap-1 text-xs">
          <button
            type="button"
            onclick={() => stepImgZoom(-1)}
            class="k-tap flex h-8 w-8 items-center justify-center rounded-full hover:bg-white/12"
            title="-"
          >−</button>
          <button
            type="button"
            onclick={resetImgTransform}
            class="k-pill k-tap h-7 rounded-full bg-white/10 px-2.5 text-[11px] tabular-nums hover:bg-white/15"
            title="100%"
          >{Math.round(imgScale * 100)}%</button>
          <button
            type="button"
            onclick={() => stepImgZoom(1)}
            class="k-tap flex h-8 w-8 items-center justify-center rounded-full hover:bg-white/12"
            title="+"
          >+</button>
        </div>
      </div>
      <!-- svelte-ignore a11y_no_static_element_interactions -->
      <div
        class="flex min-h-0 flex-1 items-center justify-center overflow-hidden p-3 sm:p-6"
        style="touch-action: none;"
        onwheel={onImageWheel}
        onpointerdown={onImagePointerDown}
        onpointermove={onImagePointerMove}
        onpointerup={onImagePointerUp}
        onpointercancel={onImagePointerUp}
        ontouchstart={onImageTouchStart}
        ontouchmove={onImageTouchMove}
        ontouchend={onImageTouchEnd}
        ondblclick={() => (imgScale > 1.05 ? resetImgTransform() : (imgScale = 2.2))}
      >
        <img
          src={`/api/v1/fs/raw?mount=${encodeURIComponent(appStore.activeImage.mount)}&path=${encodeURIComponent(appStore.activeImage.path)}&download=0`}
          alt={appStore.activeImage.name}
          draggable="false"
          class="max-h-full max-w-full rounded-xl object-contain select-none transition-transform duration-75 will-change-transform {imgScale > 1 ? 'cursor-grab active:cursor-grabbing' : 'cursor-zoom-in'}"
          style="transform: translate3d({imgTx}px, {imgTy}px, 0) scale({imgScale});"
        />
      </div>
    </div>
  {/if}

  <!-- 登录后公共欢迎语弹窗（未登录时不显示） -->
  {#if appStore.welcomeNoticeOpen && appStore.ui.login_notice}
    <div
      use:backdropClose={() => appStore.dismissWelcomeNotice()}
      class="k-anim-backdrop fixed inset-0 z-[82] flex items-center justify-center bg-black/55 p-4 backdrop-blur-sm"
    >
      <div class="glass-float k-anim-sheet w-full max-w-sm space-y-3.5 rounded-3xl p-5 shadow-2xl">
        <div class="flex items-center justify-between gap-2">
          <div class="flex items-center gap-2.5">
            <img src={getEffectiveSiteIcon(appStore.ui)} alt="logo" class="h-8 w-8 rounded-xl object-cover shadow-xs" />
            <h3 class="text-[15px] font-semibold">{appStore.t('welcome.title')}</h3>
          </div>
          <button
            type="button"
            onclick={() => appStore.dismissWelcomeNotice()}
            class="k-tap flex h-7 w-7 items-center justify-center rounded-full bg-black/6 hover:bg-black/10 dark:bg-white/10 dark:hover:bg-white/15"
            aria-label={appStore.t('common.close')}
          >
            <svg viewBox="0 0 24 24" width="14" height="14" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round"><path d="M18 6L6 18M6 6l12 12" /></svg>
          </button>
        </div>
        <p class="whitespace-pre-wrap text-[13px] leading-relaxed opacity-85">{appStore.ui.login_notice}</p>
        <div class="flex justify-end pt-1">
          <button
            type="button"
            onclick={() => appStore.dismissWelcomeNotice()}
            class="k-pill k-tap h-9 rounded-full bg-[var(--accent)] px-5 text-xs font-medium text-white shadow hover:brightness-110"
          >{appStore.t('welcome.gotIt')}</button>
        </div>
      </div>
    </div>
  {/if}

  <UploadDock />
  {#if appStore.backPrompt}
    <div class="k-toast k-anim-dock pointer-events-none fixed bottom-6 left-1/2 z-[85] -translate-x-1/2">
      {appStore.backPrompt}
    </div>
  {/if}
{/if}
