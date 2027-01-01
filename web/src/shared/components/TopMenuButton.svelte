<script lang="ts">
  import { onDestroy, type Snippet } from 'svelte';
  import { appStore } from '../stores/app.svelte';
  import { portal } from '../actions/portal';

  let { children, onOpenChange }: { children?: Snippet<[() => void]>; onOpenChange?: (open: boolean) => void } = $props();
  let open = $state(false);
  let btnEl = $state<HTMLButtonElement | null>(null);
  let menuPos = $state({ top: 52, right: 12 });

  let openedTab = $state(appStore.activeTab);

  function setOpen(next: boolean) {
    if (open === next) return;
    open = next;
    if (next) {
      openedTab = appStore.activeTab;
      appStore.activePopover = 'topmenu';
    } else if (appStore.activePopover === 'topmenu') {
      appStore.activePopover = 'none';
    }
    onOpenChange?.(next);
  }

  const close = () => {
    setOpen(false);
  };

  function updatePos() {
    if (!btnEl || typeof window === 'undefined') return;
    const rect = btnEl.getBoundingClientRect();
    menuPos = {
      top: Math.round(rect.bottom + 6),
      right: Math.max(8, Math.round(window.innerWidth - rect.right)),
    };
  }

  $effect(() => {
    const tab = appStore.activeTab;
    const pop = appStore.activePopover;
    if (open && (pop !== 'topmenu' || tab !== openedTab)) {
      setOpen(false);
    }
  });

  onDestroy(() => {
    if (open && appStore.activePopover === 'topmenu') {
      appStore.activePopover = 'none';
    }
  });
</script>

<svelte:window
  onclick={close}
  onkeydown={(e) => {
    if (e.key === 'Escape' && open) {
      e.preventDefault();
      close();
    }
  }}
  onresize={() => { if (open) updatePos(); }}
/>

<div class="relative shrink-0">
  <button
    bind:this={btnEl}
    onclick={(e) => {
      e.stopPropagation();
      if (!open) {
        appStore.activePopover = 'none';
        updatePos();
      }
      setOpen(!open);
    }}
    class="k-tap flex h-8 w-8 items-center justify-center rounded-md text-[var(--text-secondary)] hover:bg-[var(--surface-hover)] hover:text-[var(--text-primary)]"
    title={appStore.t('nav.menu')}
    aria-label={appStore.t('nav.menu')}
  >
    <svg viewBox="0 0 24 24" width="20" height="20" fill="currentColor" aria-hidden="true">
      <circle cx="5.5" cy="12" r="1.7" />
      <circle cx="12" cy="12" r="1.7" />
      <circle cx="18.5" cy="12" r="1.7" />
    </svg>
  </button>

  {#if open && children}
    <!-- svelte-ignore a11y_no_static_element_interactions -->
    <!-- svelte-ignore a11y_click_events_have_key_events -->
    <div
      use:portal
      onclick={(e) => e.stopPropagation()}
      style="top: {menuPos.top}px; right: {menuPos.right}px; max-height: calc(100dvh - {menuPos.top + 12}px - env(safe-area-inset-bottom, 0px));"
      class="glass-float k-anim-menu fixed z-[65] w-48 divide-y divide-[var(--border-subtle)] overflow-y-auto rounded-lg text-[13px]"
    >
      {@render children(close)}
    </div>
  {/if}
</div>
