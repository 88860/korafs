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
      ? 'h-12 w-12'
      : size === 'xs'
        ? 'h-6 w-6'
        : size === 'sm'
          ? 'h-7 w-7'
          : 'h-9 w-9'
  );
  const iconSize = $derived(size === 'lg' ? 26 : size === 'xs' ? 14 : size === 'sm' ? 16 : 20);
  const badgeBoxClass = $derived(
    size === 'lg'
      ? 'h-4.5 w-4.5 -right-0.5 -bottom-0.5'
      : size === 'xs'
        ? 'h-3 w-3 -right-0.5 -bottom-0.5'
        : size === 'sm'
          ? 'h-3.5 w-3.5 -right-0.5 -bottom-0.5'
          : 'h-4 w-4 -right-0.5 -bottom-0.5'
  );
  const badgeIconSize = $derived(size === 'lg' ? 11 : size === 'xs' ? 8 : size === 'sm' ? 9 : 10);
</script>

<div
  class="relative inline-flex shrink-0 {boxClass}"
  title={isAdmin ? appStore.t('common.admin') : appStore.t('common.member')}
  aria-label={isAdmin ? appStore.t('common.admin') : appStore.t('common.member')}
  data-role-avatar={isAdmin ? 'admin' : 'user'}
>
  <!-- 管理员与普通用户采用完全一致、严格对称居于 (12, 12) 的人像主图标，杜绝视觉左偏 -->
  <div
    class="flex h-full w-full items-center justify-center overflow-hidden rounded-full border {isAdmin
      ? 'border-[var(--accent-25)] bg-[var(--accent-10)] text-[var(--accent)]'
      : 'border-[var(--border-default)] bg-[var(--surface-subtle)] text-[var(--text-secondary)]'}"
  >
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
  </div>

  <!-- 管理员专属右下角圆形齿轮角标：位于外环边缘，完全不破坏主头像中心对称性 -->
  {#if isAdmin}
    <span
      class="pointer-events-none absolute flex items-center justify-center rounded-full bg-[var(--accent)] text-white shadow-xs ring-2 ring-[var(--surface-card)] {badgeBoxClass}"
      aria-hidden="true"
      data-admin-gear-badge="true"
    >
      <svg
        viewBox="0 0 24 24"
        width={badgeIconSize}
        height={badgeIconSize}
        fill="none"
        stroke="currentColor"
        stroke-width="2.4"
        stroke-linecap="round"
        stroke-linejoin="round"
        class="block shrink-0"
      >
        <circle cx="12" cy="12" r="3.5" />
        <path d="M12 3.8v2.4M12 17.8v2.4M19.1 7.9l-2.08 1.2M6.98 14.9 4.9 16.1M19.1 16.1l-2.08-1.2M6.98 9.1 4.9 7.9" />
      </svg>
    </span>
  {/if}
</div>
