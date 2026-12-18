<script lang="ts">
  import { onDestroy } from 'svelte';
  import { appStore } from '../stores/app.svelte';
  import { uploadStore, type UploadJob } from '../stores/uploads.svelte';
  import { taskStore } from '../stores/tasks.svelte';
  import { backdropClose } from '../actions/backdrop';

  let desktopExpanded = $state(false);
  let centerNotice = $state<{ text: string; kind: 'ok' | 'err' } | null>(null);
  let noticeTimer: ReturnType<typeof setTimeout> | null = null;

  function showCenterNotice(text: string, kind: 'ok' | 'err' = 'ok') {
    centerNotice = { text, kind };
    if (noticeTimer) clearTimeout(noticeTimer);
    noticeTimer = setTimeout(() => {
      centerNotice = null;
    }, 2600);
  }

  function fmtBytes(bytes: number): string {
    if (!bytes || bytes <= 0) return '0 B';
    const units = ['B', 'KB', 'MB', 'GB', 'TB'];
    const i = Math.min(units.length - 1, Math.floor(Math.log(bytes) / Math.log(1024)));
    return `${(bytes / 1024 ** i).toFixed(i > 1 ? 1 : 0)} ${units[i]}`;
  }

  function jobKindLabel(kind: string): string {
    switch (kind) {
      case 'compress': return appStore.t('job.compress');
      case 'extract': return appStore.t('job.extract');
      case 'copy': return appStore.t('job.copy');
      case 'move': return appStore.t('job.move');
      case 'delete': return appStore.t('fs.delete');
      default: return appStore.t('job.task');
    }
  }

  function uploadRank(status: UploadJob['status']): number {
    if (status === 'error' || status === 'conflict' || status === 'paused_offline') return 0;
    if (status === 'uploading') return 1;
    if (status === 'queued') return 2;
    return 3;
  }

  async function handleCancelBg(taskId: string) {
    const res = await taskStore.cancel(taskId);
    if (!res.ok && res.error) {
      showCenterNotice(res.error, 'err');
    } else if (!res.alreadyFinished) {
      showCenterNotice(appStore.t('job.cancelSent'), 'ok');
    }
  }

  function clearAllFinished() {
    uploadStore.clearFinished();
    taskStore.dismissFinished();
  }

  const bgJobs = $derived(taskStore.visibleJobs);
  const upJobs = $derived(uploadStore.jobs);
  const DISPLAY_UPLOAD_LIMIT = 80;
  const visibleUpJobs = $derived.by(() => {
    const ordered = [...upJobs].sort((a, b) => uploadRank(a.status) - uploadRank(b.status));
    return ordered.length <= DISPLAY_UPLOAD_LIMIT ? ordered : ordered.slice(0, DISPLAY_UPLOAD_LIMIT);
  });
  const totalCount = $derived(bgJobs.length + upJobs.length);
  const suppressed = $derived(
    appStore.mediaPlaying || Boolean(appStore.activeImage) || Boolean(appStore.activeDocument)
  );

  const activeBgCount = $derived(bgJobs.filter((j) => j.status === 'running').length);
  const activeUpJobs = $derived(
    upJobs.filter(
      (j) =>
        j.status === 'uploading' ||
        j.status === 'queued' ||
        j.status === 'conflict' ||
        j.status === 'paused_offline'
    )
  );
  const activeUpCount = $derived(activeUpJobs.length);
  const activeCount = $derived(activeBgCount + activeUpCount);
  const doneCount = $derived(
    bgJobs.filter((j) => j.status === 'done').length +
      upJobs.filter((j) => j.status === 'done').length
  );
  const failedBgCount = $derived(
    bgJobs.filter((j) => j.status === 'failed' || j.status === 'cancelled').length
  );
  const failedUpCount = $derived(upJobs.filter((j) => j.status === 'error').length);
  const retryableUpCount = $derived(
    upJobs.filter((j) => j.status === 'error' && Boolean(j.file)).length
  );
  const totalFailedCount = $derived(failedBgCount + failedUpCount);
  const hasError = $derived(totalFailedCount > 0);
  const allActiveOffline = $derived(
    activeCount > 0 &&
      activeBgCount === 0 &&
      activeUpCount > 0 &&
      activeUpJobs.every((j) => j.status === 'paused_offline')
  );
  const totalSpeedBps = $derived(activeUpCount > 0 && !allActiveOffline ? uploadStore.realSpeedBps : 0);

  const overallProgress = $derived.by(() => {
    if (totalCount === 0) return 0;
    const validBg = activeCount > 0 ? bgJobs.filter((j) => j.status === 'running' || j.status === 'done') : bgJobs;
    const validUp = activeCount > 0 ? upJobs.filter((j) => j.status !== 'error' && j.status !== 'cancelled') : upJobs;
    const validTotal = validBg.length + validUp.length;
    if (validTotal === 0) return 0;

    let bgSum = 0;
    for (const j of validBg) {
      bgSum += j.status === 'done' ? 100 : Math.min(100, Math.max(0, j.progress || 0));
    }
    let raw = 0;
    if (validUp.length === 0) {
      raw = bgSum / validBg.length;
    } else {
      let upWeightTotal = 0;
      let upWeightLoaded = 0;
      for (const j of validUp) {
        const w = Math.max(1, j.size || 0);
        const pct = j.status === 'done' ? 100 : Math.min(100, Math.max(0, j.progress || 0));
        upWeightTotal += w;
        upWeightLoaded += w * pct;
      }
      const upPct = upWeightTotal > 0 ? upWeightLoaded / upWeightTotal : 0;
      raw = validBg.length === 0 ? upPct : (bgSum + upPct * validUp.length) / validTotal;
    }
    const rounded = Math.round(raw);
    return activeCount > 0 ? Math.min(99, rounded) : rounded;
  });

  const summaryTitle = $derived.by(() => {
    if (totalCount === 1) {
      if (bgJobs.length === 1) {
        const j = bgJobs[0];
        const msg = j.status === 'failed' ? appStore.err(j.message) : j.message;
        return msg ? `${jobKindLabel(j.kind)} · ${msg}` : jobKindLabel(j.kind);
      }
      const u = upJobs[0];
      if (u.status === 'paused_offline') return `${appStore.t('upload.reconnecting')} · ${u.name}`;
      if (activeUpCount > 0) return `${appStore.t('upload.uploading')} ${u.name}`;
      if (u.status === 'error') return `${u.name}${u.error ? ` · ${u.error}` : ''}`;
      return appStore.t('upload.uploadedFile', { name: u.name });
    }
    if (activeCount > 0) {
      if (allActiveOffline) {
        return appStore.t('upload.reconnecting');
      }
      if (bgJobs.length === 0) {
        if (activeUpCount === 1) {
          return `${appStore.t('upload.uploading')} ${activeUpJobs[0].name}`;
        }
        return `${appStore.t('upload.uploading')} ${appStore.t('upload.filesCount', { n: activeUpCount })}`;
      }
      return appStore.t('job.runningCount', { n: activeCount });
    }
    if (totalFailedCount > 0) {
      if (bgJobs.length === 0) {
        return appStore.t('upload.partialFailed', { failed: failedUpCount });
      }
      return appStore.t('job.partialFailed', { failed: totalFailedCount });
    }
    if (bgJobs.length === 0) {
      return appStore.t('upload.completedAll');
    }
    return appStore.t('job.allDone');
  });

  const ringR = 6.5;
  const ringC = 2 * Math.PI * ringR;
  const ringOffset = $derived(
    ringC * (1 - Math.min(100, Math.max(activeCount > 0 ? 6 : 100, overallProgress)) / 100)
  );

  $effect(() => {
    if (totalCount === 0) {
      desktopExpanded = false;
      appStore.taskSheetOpen = false;
    }
  });

  onDestroy(() => {
    if (noticeTimer) clearTimeout(noticeTimer);
  });
</script>

<svelte:window
  onkeydown={(e) => {
    if (e.key === 'Escape' && desktopExpanded && !uploadStore.conflictJob) {
      desktopExpanded = false;
    }
  }}
/>

{#if totalCount > 0 && !suppressed}
  <!-- Desktop: Bottom-Right Collapsible Task Center -->
  <div
    role="region"
    aria-label={appStore.t('job.centerTitle')}
    data-task-center="desktop"
    class="fixed right-4 z-[45] hidden w-[352px] max-w-[calc(100vw-2rem)] transition-[bottom] duration-200 md:block {appStore.bottomBarActive
      ? 'bottom-[5.25rem] 2xl:bottom-4'
      : 'bottom-4'}"
  >
    <div class="glass-float k-anim-rise overflow-hidden rounded-xl">
      <div class="flex items-center justify-between gap-2 px-3.5 py-2.5 text-xs">
        <button
          type="button"
          onclick={() => (desktopExpanded = !desktopExpanded)}
          class="flex min-w-0 flex-1 items-center gap-2.5 text-left"
        >
          {#if activeCount === 0 && !hasError}
            <svg viewBox="0 0 18 18" width="17" height="17" class="shrink-0 text-[var(--status-success)]" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">
              <circle cx="9" cy="9" r="7" stroke-opacity="0.25" />
              <path d="M5.8 9.2 8 11.4 12.4 7" />
            </svg>
          {:else if activeCount === 0 && hasError}
            <svg viewBox="0 0 18 18" width="17" height="17" class="shrink-0 text-[var(--status-danger)]" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">
              <circle cx="9" cy="9" r="7" stroke-opacity="0.28" />
              <path d="M9 5.6v4.2" />
              <circle cx="9" cy="12.4" r="0.65" fill="currentColor" stroke="none" />
            </svg>
          {:else}
            <svg viewBox="0 0 18 18" width="17" height="17" class="-rotate-90 shrink-0">
              <circle cx="9" cy="9" r={ringR} fill="none" stroke="currentColor" stroke-opacity="0.14" stroke-width="2.2" />
              <circle
                cx="9"
                cy="9"
                r={ringR}
                fill="none"
                stroke={allActiveOffline ? 'var(--status-warning)' : 'var(--accent)'}
                stroke-width="2.2"
                stroke-linecap="round"
                stroke-dasharray={ringC}
                stroke-dashoffset={ringOffset}
                class="transition-[stroke-dashoffset] duration-200"
              />
            </svg>
          {/if}
          <span class="truncate font-medium">{summaryTitle}</span>
          {#if totalSpeedBps > 0}
            <span class="shrink-0 tabular-nums text-[11px] opacity-60">{fmtBytes(totalSpeedBps)}/s</span>
          {/if}
        </button>

        <div class="flex shrink-0 items-center gap-1.5">
          {#if totalCount > 1}
            <span class="rounded-full bg-black/6 px-2 py-0.5 text-[10.5px] font-medium tabular-nums dark:bg-white/10">
              {doneCount}/{totalCount}
            </span>
          {/if}
          {#if activeCount > 0}
            <span class="tabular-nums text-[11px] font-medium opacity-70">{overallProgress}%</span>
          {/if}
          <button
            type="button"
            onclick={() => (desktopExpanded = !desktopExpanded)}
            class="k-tap flex h-6 w-6 items-center justify-center rounded-full hover:bg-black/8 dark:hover:bg-white/10"
            title={desktopExpanded ? appStore.t('common.collapse') : appStore.t('common.expand')}
            aria-label={desktopExpanded ? appStore.t('common.collapse') : appStore.t('common.expand')}
          >
            <svg viewBox="0 0 24 24" width="14" height="14" fill="none" stroke="currentColor" stroke-width="2" class="transition-transform duration-150 {desktopExpanded ? 'rotate-180' : ''}">
              <path d="m18 15-6-6-6 6" />
            </svg>
          </button>

          {#if activeCount === 0}
            {#if totalCount === 1 && !desktopExpanded && upJobs.length === 1 && upJobs[0].status === 'error' && upJobs[0].file}
              <button
                type="button"
                onclick={() => uploadStore.retryJob(upJobs[0].id)}
                class="k-pill k-tap h-6 rounded-full bg-[var(--accent-15)] px-2.5 text-[11px] font-medium text-[var(--accent)] hover:opacity-90"
              >{appStore.t('common.retry')}</button>
            {/if}
            <button
              type="button"
              onclick={clearAllFinished}
              class="k-tap flex h-6 w-6 items-center justify-center rounded-full opacity-60 hover:bg-black/8 hover:opacity-100 dark:hover:bg-white/10"
              aria-label={appStore.t('common.close')}
              title={appStore.t('common.close')}
            >✕</button>
          {:else if totalCount === 1 && !desktopExpanded}
            {#if bgJobs.length === 1 && bgJobs[0].cancellable !== false}
              <button
                type="button"
                disabled={taskStore.cancellingIds.has(bgJobs[0].id)}
                onclick={() => handleCancelBg(bgJobs[0].id)}
                class="k-pill k-tap h-6 rounded-full bg-[var(--status-danger-bg)] px-2.5 text-[11px] font-medium text-[var(--status-danger)] hover:opacity-90 disabled:opacity-45"
              >{appStore.t('common.cancel')}</button>
            {:else if upJobs.length === 1}
              <button
                type="button"
                onclick={() => uploadStore.cancelJob(upJobs[0].id)}
                class="k-pill k-tap h-6 rounded-full bg-[var(--status-danger-bg)] px-2.5 text-[11px] font-medium text-[var(--status-danger)] hover:opacity-90"
              >{appStore.t('common.cancel')}</button>
            {/if}
          {/if}
        </div>
      </div>

      {#if !desktopExpanded && activeCount > 0}
        <div class="h-[2.5px] w-full bg-black/8 dark:bg-white/10">
          <div
            class="h-full transition-[width] duration-200 {allActiveOffline ? 'bg-[var(--status-warning)]' : 'bg-[var(--accent)]'}"
            style={`width: ${Math.min(100, Math.max(4, overallProgress))}%`}
          ></div>
        </div>
      {/if}

      {#if desktopExpanded}
        <div class="max-h-72 divide-y divide-black/6 overflow-y-auto border-t border-black/8 px-3.5 py-1 text-xs dark:divide-white/8 dark:border-white/10">
          {#each bgJobs as job (job.id)}
            <div class="space-y-1.5 py-2">
              <div class="flex items-center justify-between gap-2">
                <div class="flex min-w-0 items-center gap-1.5">
                  <span
                    class="k-pill h-5 shrink-0 px-2 text-[10px] font-medium {job.status === 'done'
                      ? 'bg-[var(--status-success-bg)] text-[var(--status-success)]'
                      : job.status === 'failed' || job.status === 'cancelled'
                        ? 'bg-[var(--status-danger-bg)] text-[var(--status-danger)]'
                        : 'bg-[var(--accent-15)] text-[var(--accent)]'}"
                  >{jobKindLabel(job.kind)}</span>
                  {#if job.status !== 'failed'}
                    <span class="truncate font-medium opacity-90">{job.message}</span>
                  {/if}
                </div>
                <div class="flex shrink-0 items-center gap-1.5">
                  {#if job.status === 'running'}
                    <span class="tabular-nums text-[11px] opacity-65">{job.progress}%</span>
                    {#if job.cancellable !== false}
                      <button
                        type="button"
                        disabled={taskStore.cancellingIds.has(job.id)}
                        onclick={() => handleCancelBg(job.id)}
                        class="k-pill k-tap h-5 rounded-full bg-[var(--status-danger-bg)] px-2 text-[10px] font-medium text-[var(--status-danger)] hover:opacity-90 disabled:opacity-45"
                      >{appStore.t('common.cancel')}</button>
                    {/if}
                  {:else}
                    {#if job.status === 'done'}
                      <svg viewBox="0 0 18 18" width="14" height="14" class="shrink-0 text-[var(--status-success)]" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round">
                        <path d="M4.5 9.4 7.6 12.4 13.8 6.2" />
                      </svg>
                    {/if}
                    <button
                      type="button"
                      onclick={() => taskStore.dismiss(job.id)}
                      class="k-tap flex h-5 w-5 items-center justify-center rounded-full bg-black/6 text-[10px] opacity-65 hover:opacity-100 dark:bg-white/10"
                      aria-label={appStore.t('common.close')}
                    >✕</button>
                  {/if}
                </div>
              </div>
              {#if job.status === 'running'}
                <div class="h-1 w-full overflow-hidden rounded-full bg-black/8 dark:bg-white/10">
                  <div
                    class="h-full rounded-full bg-[var(--accent)] transition-[width] duration-200"
                    style={`width: ${Math.min(100, Math.max(4, job.progress || 0))}%`}
                  ></div>
                </div>
              {:else if job.status === 'failed' && job.message}
                <p class="break-words text-[11px] leading-snug text-[var(--status-danger)]">
                  {appStore.err(job.message)}
                </p>
              {/if}
            </div>
          {/each}

          {#each visibleUpJobs as j (j.id)}
            <div class="space-y-1.5 py-2">
              <div class="flex items-center justify-between gap-2">
                <div class="flex min-w-0 items-center gap-1.5">
                  <span
                    class="k-pill h-5 shrink-0 px-2 text-[10px] font-medium {j.status === 'done'
                      ? 'bg-[var(--status-success-bg)] text-[var(--status-success)]'
                      : j.status === 'error'
                        ? 'bg-[var(--status-danger-bg)] text-[var(--status-danger)]'
                        : 'bg-[var(--accent-15)] text-[var(--accent)]'}"
                  >{appStore.t('job.upload')}</span>
                  <span class="truncate font-medium opacity-90" title={j.name}>{j.name}</span>
                </div>
                <div class="flex shrink-0 items-center gap-1.5">
                  {#if j.status === 'done'}
                    {#if j.size > 0}
                      <span class="tabular-nums text-[11px] opacity-50">{fmtBytes(j.size)}</span>
                    {/if}
                    <svg viewBox="0 0 18 18" width="14" height="14" class="shrink-0 text-[var(--status-success)]" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round">
                      <path d="M4.5 9.4 7.6 12.4 13.8 6.2" />
                    </svg>
                  {:else if j.status === 'error'}
                    {#if j.file}
                      <button
                        type="button"
                        onclick={() => uploadStore.retryJob(j.id)}
                        class="k-pill k-tap h-5 rounded-full bg-[var(--accent-15)] px-2 text-[10px] font-medium text-[var(--accent)] hover:opacity-90"
                      >{appStore.t('common.retry')}</button>
                    {/if}
                    <button
                      type="button"
                      onclick={() => uploadStore.cancelJob(j.id)}
                      class="k-tap flex h-5 w-5 items-center justify-center rounded-full bg-black/6 text-[10px] opacity-65 hover:opacity-100 dark:bg-white/10"
                      aria-label={appStore.t('common.close')}
                    >✕</button>
                  {:else}
                    {#if j.status === 'paused_offline'}
                      <span class="text-[11px] text-[var(--status-warning)]">{appStore.t('upload.reconnecting')}</span>
                    {:else if j.status === 'queued'}
                      <span class="text-[11px] opacity-55">{appStore.t('upload.queued')}</span>
                    {:else}
                      <span class="tabular-nums text-[11px] opacity-65">{j.progress}%</span>
                    {/if}
                    <button
                      type="button"
                      onclick={() => uploadStore.cancelJob(j.id)}
                      class="k-pill k-tap h-5 rounded-full bg-[var(--status-danger-bg)] px-2 text-[10px] font-medium text-[var(--status-danger)] hover:opacity-90"
                    >{appStore.t('common.cancel')}</button>
                  {/if}
                </div>
              </div>
              {#if j.status === 'uploading' || j.status === 'paused_offline'}
                <div class="h-1 w-full overflow-hidden rounded-full bg-black/8 dark:bg-white/10">
                  <div
                    class="h-full rounded-full transition-[width] duration-200 {j.status === 'paused_offline' ? 'bg-[var(--status-warning)]' : 'bg-[var(--accent)]'}"
                    style={`width: ${Math.min(100, Math.max(2, j.progress || 0))}%`}
                  ></div>
                </div>
              {:else if j.status === 'error' && j.error}
                <p class="break-words text-[11px] leading-snug text-[var(--status-danger)]">
                  {j.error}
                </p>
              {/if}
            </div>
          {/each}

          {#if upJobs.length > visibleUpJobs.length}
            <div class="py-2 text-center text-[11px] opacity-55">
              {appStore.t('upload.moreHidden', { n: upJobs.length - visibleUpJobs.length })}
            </div>
          {/if}
        </div>

        {#if retryableUpCount > 1 || activeUpCount > 1}
          <div class="flex items-center justify-end gap-2 border-t border-black/8 px-3.5 py-2 text-[11px] dark:border-white/10">
            {#if retryableUpCount > 1}
              <button
                type="button"
                onclick={() => uploadStore.retryAllFailed()}
                class="k-pill k-tap h-6 rounded-full bg-[var(--accent-15)] px-2.5 font-medium text-[var(--accent)] hover:opacity-90"
              >{appStore.t('common.retryAll')}</button>
            {/if}
            {#if activeUpCount > 1}
              <button
                type="button"
                onclick={() => uploadStore.cancelAllAndPurge()}
                class="k-pill k-tap h-6 rounded-full bg-[var(--status-danger-bg)] px-2.5 font-medium text-[var(--status-danger)] hover:opacity-90"
              >{appStore.t('common.cancelAll')}</button>
            {/if}
          </div>
        {/if}
      {/if}
    </div>
  </div>

  <!-- Mobile: Theme-Aligned Floating Compact Capsule Pill -->
  {#if !appStore.taskSheetOpen}
  <div
    data-task-pill="mobile"
    class="k-kb-hide pointer-events-none fixed inset-x-3 z-[45] flex justify-end transition-[bottom] duration-200 md:hidden {appStore.bottomBarActive
      ? 'bottom-[calc(5.1rem+env(safe-area-inset-bottom,0px))]'
      : 'bottom-[calc(0.85rem+env(safe-area-inset-bottom,0px))]'}"
  >
    <div class="glass-float k-anim-rise pointer-events-auto flex h-10 max-w-full items-center rounded-full pl-2.5 text-xs {activeCount === 0 ? 'pr-1.5' : 'pr-3'}">
      <button
        type="button"
        onclick={() => {
          appStore.pushNavLayer('task-sheet');
          appStore.taskSheetOpen = true;
        }}
        class="k-tap flex min-w-0 items-center gap-2 py-1 text-left"
        aria-label={appStore.t('job.centerTitle')}
      >
        {#if activeCount === 0 && !hasError}
          <svg viewBox="0 0 18 18" width="17" height="17" class="shrink-0 text-[var(--status-success)]" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">
            <circle cx="9" cy="9" r="7" stroke-opacity="0.25" />
            <path d="M5.8 9.2 8 11.4 12.4 7" />
          </svg>
        {:else if activeCount === 0 && hasError}
          <svg viewBox="0 0 18 18" width="17" height="17" class="shrink-0 text-[var(--status-danger)]" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">
            <circle cx="9" cy="9" r="7" stroke-opacity="0.28" />
            <path d="M9 5.6v4.2" />
            <circle cx="9" cy="12.4" r="0.65" fill="currentColor" stroke="none" />
          </svg>
        {:else}
          <svg viewBox="0 0 18 18" width="17" height="17" class="-rotate-90 shrink-0">
            <circle cx="9" cy="9" r={ringR} fill="none" stroke="currentColor" stroke-opacity="0.14" stroke-width="2.2" />
            <circle
              cx="9"
              cy="9"
              r={ringR}
              fill="none"
              stroke={allActiveOffline ? 'var(--status-warning)' : 'var(--accent)'}
              stroke-width="2.2"
              stroke-linecap="round"
              stroke-dasharray={ringC}
              stroke-dashoffset={ringOffset}
              class="transition-[stroke-dashoffset] duration-200"
            />
          </svg>
        {/if}

        <span class="max-w-[48vw] truncate font-medium">{summaryTitle}</span>

        {#if activeCount > 0}
          <span class="shrink-0 tabular-nums text-[11px] font-semibold opacity-75">{overallProgress}%</span>
        {/if}

        {#if totalCount > 1}
          <span class="shrink-0 rounded-full bg-black/6 px-1.5 py-0.5 text-[10px] font-semibold tabular-nums dark:bg-white/10">
            {doneCount}/{totalCount}
          </span>
        {/if}

        {#if activeCount > 0}
          <svg viewBox="0 0 24 24" width="13" height="13" fill="none" stroke="currentColor" stroke-width="2" class="shrink-0 opacity-55">
            <path d="m18 15-6-6-6 6" />
          </svg>
        {/if}
      </button>

      {#if activeCount === 0}
        <button
          type="button"
          onclick={clearAllFinished}
          class="k-tap ml-1.5 flex h-7 w-7 shrink-0 items-center justify-center rounded-full bg-black/6 text-[11px] opacity-70 hover:opacity-100 dark:bg-white/10"
          aria-label={appStore.t('common.close')}
          title={appStore.t('common.close')}
        >✕</button>
      {/if}
    </div>
  </div>
  {/if}

  <!-- Mobile: On-Demand Bottom Sheet -->
  {#if appStore.taskSheetOpen}
    <div
      use:backdropClose={() => (appStore.taskSheetOpen = false)}
      class="k-anim-backdrop fixed inset-0 z-[72] flex items-end justify-center bg-black/55 md:hidden"
    >
      <div class="glass-float k-anim-sheet flex max-h-[72dvh] w-full flex-col overflow-hidden rounded-t-3xl pb-[env(safe-area-inset-bottom,0px)]">
        <div class="mx-auto mt-2.5 mb-1 h-1 w-9 shrink-0 rounded-full bg-black/15 dark:bg-white/20"></div>

        <div class="flex shrink-0 items-center justify-between gap-2 px-4 py-2.5">
          <div class="flex min-w-0 items-center gap-2">
            <span class="truncate text-[14px] font-semibold whitespace-nowrap">{appStore.t('job.centerTitle')}</span>
            <span class="shrink-0 rounded-full bg-black/6 px-2 py-0.5 text-[11px] font-medium tabular-nums dark:bg-white/10">
              {doneCount}/{totalCount}
            </span>
            {#if totalSpeedBps > 0}
              <span class="shrink-0 tabular-nums text-[11px] opacity-60">{fmtBytes(totalSpeedBps)}/s</span>
            {/if}
          </div>
          <div class="flex shrink-0 items-center gap-1.5">
            {#if retryableUpCount > 1}
              <button
                type="button"
                onclick={() => uploadStore.retryAllFailed()}
                class="k-pill k-tap h-7 rounded-full bg-[var(--accent-15)] px-2.5 text-[11px] font-medium text-[var(--accent)]"
              >{appStore.t('common.retryAll')}</button>
            {/if}
            {#if activeUpCount > 1}
              <button
                type="button"
                onclick={() => uploadStore.cancelAllAndPurge()}
                class="k-pill k-tap h-7 rounded-full bg-[var(--status-danger-bg)] px-2.5 text-[11px] font-medium text-[var(--status-danger)]"
              >{appStore.t('common.cancelAll')}</button>
            {/if}
            <button
              type="button"
              onclick={() => (appStore.taskSheetOpen = false)}
              class="k-tap flex h-7 w-7 items-center justify-center rounded-full bg-black/6 opacity-75 dark:bg-white/10"
              aria-label={appStore.t('common.close')}
            >
              <svg viewBox="0 0 24 24" width="14" height="14" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round"><path d="M18 6L6 18M6 6l12 12" /></svg>
            </button>
          </div>
        </div>

        <div class="min-h-0 flex-1 divide-y divide-black/6 overflow-y-auto border-t border-black/8 px-4 py-1 text-xs dark:divide-white/8 dark:border-white/10">
          {#each bgJobs as job (job.id)}
            <div class="space-y-2 py-2.5">
              <div class="flex items-center justify-between gap-2">
                <div class="flex min-w-0 items-center gap-2">
                  <span
                    class="k-pill h-5 shrink-0 px-2 text-[10px] font-medium {job.status === 'done'
                      ? 'bg-[var(--status-success-bg)] text-[var(--status-success)]'
                      : job.status === 'failed' || job.status === 'cancelled'
                        ? 'bg-[var(--status-danger-bg)] text-[var(--status-danger)]'
                        : 'bg-[var(--accent-15)] text-[var(--accent)]'}"
                  >{jobKindLabel(job.kind)}</span>
                  {#if job.status !== 'failed'}
                    <span class="truncate text-[13px] font-medium opacity-90">{job.message}</span>
                  {/if}
                </div>
                <div class="flex shrink-0 items-center gap-2">
                  {#if job.status === 'running'}
                    <span class="tabular-nums text-[11px] opacity-65">{job.progress}%</span>
                    {#if job.cancellable !== false}
                      <button
                        type="button"
                        disabled={taskStore.cancellingIds.has(job.id)}
                        onclick={() => handleCancelBg(job.id)}
                        class="k-pill k-tap h-7 rounded-full bg-[var(--status-danger-bg)] px-3 text-[11px] font-medium text-[var(--status-danger)] disabled:opacity-45"
                      >{appStore.t('common.cancel')}</button>
                    {/if}
                  {:else}
                    {#if job.status === 'done'}
                      <svg viewBox="0 0 18 18" width="15" height="15" class="shrink-0 text-[var(--status-success)]" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round">
                        <path d="M4.5 9.4 7.6 12.4 13.8 6.2" />
                      </svg>
                    {/if}
                    <button
                      type="button"
                      onclick={() => taskStore.dismiss(job.id)}
                      class="k-tap flex h-7 w-7 items-center justify-center rounded-full bg-black/6 text-[11px] opacity-70 dark:bg-white/10"
                      aria-label={appStore.t('common.close')}
                    >✕</button>
                  {/if}
                </div>
              </div>
              {#if job.status === 'running'}
                <div class="h-1.5 w-full overflow-hidden rounded-full bg-black/8 dark:bg-white/10">
                  <div
                    class="h-full rounded-full bg-[var(--accent)] transition-[width] duration-200"
                    style={`width: ${Math.min(100, Math.max(4, job.progress || 0))}%`}
                  ></div>
                </div>
              {:else if job.status === 'failed' && job.message}
                <p class="break-words text-[12px] leading-snug text-[var(--status-danger)]">
                  {appStore.err(job.message)}
                </p>
              {/if}
            </div>
          {/each}

          {#each visibleUpJobs as j (j.id)}
            <div class="space-y-2 py-2.5">
              <div class="flex items-center justify-between gap-2">
                <div class="flex min-w-0 items-center gap-2">
                  <span
                    class="k-pill h-5 shrink-0 px-2 text-[10px] font-medium {j.status === 'done'
                      ? 'bg-[var(--status-success-bg)] text-[var(--status-success)]'
                      : j.status === 'error'
                        ? 'bg-[var(--status-danger-bg)] text-[var(--status-danger)]'
                        : 'bg-[var(--accent-15)] text-[var(--accent)]'}"
                  >{appStore.t('job.upload')}</span>
                  <span class="truncate text-[13px] font-medium opacity-90">{j.name}</span>
                </div>
                <div class="flex shrink-0 items-center gap-2">
                  {#if j.status === 'done'}
                    {#if j.size > 0}
                      <span class="tabular-nums text-[11px] opacity-50">{fmtBytes(j.size)}</span>
                    {/if}
                    <svg viewBox="0 0 18 18" width="15" height="15" class="shrink-0 text-[var(--status-success)]" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round">
                      <path d="M4.5 9.4 7.6 12.4 13.8 6.2" />
                    </svg>
                  {:else if j.status === 'error'}
                    {#if j.file}
                      <button
                        type="button"
                        onclick={() => uploadStore.retryJob(j.id)}
                        class="k-pill k-tap h-7 rounded-full bg-[var(--accent-15)] px-2.5 text-[11px] font-medium text-[var(--accent)]"
                      >{appStore.t('common.retry')}</button>
                    {/if}
                    <button
                      type="button"
                      onclick={() => uploadStore.cancelJob(j.id)}
                      class="k-tap flex h-7 w-7 items-center justify-center rounded-full bg-black/6 text-[11px] opacity-70 dark:bg-white/10"
                      aria-label={appStore.t('common.close')}
                    >✕</button>
                  {:else}
                    {#if j.status === 'paused_offline'}
                      <span class="text-[11px] text-[var(--status-warning)]">{appStore.t('upload.reconnecting')}</span>
                    {:else if j.status === 'queued'}
                      <span class="text-[11px] opacity-55">{appStore.t('upload.queued')}</span>
                    {:else}
                      <span class="tabular-nums text-[11px] opacity-65">{j.progress}%</span>
                    {/if}
                    <button
                      type="button"
                      onclick={() => uploadStore.cancelJob(j.id)}
                      class="k-pill k-tap h-7 rounded-full bg-[var(--status-danger-bg)] px-3 text-[11px] font-medium text-[var(--status-danger)]"
                    >{appStore.t('common.cancel')}</button>
                  {/if}
                </div>
              </div>
              {#if j.status === 'uploading' || j.status === 'paused_offline'}
                <div class="h-1.5 w-full overflow-hidden rounded-full bg-black/8 dark:bg-white/10">
                  <div
                    class="h-full rounded-full transition-[width] duration-200 {j.status === 'paused_offline' ? 'bg-[var(--status-warning)]' : 'bg-[var(--accent)]'}"
                    style={`width: ${Math.min(100, Math.max(2, j.progress || 0))}%`}
                  ></div>
                </div>
              {:else if j.status === 'error' && j.error}
                <p class="break-words text-[12px] leading-snug text-[var(--status-danger)]">
                  {j.error}
                </p>
              {/if}
            </div>
          {/each}

          {#if upJobs.length > visibleUpJobs.length}
            <div class="py-2.5 text-center text-[11px] opacity-55">
              {appStore.t('upload.moreHidden', { n: upJobs.length - visibleUpJobs.length })}
            </div>
          {/if}
        </div>
      </div>
    </div>
  {/if}
{/if}

{#if centerNotice}
  <div
    class="k-toast k-anim-rise pointer-events-none fixed left-1/2 z-[85] -translate-x-1/2 {centerNotice.kind === 'err' ? 'k-toast-err' : 'k-toast-ok'}"
    style="top: calc(1rem + env(safe-area-inset-top, 0px));"
  >
    {centerNotice.text}
  </div>
{/if}

{#if uploadStore.conflictJob}
  <div
    use:backdropClose={() => uploadStore.resolveConflict('skip')}
    class="k-anim-backdrop fixed inset-0 z-[75] flex items-center justify-center bg-black/60 p-4"
  >
    <div class="glass-float k-anim-pop w-full max-w-sm space-y-3.5 rounded-3xl p-5 shadow-2xl">
      <div class="text-[15px] font-semibold">{appStore.t('upload.conflictTitle')}</div>
      <p class="break-all text-xs leading-relaxed opacity-75">
        {appStore.t('upload.conflictDesc', { name: uploadStore.conflictJob.name })}
      </p>
      <label class="flex cursor-pointer items-center gap-2 text-xs opacity-80">
        <input type="checkbox" bind:checked={uploadStore.applyConflictToAll} class="h-4 w-4 accent-[var(--accent)]" />
        <span>{appStore.t('upload.applyToAll')}</span>
      </label>
      <div class="grid grid-cols-3 gap-2 pt-1 text-xs">
        <button
          type="button"
          onclick={() => uploadStore.resolveConflict('skip')}
          class="k-pill k-tap h-9 min-w-0 rounded-full bg-black/6 px-2 font-medium dark:bg-white/10"
        ><span class="truncate">{appStore.t('upload.skip')}</span></button>
        <button
          type="button"
          onclick={() => uploadStore.resolveConflict('rename')}
          class="k-pill k-tap h-9 min-w-0 rounded-full bg-black/10 px-2 font-medium dark:bg-white/15"
        ><span class="truncate">{appStore.t('upload.autoRename')}</span></button>
        <button
          type="button"
          onclick={() => uploadStore.resolveConflict('overwrite')}
          class="k-pill k-tap h-9 min-w-0 rounded-full bg-[var(--accent)] px-2 font-medium text-white shadow"
        ><span class="truncate">{appStore.t('upload.overwrite')}</span></button>
      </div>
    </div>
  </div>
{/if}
