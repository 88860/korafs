<script lang="ts">
  import type { Snippet } from 'svelte';
  import { appStore } from '../stores/app.svelte';

  let { children }: { children?: Snippet<[() => void]> } = $props();
  const open = $derived(appStore.activePopover === 'topmenu');
  const isReadonly = $derived(Boolean(appStore.user?.readonly) && appStore.user?.role !== 'admin');

  const close = () => {
    if (appStore.activePopover === 'topmenu') {
      appStore.activePopover = 'none';
    }
  };

  function go(tab: 'files' | 'downloads' | 'settings') {
    if (tab === 'downloads' && isReadonly) return;
    appStore.activeTab = tab;
    appStore.activePopover = 'none';
  }
</script>

<svelte:window onclick={close} />

<div class="relative shrink-0">
  <button
    onclick={(e) => {
      e.stopPropagation();
      appStore.activePopover = open ? 'none' : 'topmenu';
    }}
    class="k-tap flex h-9 w-9 items-center justify-center rounded-full hover:bg-black/8 dark:hover:bg-white/10"
    title={appStore.t('nav.menu')}
    aria-label={appStore.t('nav.menu')}
  >
    <svg viewBox="0 0 24 24" width="20" height="20" fill="currentColor" aria-hidden="true">
      <circle cx="5.5" cy="12" r="1.7" />
      <circle cx="12" cy="12" r="1.7" />
      <circle cx="18.5" cy="12" r="1.7" />
    </svg>
  </button>

  {#if open}
    <!-- svelte-ignore a11y_no_static_element_interactions -->
    <!-- svelte-ignore a11y_click_events_have_key_events -->
    <div
      onclick={(e) => e.stopPropagation()}
      class="glass-float k-anim-menu absolute top-10 right-0 z-40 w-52 divide-y divide-black/6 overflow-hidden rounded-2xl text-[13.5px] shadow-2xl dark:divide-white/8"
    >
      {#if children}
        {@render children(close)}
      {/if}

      <div>
        {#if appStore.activeTab !== 'files'}
          <button
            onclick={() => go('files')}
            class="flex w-full items-center gap-2.5 px-4 py-2.5 text-left transition hover:bg-black/5 sm:py-2.5 dark:hover:bg-white/8"
          >
            <svg viewBox="0 0 24 24" width="16" height="16" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round" class="opacity-70"><path d="M3 7a2 2 0 0 1 2-2h4l2 2h8a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V7z"/></svg>
            <span>{appStore.t('nav.files')}</span>
          </button>
        {/if}
        {#if !isReadonly && appStore.activeTab !== 'downloads' && appStore.activeTab !== 'files'}
          <button
            onclick={() => go('downloads')}
            class="flex w-full items-center gap-2.5 border-t border-black/6 px-4 py-2.5 text-left transition hover:bg-black/5 sm:py-2.5 dark:border-white/8 dark:hover:bg-white/8"
          >
            <svg viewBox="0 0 24 24" width="16" height="16" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round" class="opacity-70"><path d="M21 15v4a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-4M7 10l5 5 5-5M12 15V3"/></svg>
            <span>{appStore.t('fs.offlineDownload')}</span>
          </button>
        {/if}
        {#if appStore.activeTab !== 'settings'}
          <button
            onclick={() => go('settings')}
            class="flex w-full items-center gap-2.5 px-4 py-2.5 text-left transition hover:bg-black/5 sm:py-2.5 dark:hover:bg-white/8"
          >
            <svg viewBox="0 0 24 24" width="16" height="16" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round" class="opacity-70"><circle cx="12" cy="12" r="3"/><path d="M19.4 15a1.65 1.65 0 0 0 .33 1.82l.06.06a2 2 0 1 1-2.83 2.83l-.06-.06a1.65 1.65 0 0 0-1.82-.33 1.65 1.65 0 0 0-1 1.51V21a2 2 0 0 1-4 0v-.09A1.65 1.65 0 0 0 9 19.4a1.65 1.65 0 0 0-1.82.33l-.06.06a2 2 0 1 1-2.83-2.83l.06-.06a1.65 1.65 0 0 0 .33-1.82 1.65 1.65 0 0 0-1.51-1H3a2 2 0 0 1 0-4h.09A1.65 1.65 0 0 0 4.6 9a1.65 1.65 0 0 0-.33-1.82l-.06-.06a2 2 0 1 1 2.83-2.83l.06.06a1.65 1.65 0 0 0 1.82.33H9a1.65 1.65 0 0 0 1-1.51V3a2 2 0 0 1 4 0v.09a1.65 1.65 0 0 0 1 1.51 1.65 1.65 0 0 0 1.82-.33l.06-.06a2 2 0 1 1 2.83 2.83l-.06.06a1.65 1.65 0 0 0-.33 1.82V9a1.65 1.65 0 0 0 1.51 1H21a2 2 0 0 1 0 4h-.09a1.65 1.65 0 0 0-1.51 1z"/></svg>
            <span>{appStore.t('nav.settings')}</span>
          </button>
        {/if}
      </div>
    </div>
  {/if}
</div>
