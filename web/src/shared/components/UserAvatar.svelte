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
  const iconSize = $derived(size === 'lg' ? 26 : size === 'xs' ? 14 : size === 'sm' ? 16 : 20);
  const iconUrl = $derived(isAdmin ? '/icons/avatar-admin.png' : '/icons/avatar-user.png');
</script>

<div
  class="relative flex shrink-0 items-center justify-center overflow-hidden border {boxClass} {isAdmin
    ? 'border-[var(--accent-25)] bg-[var(--accent-10)] text-[var(--accent)]'
    : 'border-[var(--border-default)] bg-[var(--surface-subtle)] text-[var(--text-secondary)]'}"
  title={isAdmin ? appStore.t('common.admin') : appStore.t('common.member')}
  aria-label={isAdmin ? appStore.t('common.admin') : appStore.t('common.member')}
  data-role-avatar={isAdmin ? 'admin' : 'user'}
>
  <span
    class="avatar-role-mask block shrink-0 select-none pointer-events-none"
    style="width: {iconSize}px; height: {iconSize}px; --avatar-mask: url('{iconUrl}');"
    aria-hidden="true"
  ></span>
</div>

<style>
  .avatar-role-mask {
    background-color: currentColor;
    -webkit-mask-image: var(--avatar-mask);
    mask-image: var(--avatar-mask);
    -webkit-mask-size: contain;
    mask-size: contain;
    -webkit-mask-repeat: no-repeat;
    mask-repeat: no-repeat;
    -webkit-mask-position: center;
    mask-position: center;
  }
</style>
