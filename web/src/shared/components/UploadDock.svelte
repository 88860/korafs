<script lang="ts">
  import { appStore } from '../stores/app.svelte';
  import { uploadStore } from '../stores/uploads.svelte';
  import { backdropClose } from '../actions/backdrop';

  function fmtBytes(bytes: number): string {
    if (!bytes || bytes <= 0) return '0 B';
    const units = ['B', 'KB', 'MB', 'GB', 'TB'];
    const i = Math.min(units.length - 1, Math.floor(Math.log(bytes) / Math.log(1024)));
    return `${(bytes / 1024 ** i).toFixed(i > 1 ? 1 : 0)} ${units[i]}`;
  }

  const activeCount = $derived(
    uploadStore.jobs.filter((j) => j.status === 'uploading' || j.status === 'queued' || j.status === 'conflict' || j.status === 'paused_offline').length
  );
  const uploadingJobs = $derived(uploadStore.jobs.filter((j) => j.status === 'uploading'));
  const currentUploading = $derived(uploadingJobs[0] || uploadStore.jobs[0]);
  const totalSpeedBps = $derived(activeCount > 0 ? uploadStore.realSpeedBps : 0);
  const overallProgress = $derived(
    uploadStore.jobs.length > 0
      ? Math.round(uploadStore.jobs.reduce((sum, j) => sum + (j.status === 'done' ? 100 : j.progress || 0), 0) / uploadStore.jobs.length)
      : 0
  );
</script>

{#if uploadStore.jobs.length > 0}
  <div class="fixed right-3 bottom-4 z-[65] w-[calc(100vw-1.5rem)] max-w-sm">
    <div class="glass-float k-anim-dock overflow-hidden rounded-2xl shadow-2xl">
      <div class="flex items-center justify-between gap-2 px-3.5 py-2.5 text-xs">
        <button
          type="button"
          onclick={() => (uploadStore.expanded = !uploadStore.expanded)}
          class="flex min-w-0 flex-1 items-center gap-2 text-left"
        >
          <span class="h-2 w-2 shrink-0 rounded-full {activeCount > 0 ? 'animate-pulse bg-[var(--accent)]' : 'bg-emerald-500'}"></span>
          <span class="truncate font-medium">
            {#if uploadingJobs.length > 1 && activeCount > 0}
              {appStore.t('upload.uploading')} {uploadingJobs.length} 个文件 ({overallProgress}%)
            {:else if currentUploading && activeCount > 0}
              {appStore.t('upload.uploading')} {currentUploading.name} ({currentUploading.progress}%)
            {:else}
              {appStore.t('upload.completedAll')}
            {/if}
          </span>
          {#if totalSpeedBps > 0}
            <span class="shrink-0 text-[11px] opacity-60">{fmtBytes(totalSpeedBps)}/s</span>
          {/if}
        </button>

        <div class="flex shrink-0 items-center gap-1.5">
          {#if uploadStore.jobs.length > 1}
            <span class="rounded-full bg-black/6 px-2 py-0.5 text-[11px] dark:bg-white/10">
              {uploadStore.jobs.filter((j) => j.status === 'done').length}/{uploadStore.jobs.length}
            </span>
          {/if}
          <button
            type="button"
            onclick={() => (uploadStore.expanded = !uploadStore.expanded)}
            class="k-tap flex h-6 w-6 items-center justify-center rounded-full hover:bg-black/8 dark:hover:bg-white/10"
            title={uploadStore.expanded ? appStore.t('common.collapse') : appStore.t('common.expand')}
          >
            <svg viewBox="0 0 24 24" width="14" height="14" fill="none" stroke="currentColor" stroke-width="2" class="transition-transform {uploadStore.expanded ? 'rotate-180' : ''}"><path d="m6 9 6 6 6-6" /></svg>
          </button>
          {#if activeCount > 0}
            <button
              type="button"
              onclick={() => uploadStore.cancelAllAndPurge()}
              class="k-pill k-tap h-6 rounded-full bg-red-500/15 px-2.5 text-[11px] font-medium text-red-400 hover:bg-red-500/25"
            >{appStore.t('common.cancel')}</button>
          {:else}
            <button
              type="button"
              onclick={() => uploadStore.clearFinished()}
              class="k-tap flex h-6 w-6 items-center justify-center rounded-full opacity-60 hover:opacity-100"
              aria-label={appStore.t('common.close')}
            >✕</button>
          {/if}
        </div>
      </div>

      {#if currentUploading && !uploadStore.expanded}
        <div class="h-1 w-full bg-black/8 dark:bg-white/10">
          <div class="h-full bg-[var(--accent)] transition-all duration-200" style={`width: ${uploadingJobs.length > 1 ? overallProgress : currentUploading.progress}%`}></div>
        </div>
      {/if}

      {#if uploadStore.expanded}
        <div class="max-h-60 divide-y divide-black/6 overflow-y-auto border-t border-black/8 px-3.5 py-1.5 text-xs dark:divide-white/8 dark:border-white/10">
          {#each uploadStore.jobs as j (j.id)}
            <div class="space-y-1 py-2">
              <div class="flex items-center justify-between gap-2">
                <span class="truncate font-medium">{j.name}</span>
                <div class="flex shrink-0 items-center gap-2">
                  {#if j.status === 'paused_offline'}
                    <span class="text-[11px] text-amber-400">{appStore.t('upload.reconnecting')}</span>
                  {:else if j.status === 'error'}
                    <span class="max-w-32 truncate text-[11px] text-red-400" title={j.error}>{j.error}</span>
                  {:else}
                    <span class="text-[11px] opacity-65">{j.progress}%</span>
                  {/if}
                  {#if j.status !== 'done'}
                    <button
                      type="button"
                      onclick={() => uploadStore.cancelJob(j.id)}
                      class="k-pill k-tap h-5 rounded-full bg-red-500/15 px-2 text-[10px] text-red-400 hover:bg-red-500/25"
                    >{appStore.t('common.cancel')}</button>
                  {/if}
                </div>
              </div>
              <div class="h-1 overflow-hidden rounded-full bg-black/8 dark:bg-white/10">
                <div
                  class="h-full transition-all duration-200 {j.status === 'error' ? 'bg-red-500' : j.status === 'done' ? 'bg-emerald-500' : 'bg-[var(--accent)]'}"
                  style={`width: ${j.progress}%`}
                ></div>
              </div>
            </div>
          {/each}
        </div>
      {/if}
    </div>
  </div>
{/if}

{#if uploadStore.conflictJob}
  <div
    use:backdropClose={() => uploadStore.resolveConflict('skip')}
    class="k-anim-backdrop fixed inset-0 z-[75] flex items-center justify-center bg-black/60 p-4 backdrop-blur-sm"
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
          class="k-pill k-tap h-9 rounded-full bg-black/6 px-3 font-medium dark:bg-white/10"
        >{appStore.t('upload.skip')}</button>
        <button
          type="button"
          onclick={() => uploadStore.resolveConflict('rename')}
          class="k-pill k-tap h-9 rounded-full bg-black/10 px-3 font-medium dark:bg-white/15"
        >{appStore.t('upload.autoRename')}</button>
        <button
          type="button"
          onclick={() => uploadStore.resolveConflict('overwrite')}
          class="k-pill k-tap h-9 rounded-full bg-[var(--accent)] px-3 font-medium text-white shadow"
        >{appStore.t('upload.overwrite')}</button>
      </div>
    </div>
  </div>
{/if}
