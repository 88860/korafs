<script lang="ts">
  import { appStore } from '../stores/app.svelte';
  interface Props {
    role?: string;
    size?: 'xs' | 'sm' | 'md' | 'lg';
  }

  let { role = 'user', size = 'md' }: Props = $props();

  const isAdmin = $derived((role || '').toLowerCase() === 'admin');
  const boxClass = $derived(
    size === 'lg'
      ? 'h-12 w-12 rounded-full'
      : size === 'xs'
        ? 'h-6 w-6 rounded-full'
        : size === 'sm'
          ? 'h-7 w-7 rounded-full'
          : 'h-9 w-9 rounded-full'
  );
  const iconSize = $derived(size === 'lg' ? 28 : size === 'xs' ? 15 : size === 'sm' ? 17 : 21);
</script>

<div
  class="relative flex shrink-0 items-center justify-center overflow-hidden border {boxClass} {isAdmin
    ? 'border-[var(--accent-25)] bg-[var(--accent-10)] text-[var(--accent)]'
    : 'border-[var(--border-default)] bg-[var(--surface-subtle)] text-[var(--text-secondary)]'}"
  title={isAdmin ? appStore.t('common.admin') : appStore.t('common.member')}
  aria-label={isAdmin ? appStore.t('common.admin') : appStore.t('common.member')}
  data-role-avatar={isAdmin ? 'admin' : 'user'}
>
  {#if isAdmin}
    <svg
      viewBox="0 0 24 24"
      width={iconSize}
      height={iconSize}
      fill="none"
      stroke="currentColor"
      stroke-width="1.85"
      stroke-linecap="round"
      stroke-linejoin="round"
      class="block shrink-0 select-none pointer-events-none"
      aria-hidden="true"
    >
      <path d="M8.7 6.35 9.5 3.65 12 5.25 14.5 3.65 15.3 6.35Z" />
      <circle cx="12" cy="10.4" r="2.85" />
      <path d="M5.9 20.15c0-2.85 2.75-4.7 6.1-4.7s6.1 1.85 6.1 4.7" />
    </svg>
  {:else}
    <svg
      viewBox="0 0 24 24"
      width={iconSize}
      height={iconSize}
      fill="none"
      stroke="currentColor"
      stroke-width="1.85"
      stroke-linecap="round"
      stroke-linejoin="round"
      class="block shrink-0 select-none pointer-events-none"
      aria-hidden="true"
    >
      <circle cx="12" cy="8.45" r="3.4" />
      <path d="M5.75 18.95c0-3.1 2.8-5.15 6.25-5.15s6.25 2.05 6.25 5.15" />
    </svg>
  {/if}
</div>
