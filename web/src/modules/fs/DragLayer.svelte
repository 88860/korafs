<script lang="ts">
  import { portal } from '../../shared/actions/portal';
  import { appStore } from '../../shared/stores/app.svelte';
  import FileIcon from '../../shared/components/FileIcon.svelte';

  let {
    active = false,
    x = 0,
    y = 0,
    primaryName = '',
    primaryIsDir = false,
    primaryMime = '',
    count = 1,
    dropTargetName = null,
    iconPack = 'classic',
  }: {
    active?: boolean;
    x?: number;
    y?: number;
    primaryName?: string;
    primaryIsDir?: boolean;
    primaryMime?: string;
    count?: number;
    dropTargetName?: string | null;
    iconPack?: string;
  } = $props();

  const clampedPos = $derived.by(() => {
    const vw = typeof window !== 'undefined' ? window.innerWidth : 1280;
    const vh = typeof window !== 'undefined' ? window.innerHeight : 720;
    const tx = Math.max(8, Math.min(vw - 248, x + 16));
    const ty = Math.max(8, Math.min(vh - 84, y + 14));
    return { tx, ty };
  });
</script>

{#if active && primaryName && (x > 0 || y > 0)}
  <div
    use:portal
    aria-hidden="true"
    class="pointer-events-none fixed top-0 left-0 z-[95] will-change-transform select-none"
    style="transform: translate3d({clampedPos.tx}px, {clampedPos.ty}px, 0);"
  >
    <div class="relative">
      {#if count > 1}
        <div
          class="glass-float absolute inset-0 translate-x-1.5 translate-y-1.5 rounded-2xl opacity-55"
        ></div>
      {/if}
      <div
        class="glass-float relative flex max-w-[236px] items-center gap-2.5 rounded-2xl px-3 py-2 shadow-2xl {dropTargetName ? 'ring-1.5 ring-[var(--accent)]' : ''}"
      >
        <div class="flex h-7 w-7 shrink-0 items-center justify-center">
          <FileIcon isDir={primaryIsDir} name={primaryName} mime={primaryMime} pack={iconPack} size="sm" />
        </div>
        <div class="min-w-0 flex-1">
          <div class="truncate text-xs font-semibold leading-tight">{primaryName}</div>
          {#if dropTargetName}
            <div class="mt-0.5 flex items-center gap-1 truncate text-[10.5px] font-medium text-[var(--accent)]">
              <svg viewBox="0 0 24 24" class="h-3 w-3 shrink-0" fill="none" stroke="currentColor" stroke-width="2.4" stroke-linecap="round" stroke-linejoin="round">
                <path d="M5 12h14" /><path d="m13 5 7 7-7 7" />
              </svg>
              <span class="truncate">{appStore.t('fs.dragMoveTo', { name: dropTargetName })}</span>
            </div>
          {:else if count > 1}
            <div class="mt-0.5 truncate text-[10.5px] opacity-55">
              {appStore.t('fs.dragMultiSelected', { n: count })}
            </div>
          {/if}
        </div>
        {#if count > 1}
          <span
            class="flex h-5.5 min-w-5.5 shrink-0 items-center justify-center rounded-full bg-[var(--accent)] px-1.5 text-[11px] font-bold text-white tabular-nums shadow-md"
          >
            {count}
          </span>
        {/if}
      </div>
    </div>
  </div>
{/if}
