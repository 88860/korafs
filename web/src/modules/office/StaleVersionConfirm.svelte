<script lang="ts">
  import { portal } from '../../shared/actions/portal';
  import { appStore } from '../../shared/stores/app.svelte';

  let {
    fileName,
    baseMtime = 0,
    baseSize = 0,
    remoteMtime = null,
    remoteSize = null,
    remoteDeleted = false,
    busy = false,
    onSaveCopy,
    onForceOverwrite,
    onReloadLatest,
    onCancel,
  }: {
    fileName: string;
    baseMtime?: number;
    baseSize?: number;
    remoteMtime?: number | null;
    remoteSize?: number | null;
    remoteDeleted?: boolean;
    busy?: boolean;
    onSaveCopy: () => void;
    onForceOverwrite: () => void;
    onReloadLatest: () => void;
    onCancel: () => void;
  } = $props();

  function fmtSize(bytes: number | null | undefined): string {
    if (bytes === null || bytes === undefined || bytes < 0) return '—';
    if (bytes === 0) return '0 B';
    const units = ['B', 'KB', 'MB', 'GB'];
    const i = Math.min(units.length - 1, Math.floor(Math.log(bytes) / Math.log(1024)));
    return `${(bytes / 1024 ** i).toFixed(i > 0 ? 1 : 0)} ${units[i]}`;
  }

  function fmtDateTime(sec: number | null | undefined): string {
    if (!sec || sec <= 0) return '—';
    const d = new Date(sec * 1000);
    const yyyy = d.getFullYear();
    const mm = String(d.getMonth() + 1).padStart(2, '0');
    const dd = String(d.getDate()).padStart(2, '0');
    const hh = String(d.getHours()).padStart(2, '0');
    const mi = String(d.getMinutes()).padStart(2, '0');
    const ss = String(d.getSeconds()).padStart(2, '0');
    return `${yyyy}-${mm}-${dd} ${hh}:${mi}:${ss}`;
  }
</script>

<!-- svelte-ignore a11y_click_events_have_key_events, a11y_no_static_element_interactions -->
<div
  use:portal
  class="k-anim-backdrop fixed inset-0 z-[95] flex items-center justify-center bg-black/45 p-4"
  onclick={() => { if (!busy) onCancel(); }}
>
  <div
    role="dialog"
    aria-modal="true"
    tabindex="-1"
    aria-labelledby="korafs-stale-title"
    class="glass-float k-anim-modal w-full max-w-md rounded-2xl p-5 shadow-2xl"
    onclick={(e) => e.stopPropagation()}
  >
    <div class="flex items-start gap-3">
      <div class="flex h-10 w-10 shrink-0 items-center justify-center rounded-xl bg-amber-500/15 text-amber-500">
        <svg viewBox="0 0 24 24" class="h-5 w-5" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">
          <path d="M10.29 3.86 1.82 18a2 2 0 0 0 1.71 3h16.94a2 2 0 0 0 1.71-3L13.71 3.86a2 2 0 0 0-3.42 0Z" />
          <line x1="12" y1="9" x2="12" y2="13" />
          <line x1="12" y1="17" x2="12.01" y2="17" />
        </svg>
      </div>
      <div class="min-w-0 flex-1">
        <h3 id="korafs-stale-title" class="text-sm font-semibold">
          {remoteDeleted ? appStore.t('doc.staleDeletedTitle') : appStore.t('doc.staleTitle')}
        </h3>
        <p class="mt-1 text-xs leading-relaxed opacity-70 [overflow-wrap:anywhere]">
          {remoteDeleted
            ? appStore.t('doc.staleDeletedDesc', { name: fileName })
            : appStore.t('doc.staleDesc', { name: fileName })}
        </p>
      </div>
    </div>

    <div class="mt-4 grid grid-cols-2 gap-2.5 text-xs">
      <div class="rounded-xl border border-black/8 bg-black/[0.03] p-2.5 dark:border-white/10 dark:bg-white/[0.04]">
        <div class="text-[11px] font-medium opacity-55">{appStore.t('doc.staleLocalVer')}</div>
        <div class="mt-1 font-mono text-[11px] tabular-nums">{fmtDateTime(baseMtime)}</div>
        <div class="mt-0.5 text-[11px] opacity-65 tabular-nums">{fmtSize(baseSize)}</div>
      </div>
      <div class="rounded-xl border border-amber-500/25 bg-amber-500/[0.07] p-2.5">
        <div class="text-[11px] font-medium text-amber-600 dark:text-amber-300">{appStore.t('doc.staleRemoteVer')}</div>
        {#if remoteDeleted}
          <div class="mt-1 font-medium text-red-500">{appStore.t('doc.staleRemoteDeletedTag')}</div>
        {:else}
          <div class="mt-1 font-mono text-[11px] tabular-nums">{fmtDateTime(remoteMtime)}</div>
          <div class="mt-0.5 text-[11px] opacity-75 tabular-nums">{fmtSize(remoteSize)}</div>
        {/if}
      </div>
    </div>

    <div class="mt-4 flex flex-col gap-2">
      <button
        type="button"
        disabled={busy}
        onclick={onSaveCopy}
        class="k-tap flex h-9 w-full items-center justify-center gap-1.5 rounded-xl bg-[var(--accent)] px-3 text-xs font-medium text-white shadow-sm transition hover:brightness-110 disabled:opacity-50"
      >
        <span>{appStore.t('doc.staleSaveCopy')}</span>
      </button>

      <div class="grid gap-2 {remoteDeleted ? 'grid-cols-1' : 'grid-cols-2'}">
        {#if !remoteDeleted}
          <button
            type="button"
            disabled={busy}
            onclick={onReloadLatest}
            class="k-pill k-tap flex h-9 items-center justify-center rounded-xl px-3 text-xs font-medium transition disabled:opacity-50"
          >
            {appStore.t('doc.staleReloadLatest')}
          </button>
        {/if}
        <button
          type="button"
          disabled={busy}
          onclick={onForceOverwrite}
          class="k-tap flex h-9 items-center justify-center rounded-xl border border-red-500/30 bg-red-500/12 px-3 text-xs font-medium text-red-600 transition hover:bg-red-500/20 disabled:opacity-50 dark:text-red-300"
        >
          {remoteDeleted ? appStore.t('doc.staleRecreate') : appStore.t('doc.staleForceOverwrite')}
        </button>
        {#if remoteDeleted}
          <button
            type="button"
            disabled={busy}
            onclick={onCancel}
            class="k-pill k-tap flex h-9 items-center justify-center rounded-xl px-3 text-xs font-medium transition disabled:opacity-50"
          >
            {appStore.t('common.cancel')}
          </button>
        {/if}
      </div>

      {#if !remoteDeleted}
        <button
          type="button"
          disabled={busy}
          onclick={onCancel}
          class="k-tap h-8 w-full rounded-xl text-xs opacity-60 transition hover:bg-black/5 hover:opacity-100 disabled:opacity-40 dark:hover:bg-white/8"
        >
          {appStore.t('common.cancel')}
        </button>
      {/if}
    </div>
  </div>
</div>
