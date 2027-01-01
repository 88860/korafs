<script module lang="ts">
  import type { Component } from 'svelte';
  let downloaderPanelPromise: Promise<Component<any>> | null = null;
  let settingsPagePromise: Promise<Component<any>> | null = null;
  let documentWorkspacePromise: Promise<Component<any>> | null = null;
  let imageViewerPromise: Promise<Component<any>> | null = null;

  const loadDownloaderPanel = () =>
    (downloaderPanelPromise ??= import('./modules/downloader/DownloaderPanel.svelte')
      .then((m) => m.default)
      .catch((e) => { downloaderPanelPromise = null; throw e; }));
  const loadSettingsPage = () =>
    (settingsPagePromise ??= import('./modules/settings/SettingsPage.svelte')
      .then((m) => m.default)
      .catch((e) => { settingsPagePromise = null; throw e; }));
  const loadDocumentWorkspace = () =>
    (documentWorkspacePromise ??= import('./modules/office/DocumentWorkspace.svelte')
      .then((m) => m.default)
      .catch((e) => { documentWorkspacePromise = null; throw e; }));
  const loadImageViewer = () =>
    (imageViewerPromise ??= import('./shared/components/ImageViewer.svelte')
      .then((m) => m.default)
      .catch((e) => { imageViewerPromise = null; throw e; }));
</script>

<script lang="ts">
  import { onDestroy, onMount } from 'svelte';
  import { api, setUnauthorizedHandler } from './shared/api/client';
  import { appStore, getEffectiveSiteIcon } from './shared/stores/app.svelte';
  import {
    isAndroidCloseWatcherSupported,
    isIosTouchDevice,
    isMobileDevice,
  } from './shared/utils/platform';
  import { uploadStore } from './shared/stores/uploads.svelte';
  import { backdropClose } from './shared/actions/backdrop';
  import { portal } from './shared/actions/portal';
  import { abortPendingThumbs, resumePendingThumbs, setThumbVisibilityGuard } from './shared/actions/thumb';
  import TaskCenter from './shared/components/TaskCenter.svelte';
  import ActivitySpinner from './shared/components/ActivitySpinner.svelte';
  import Login from './modules/auth/Login.svelte';
  import FileBrowser from './modules/fs/FileBrowser.svelte';

  let loading = $state(true);

  let routeRestored = $state(false);
  let filesEverVisited = $state(false);
  let docParams = $state<{ mount: string; path: string } | null>(null);
  let guardArmed = false;
  let exitingApp = false;
  let exitingTimer: ReturnType<typeof setTimeout> | null = null;
  let prefetchHandle: number | null = null;
  let prefetchIsIdle = false;
  let navSeq = 0;
  let lastBackAt = 0;
  let filesReturnAnim = $state(false);
  let filesReturnTimer: any = null;
  let lastVerCheckAt = 0;
  let reloadRetryNonce = $state(0);

  function maybeReloadForVersion(remoteVer: unknown): boolean {
    if (typeof window === 'undefined' || typeof remoteVer !== 'string') return false;
    const clean = remoteVer.trim();
    if (!clean || clean === __KORAFS_VERSION__) return false;
    try {
      if (sessionStorage.getItem('korafs_ver_reloaded') === clean) return false;
      sessionStorage.setItem('korafs_ver_reloaded', clean);
    } catch {}
    window.location.reload();
    return true;
  }

  function onAppVisibilityChange() {
    if (typeof document === 'undefined' || document.visibilityState !== 'visible') return;
    const now = Date.now();
    if (now - lastVerCheckAt < 30_000) return;
    lastVerCheckAt = now;
    void api<any>('/public/ui')
      .then((ui) => { maybeReloadForVersion(ui?.app_version); })
      .catch(() => {});
  }

  function onPageShow(e: PageTransitionEvent) {
    if (!e.persisted) return;
    onAppVisibilityChange();
    if (appStore.user) {
      if (!appStore.exitConfirmActive) {
        appStore.ensureCloseWatcher();
      }
      void fetch('/api/v1/auth/me', { credentials: 'include', cache: 'no-store' })
        .then((res) => {
          if (res.status === 401) {
            docParams = null;
            appStore.resetSession();
          }
        })
        .catch(() => {});
    }
  }

  function triggerFilesReturnAnim() {
    if (Date.now() < appStore.suppressNextNavAnimUntil) return;
    clearTimeout(filesReturnTimer);
    filesReturnAnim = true;
    filesReturnTimer = setTimeout(() => {
      filesReturnAnim = false;
    }, 260);
  }

  const currentDoc = $derived(appStore.activeDocument || docParams);

  function closeCurrentDoc() {
    appStore.activeDocument = null;
    docParams = null;
    if (appStore.activeTab === 'files') triggerFilesReturnAnim();
    if (typeof document !== 'undefined') {
      document.title = appStore.ui.site_title || 'KoraFS';
    }
    if (typeof window !== 'undefined' && window.location.search.includes('doc=1')) {
      try {
        window.history.replaceState(window.history.state, '', '/');
      } catch {}
    }
  }

  function armBackGuardOnGesture() {
    if (!appStore.user || exitingApp || typeof window === 'undefined') return;
    const isDeepRoute =
      appStore.activeTab !== 'files' ||
      Boolean(appStore.currentPath) ||
      Boolean(currentDoc) ||
      Boolean(appStore.activeImage) ||
      appStore.mediaPlaying;
    if (isAndroidCloseWatcherSupported()) {
      if (isDeepRoute && appStore.exitConfirmActive) {
        appStore.clearExitConfirm();
      }
      if (!appStore.exitConfirmActive) {
        appStore.ensureCloseWatcher();
      }
      return;
    }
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

  $effect(() => {
    if (typeof document !== 'undefined') {
      document.documentElement.toggleAttribute('data-media-playing', appStore.mediaPlaying);
    }
  });

  $effect(() => {
    if (appStore.user) {
      if (!appStore.exitConfirmActive) {
        appStore.ensureCloseWatcher();
      }
    } else {
      appStore.disarmCloseWatcher();
    }
  });

  let prevActiveTab = 'files';
  $effect(() => {
    const tab = appStore.activeTab;
    if (routeRestored && tab === 'files') {
      filesEverVisited = true;
    }
    if (prevActiveTab === 'files' && tab !== 'files') {
      abortPendingThumbs();
    } else if (prevActiveTab !== 'files' && tab === 'files') {
      triggerFilesReturnAnim();
      requestAnimationFrame(() => resumePendingThumbs());
    }
    if (routeRestored && appStore.user && prevActiveTab === 'files' && tab !== 'files') {
      appStore.pushNavLayer(`tab:${tab}`);
    }
    prevActiveTab = tab;
  });

  // 实时同步当前视图到 URL Hash（replaceState 不新增多余历史记录，刷新留在当前页且不破坏逐级返回）
  function syncRouteHashNow() {
    if (!routeRestored || !appStore.user || currentDoc || typeof window === 'undefined') return;
    const nextHash = appStore.buildRouteHash();
    if (window.location.hash !== nextHash) {
      try {
        window.history.replaceState(window.history.state, '', nextHash);
      } catch {}
    }
  }

  $effect(() => {
    syncRouteHashNow();
  });

  const EDGE_ZONE_PX = 24;
  type EdgeGestureState = {
    side: 'left' | 'right';
    startX: number;
    startY: number;
    lastY: number;
    startAt: number;
    target: Element | null;
    scrollEl: HTMLElement | null;
    mode: 'pending' | 'vscroll' | 'done';
  };
  let edgeGesture: EdgeGestureState | null = null;

  function findVerticalScroller(el: Element | null): HTMLElement | null {
    let cur: Element | null = el;
    while (cur && cur instanceof HTMLElement) {
      const style = window.getComputedStyle(cur);
      if (
        (style.overflowY === 'auto' || style.overflowY === 'scroll') &&
        cur.scrollHeight > cur.clientHeight + 2
      ) {
        return cur;
      }
      cur = cur.parentElement;
    }
    return null;
  }

  function hasHorizontalScroller(el: Element | null): boolean {
    let cur: Element | null = el;
    while (cur && cur instanceof HTMLElement) {
      const style = window.getComputedStyle(cur);
      if (
        (style.overflowX === 'auto' || style.overflowX === 'scroll') &&
        cur.scrollWidth > cur.clientWidth + 2
      ) {
        return true;
      }
      cur = cur.parentElement;
    }
    return false;
  }

  function triggerEdgeSwipeBack() {
    if (typeof window !== 'undefined' && (window.history.state?.kfsLayer || window.history.state?.kfsGuard)) {
      try {
        window.history.back();
        return;
      } catch {}
    }
    handleBackNavigation('popstate');
  }

  function onEdgeTouchStart(e: TouchEvent) {
    if (
      !isIosTouchDevice() ||
      !appStore.user ||
      exitingApp ||
      appStore.activeImage ||
      appStore.mediaPlaying ||
      e.touches.length !== 1 ||
      !e.cancelable
    ) {
      edgeGesture = null;
      return;
    }
    const t = e.touches[0];
    if (!t) return;
    const x = t.clientX;
    const side: 'left' | 'right' | null =
      x <= EDGE_ZONE_PX ? 'left' : x >= window.innerWidth - EDGE_ZONE_PX ? 'right' : null;
    if (!side) {
      edgeGesture = null;
      return;
    }
    const target = e.target instanceof Element ? e.target : null;
    if (
      target?.closest('input, textarea, select, [contenteditable="true"], [data-no-edge-swipe], .cinema-root') ||
      hasHorizontalScroller(target)
    ) {
      edgeGesture = null;
      return;
    }
    // 非 passive 边缘 touchstart 调用 preventDefault() 以取消 iOS Safari / WKWebView 原生翻页快照动画
    e.preventDefault();
    armBackGuardOnGesture();
    edgeGesture = {
      side,
      startX: x,
      startY: t.clientY,
      lastY: t.clientY,
      startAt: Date.now(),
      target,
      scrollEl: findVerticalScroller(target),
      mode: 'pending',
    };
  }

  function onEdgeTouchMove(e: TouchEvent) {
    const g = edgeGesture;
    if (!g || g.mode === 'done') return;
    if (e.touches.length !== 1) {
      edgeGesture = null;
      return;
    }
    const t = e.touches[0];
    if (!t) return;
    const dx = t.clientX - g.startX;
    const dy = t.clientY - g.startY;
    const stepY = t.clientY - g.lastY;
    g.lastY = t.clientY;
    if (g.mode === 'pending') {
      const inward = g.side === 'left' ? dx : -dx;
      if (inward >= 48 && Math.abs(dx) > Math.abs(dy) * 1.35) {
        g.mode = 'done';
        triggerEdgeSwipeBack();
        return;
      }
      if (Math.abs(dy) >= 12 && Math.abs(dy) > Math.abs(dx) * 1.2) {
        g.mode = 'vscroll';
      }
    }
    if (g.mode === 'vscroll' && g.scrollEl) {
      e.preventDefault();
      g.scrollEl.scrollTop -= stepY;
    }
  }

  function onEdgeTouchEnd(e: TouchEvent) {
    const g = edgeGesture;
    edgeGesture = null;
    if (!g || g.mode === 'done') return;
    const t = e.changedTouches[0];
    if (!t) return;
    const dx = t.clientX - g.startX;
    const dy = t.clientY - g.startY;
    const inward = g.side === 'left' ? dx : -dx;
    if (g.mode === 'pending' && inward >= 34 && Math.abs(dx) > Math.abs(dy) * 1.25) {
      triggerEdgeSwipeBack();
      return;
    }
    if (g.mode === 'pending' && Math.hypot(dx, dy) < 10 && Date.now() - g.startAt < 500 && g.target) {
      const clickable = g.target.closest('button, a, label, [role="button"], [tabindex]') as HTMLElement | null;
      if (clickable) {
        clickable.click();
      } else if (g.target instanceof HTMLElement) {
        g.target.click();
      } else {
        g.target.dispatchEvent(new MouseEvent('click', { bubbles: true, cancelable: true, view: window }));
      }
    }
  }

  function onEdgeTouchCancel() {
    edgeGesture = null;
  }

  function handleBackNavigation(source: 'closewatcher' | 'popstate', e?: PopStateEvent) {
    if (!appStore.user) return;
    if (source === 'popstate') {
      const uaTransition = Boolean(
        (e as (PopStateEvent & { hasUAVisualTransition?: boolean }) | undefined)?.hasUAVisualTransition
      );
      if (uaTransition) {
        appStore.suppressNextNavAnimUntil = Date.now() + 350;
      }
    }
    const rearm = () => {
      syncRouteHashNow();
      if (source === 'closewatcher') {
        appStore.ensureCloseWatcher();
      }
    };
    // 严格逐级弹出：上传冲突 -> 任务弹窗 -> 欢迎弹窗 -> 图片预览 -> 文档预览 -> 当前页面内部弹窗/播放器/多选态/各级目录 -> 返回主界面
    if (uploadStore.conflictJob) {
      uploadStore.resolveConflict('skip');
      rearm();
      return;
    }
    if (appStore.taskSheetOpen) {
      appStore.taskSheetOpen = false;
      rearm();
      return;
    }
    if (appStore.welcomeNoticeOpen) {
      appStore.dismissWelcomeNotice();
      rearm();
      return;
    }
    if (appStore.activeImage) {
      appStore.activeImage = null;
      rearm();
      return;
    }
    if (currentDoc) {
      if (appStore.backHandler?.()) {
        rearm();
        return;
      }
      closeCurrentDoc();
      rearm();
      return;
    }
    if (appStore.backHandler?.()) {
      rearm();
      return;
    }
    if (appStore.activeTab !== 'files') {
      appStore.activeTab = 'files';
      rearm();
      return;
    }

    // 已位于最主页面（files 根目录且无任何弹窗/预览器）
    if (!isMobileDevice()) {
      return;
    }

    // 安卓 CloseWatcher 分支：首次返回展示提示并保持哨兵卸载 2.2 秒，再次侧滑直接交由系统退出
    if (source === 'closewatcher') {
      appStore.openExitConfirm(appStore.t('app.exitPrompt', { title: appStore.ui.site_title || 'KoraFS' }), true);
      return;
    }

    // iOS 与旧版安卓回退分支：首次返回提示「再按一次返回退出」，2.2 秒内再次返回无条件放行退出
    const now = Date.now();
    if (now - lastBackAt < 2200) {
      appStore.clearExitConfirm();
      guardArmed = false;
      exitingApp = true;
      if (exitingTimer) clearTimeout(exitingTimer);
      exitingTimer = setTimeout(() => { exitingApp = false; exitingTimer = null; }, 1500);
      try {
        window.history.back();
      } catch {}
      return;
    }
    lastBackAt = now;
    guardArmed = false;
    appStore.openExitConfirm(appStore.t('app.exitPrompt', { title: appStore.ui.site_title || 'KoraFS' }), false);
    try {
      navSeq += 1;
      window.history.pushState({ kfsGuard: true, root: true, seq: navSeq }, '');
      guardArmed = true;
    } catch {}
  }

  function onPopState(e: PopStateEvent) {
    handleBackNavigation('popstate', e);
  }

  onMount(async () => {
    setThumbVisibilityGuard(
      () =>
        appStore.activeTab === 'files' &&
        !appStore.mediaPlaying &&
        !appStore.activeImage &&
        !appStore.activeDocument
    );
    setUnauthorizedHandler(() => {
      docParams = null;
      appStore.resetSession();
    });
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
      appStore.setCloseRequestHandler(() => handleBackNavigation('closewatcher'));
      if (isIosTouchDevice()) {
        window.addEventListener('touchstart', onEdgeTouchStart, { passive: false });
        window.addEventListener('touchmove', onEdgeTouchMove, { passive: false });
        window.addEventListener('touchend', onEdgeTouchEnd, { passive: true });
        window.addEventListener('touchcancel', onEdgeTouchCancel, { passive: true });
      }
    }

    try {
      const cachedUi = localStorage.getItem('korafs_ui');
      if (cachedUi) appStore.applyUi(JSON.parse(cachedUi));
    } catch {}

    const [remoteUi, me] = await Promise.all([
      api<any>('/public/ui').catch(() => null),
      api<any>('/auth/me').catch(() => null),
    ]);
    lastVerCheckAt = Date.now();
    if (maybeReloadForVersion(remoteUi?.app_version)) return;
    if (typeof document !== 'undefined') {
      document.addEventListener('visibilitychange', onAppVisibilityChange);
    }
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
      const schedulePrefetch = () => {
        prefetchHandle = null;
        if (!me.readonly || me.role === 'admin') void loadDownloaderPanel().catch(() => {});
        void loadSettingsPage().catch(() => {});
        void loadDocumentWorkspace().catch(() => {});
        void loadImageViewer().catch(() => {});
        void import('./modules/player/MediaPlayer.svelte').catch(() => {});
        void import('./modules/fs/ArchiveModal.svelte').catch(() => {});
      };
      if (typeof window !== 'undefined') {
        const ric = (window as { requestIdleCallback?: (cb: () => void, opts?: { timeout: number }) => number }).requestIdleCallback;
        if (typeof ric === 'function') {
          prefetchIsIdle = true;
          prefetchHandle = ric.call(window, schedulePrefetch, { timeout: 3000 });
        } else {
          prefetchIsIdle = false;
          prefetchHandle = window.setTimeout(schedulePrefetch, 1500);
        }
      }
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
    setUnauthorizedHandler(null);
    appStore.setCloseRequestHandler(null);
    appStore.clearExitConfirm();
    clearTimeout(filesReturnTimer);
    if (exitingTimer) {
      clearTimeout(exitingTimer);
      exitingTimer = null;
    }
    if (prefetchHandle !== null && typeof window !== 'undefined') {
      const cic = (window as { cancelIdleCallback?: (handle: number) => void }).cancelIdleCallback;
      if (prefetchIsIdle && typeof cic === 'function') {
        cic.call(window, prefetchHandle);
      } else {
        clearTimeout(prefetchHandle);
      }
      prefetchHandle = null;
    }
    if (typeof window !== 'undefined' && isIosTouchDevice()) {
      window.removeEventListener('touchstart', onEdgeTouchStart);
      window.removeEventListener('touchmove', onEdgeTouchMove);
      window.removeEventListener('touchend', onEdgeTouchEnd);
      window.removeEventListener('touchcancel', onEdgeTouchCancel);
    }
    if (typeof document !== 'undefined') {
      document.documentElement.removeAttribute('data-media-playing');
      document.removeEventListener('visibilitychange', onAppVisibilityChange);
    }
  });
</script>

<svelte:window
  onpopstate={onPopState}
  onpageshow={onPageShow}
  onpointerdown={armBackGuardOnGesture}
  ontouchstart={armBackGuardOnGesture}
  onkeydown={(e) => {
    armBackGuardOnGesture();
    if (e.key === 'Escape') {
      if (uploadStore.conflictJob) {
        e.preventDefault();
        uploadStore.resolveConflict('skip');
      } else if (appStore.taskSheetOpen) {
        e.preventDefault();
        appStore.taskSheetOpen = false;
      } else if (appStore.welcomeNoticeOpen) {
        e.preventDefault();
        appStore.dismissWelcomeNotice();
      } else if (appStore.activeImage) {
        e.preventDefault();
        appStore.activeImage = null;
      }
    }
  }}
/>

{#if loading}
  <div class="pointer-events-none fixed inset-0 z-10 flex items-center justify-center">
    <ActivitySpinner class="h-7 w-7 opacity-75" label={appStore.t('app.loading')} />
  </div>
{:else if !appStore.user}
  <Login />
{:else if currentDoc}
  {#key `${reloadRetryNonce}:${currentDoc.mount}:${currentDoc.path}`}
    {#await loadDocumentWorkspace()}
      <div class="pointer-events-none fixed inset-0 z-10 flex items-center justify-center">
        <ActivitySpinner class="h-7 w-7 opacity-75" label={appStore.t('app.loading')} />
      </div>
    {:then DocumentWorkspaceComp}
      <DocumentWorkspaceComp mount={currentDoc?.mount ?? ''} path={currentDoc?.path ?? ''} onClose={closeCurrentDoc} />
    {:catch}
      <div class="fixed inset-0 z-10 flex flex-col items-center justify-center gap-3 p-6 text-center text-sm">
        <p class="opacity-75">{appStore.t('common.actionFailed')}</p>
        <div class="flex items-center gap-2">
          <button type="button" onclick={() => (reloadRetryNonce += 1)} class="k-pill k-tap h-8 rounded-full bg-[var(--accent)] px-4 text-xs font-medium text-white">{appStore.t('common.retry')}</button>
          <button type="button" onclick={closeCurrentDoc} class="k-pill k-tap h-8 rounded-full bg-black/10 px-4 text-xs dark:bg-white/15">{appStore.t('common.close')}</button>
        </div>
      </div>
    {/await}
  {/key}
{:else}
  <div class="relative flex h-dvh w-full max-w-full flex-col overflow-hidden">
    <!-- Primary Workspace Content Column -->
    <div class="flex min-h-0 min-w-0 flex-1 flex-col overflow-hidden">
      <main class="flex min-h-0 w-full max-w-full flex-1 flex-col overflow-hidden">
        {#if filesEverVisited}
          <div class={appStore.activeTab === 'files' ? `flex h-full min-h-0 w-full max-w-full flex-1 flex-col overflow-hidden ${filesReturnAnim ? 'k-files-returning' : ''}` : 'hidden'}>
            <FileBrowser />
          </div>
        {/if}
        {#if appStore.activeTab === 'downloads' && !isReadonly}
          <div class="flex h-full min-h-0 w-full max-w-full flex-1 flex-col overflow-hidden">
            {#key reloadRetryNonce}
              {#await loadDownloaderPanel() then DownloaderPanelComp}
                <DownloaderPanelComp />
              {:catch}
                <div class="flex flex-1 flex-col items-center justify-center gap-3 p-6 text-sm">
                  <p class="opacity-75">{appStore.t('common.actionFailed')}</p>
                  <button type="button" onclick={() => (reloadRetryNonce += 1)} class="k-pill k-tap h-8 rounded-full bg-[var(--accent)] px-4 text-xs font-medium text-white">{appStore.t('common.retry')}</button>
                </div>
              {/await}
            {/key}
          </div>
        {:else if appStore.activeTab === 'settings'}
          <div class="flex h-full min-h-0 w-full max-w-full flex-1 flex-col overflow-hidden">
            {#key reloadRetryNonce}
              {#await loadSettingsPage() then SettingsPageComp}
                <SettingsPageComp />
              {:catch}
                <div class="flex flex-1 flex-col items-center justify-center gap-3 p-6 text-sm">
                  <p class="opacity-75">{appStore.t('common.actionFailed')}</p>
                  <button type="button" onclick={() => (reloadRetryNonce += 1)} class="k-pill k-tap h-8 rounded-full bg-[var(--accent)] px-4 text-xs font-medium text-white">{appStore.t('common.retry')}</button>
                </div>
              {/await}
            {/key}
          </div>
        {/if}
      </main>

    </div>
  </div>

  {#if appStore.activeImage}
    {#key reloadRetryNonce}
      {#await loadImageViewer() then ImageViewerComp}
        <ImageViewerComp />
      {:catch}
        <div class="fixed inset-0 z-[90] flex flex-col items-center justify-center gap-3 bg-black/70 p-6 text-sm text-white">
          <p class="opacity-85">{appStore.t('common.actionFailed')}</p>
          <button type="button" onclick={() => (appStore.activeImage = null)} class="k-pill k-tap h-8 rounded-full bg-white/15 px-4 text-xs">{appStore.t('common.close')}</button>
        </div>
      {/await}
    {/key}
  {/if}

  <!-- 登录后公共欢迎语弹窗（未登录时不显示） -->
  {#if appStore.welcomeNoticeOpen && appStore.ui.login_notice}
    <div
      use:portal
      use:backdropClose={() => appStore.dismissWelcomeNotice()}
      class="k-anim-backdrop fixed inset-0 z-[82] flex items-center justify-center bg-black/55 p-4"
    >
      <div class="glass-float k-anim-sheet w-full max-w-sm space-y-3.5 rounded-xl p-5">
        <div class="flex items-center justify-between gap-2">
          <div class="flex items-center gap-2.5">
            <img src={getEffectiveSiteIcon(appStore.ui)} alt="logo" class="h-8 w-8 object-contain" />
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
            class="k-btn-primary k-tap h-9 px-4 text-xs"
          >{appStore.t('welcome.gotIt')}</button>
        </div>
      </div>
    </div>
  {/if}

  <TaskCenter />
  {#if appStore.backPrompt}
    <div use:portal class="k-toast k-anim-rise pointer-events-none fixed bottom-[calc(1.5rem+env(safe-area-inset-bottom,0px))] left-1/2 z-[95] -translate-x-1/2">
      {appStore.backPrompt}
    </div>
  {/if}
{/if}
