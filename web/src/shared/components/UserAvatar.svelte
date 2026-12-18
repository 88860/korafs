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
      <!-- 管理员：光学居中人像 + 右下角 6 齿极简齿轮（视觉中心严格落在 12,12，与普通用户等高） -->
      <circle cx="10.45" cy="8.15" r="3.15" />
      <path d="M4.95 18.85c0-2.95 2.45-4.9 5.5-4.9.55 0 1.08.06 1.58.18" />
      <g stroke-width="1.65">
        <circle cx="16.55" cy="16" r="1.95" />
        <path d="M16.55 13.05v.95M16.55 18v.95M19.1 14.52l-.86.5M14 17.48l.86-.5M19.1 17.48l-.86-.5M14 14.52l.86.5" />
      </g>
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
