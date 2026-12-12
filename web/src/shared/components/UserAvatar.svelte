<script lang="ts">
  interface Props {
    role?: string;
    size?: 'sm' | 'md' | 'lg';
  }

  let { role = 'user', size = 'md' }: Props = $props();

  const isAdmin = $derived((role || '').toLowerCase() === 'admin');
  const boxClass = $derived(
    size === 'lg'
      ? 'h-14 w-14 rounded-2xl'
      : size === 'sm'
        ? 'h-8 w-8 rounded-xl'
        : 'h-10 w-10 rounded-xl'
  );
  const iconSize = $derived(size === 'lg' ? 28 : size === 'sm' ? 16 : 20);
</script>

<div
  class="relative flex shrink-0 items-center justify-center overflow-hidden shadow-sm ring-1 ring-inset ring-white/25 {boxClass} {isAdmin
    ? 'bg-gradient-to-br from-amber-400 via-orange-500 to-rose-500 text-white'
    : 'bg-gradient-to-br from-sky-400 via-blue-500 to-indigo-600 text-white'}"
  title={isAdmin ? '管理员' : '普通用户'}
  aria-label={isAdmin ? '管理员' : '普通用户'}
  data-role-avatar={isAdmin ? 'admin' : 'user'}
>
  <span class="pointer-events-none absolute inset-x-0 top-0 h-1/2 bg-gradient-to-b from-white/25 to-transparent"></span>
  {#if isAdmin}
    <!-- 管理员固定图标：盾牌皇冠徽章 -->
    <svg
      viewBox="0 0 24 24"
      width={iconSize}
      height={iconSize}
      fill="none"
      class="relative drop-shadow-xs"
      aria-hidden="true"
    >
      <path
        d="M12 2.5L4.5 5.6v5.7c0 4.65 3.16 8.85 7.5 10.2 4.34-1.35 7.5-5.55 7.5-10.2V5.6L12 2.5z"
        fill="currentColor"
        fill-opacity="0.2"
        stroke="currentColor"
        stroke-width="1.75"
        stroke-linejoin="round"
      />
      <path
        d="M8.2 14.3L7.4 9.6l2.6 1.8L12 8.4l2 3 2.6-1.8-.8 4.7H8.2z"
        fill="currentColor"
        stroke="currentColor"
        stroke-width="1.1"
        stroke-linejoin="round"
      />
    </svg>
  {:else}
    <!-- 普通用户固定图标：标准成员剪影 -->
    <svg
      viewBox="0 0 24 24"
      width={iconSize}
      height={iconSize}
      fill="none"
      class="relative drop-shadow-xs"
      aria-hidden="true"
    >
      <circle cx="12" cy="8.5" r="3.6" fill="currentColor" />
      <path
        d="M5.2 19.2c.85-3.45 3.55-5.2 6.8-5.2s5.95 1.75 6.8 5.2"
        fill="currentColor"
        fill-opacity="0.92"
        stroke="currentColor"
        stroke-width="1.4"
        stroke-linecap="round"
        stroke-linejoin="round"
      />
    </svg>
  {/if}
</div>
