<script lang="ts">
  import { onDestroy, onMount } from 'svelte';
  import { api } from '../../shared/api/client';
  import {
    appStore,
    getEffectiveSiteIcon,
    normalizeLoginStyle,
    type LoginStyleId,
    type UiConfig,
  } from '../../shared/stores/app.svelte';

  let {
    previewMode = false,
    previewUi = null,
    onClosePreview = null,
    onSelectPreviewStyle = null,
  }: {
    previewMode?: boolean;
    previewUi?: UiConfig | null;
    onClosePreview?: (() => void) | null;
    onSelectPreviewStyle?: ((style: LoginStyleId) => void) | null;
  } = $props();

  let username = $state('admin');
  let password = $state('');
  let showPassword = $state(false);
  let error = $state('');
  let loading = $state(false);
  let now = $state(new Date());
  let clockTimer: any = null;
  let passwordInputEl = $state<HTMLInputElement | null>(null);

  const ui = $derived(previewUi || appStore.ui);
  const loginStyle = $derived<LoginStyleId>(normalizeLoginStyle(ui.login_style));
  const titleText = $derived(ui.login_title || ui.site_title || 'KoraFS');
  const subtitleText = $derived((ui.login_subtitle || '').trim());
  const rawButtonText = $derived((ui.login_button_text || '').trim());
  const buttonText = $derived(
    !rawButtonText || (rawButtonText === '登录' && appStore.lang !== 'zh-cn')
      ? appStore.t('auth.login')
      : rawButtonText
  );
  const iconSrc = $derived(getEffectiveSiteIcon(ui));
  const hasCustomBg = $derived(ui.bg_pattern === 'custom' && Boolean((ui.bg_custom || '').trim()));
  const customBgUrl = $derived((ui.bg_custom || '').trim());

  const timeStr = $derived(
    now.toLocaleTimeString(appStore.lang === 'en' ? 'en-US' : appStore.lang === 'zh-tw' ? 'zh-TW' : 'zh-CN', {
      hour: '2-digit',
      minute: '2-digit',
      hour12: false,
    })
  );
  const dateStr = $derived(
    now.toLocaleDateString(appStore.lang === 'en' ? 'en-US' : appStore.lang === 'zh-tw' ? 'zh-TW' : 'zh-CN', {
      month: 'long',
      day: 'numeric',
      weekday: 'short',
    })
  );

  const PREVIEW_STYLES = $derived<Array<{ id: LoginStyleId; label: string }>>([
    { id: 'focused', label: appStore.lang === 'en' ? 'Focused Card' : appStore.lang === 'zh-tw' ? '精密居中' : '精密居中' },
    { id: 'split', label: appStore.lang === 'en' ? 'Split' : appStore.lang === 'zh-tw' ? '雙欄工作台' : '双栏工作台' },
    { id: 'elevated', label: appStore.lang === 'en' ? 'Elevated' : appStore.lang === 'zh-tw' ? '極簡卡片' : '极简卡片' },
    { id: 'clock', label: appStore.lang === 'en' ? 'Clock' : appStore.lang === 'zh-tw' ? '極簡時鐘' : '极简时钟' },
    { id: 'minimal', label: appStore.lang === 'en' ? 'Minimal' : appStore.lang === 'zh-tw' ? '無框留白' : '无框留白' },
  ]);

  onMount(() => {
    clockTimer = setInterval(() => {
      now = new Date();
    }, 15_000);
    if (!previewMode && username && typeof window !== 'undefined' && !window.matchMedia('(pointer: coarse)').matches) {
      requestAnimationFrame(() => passwordInputEl?.focus());
    }
  });

  onDestroy(() => {
    clearInterval(clockTimer);
  });

  async function submit(e: Event) {
    e.preventDefault();
    if (previewMode) {
      error = '';
      return;
    }
    if (!username.trim() || !password) {
      error = appStore.t('auth.emptyError');
      return;
    }
    loading = true;
    error = '';
    try {
      const user = await api<any>('/auth/login', {
        method: 'POST',
        body: JSON.stringify({ username: username.trim(), password }),
      });
      appStore.user = user;
      appStore.maybeShowWelcomeNotice(user?.username);
    } catch (err: unknown) {
      error = appStore.err(err);
    } finally {
      loading = false;
    }
  }
</script>

{#snippet formFields()}
  {#if error}
    <div
      class="k-anim-rise rounded-lg border px-3 py-2 text-[12.5px] font-medium"
      style="border-color: var(--status-danger); background: var(--status-danger-bg); color: var(--status-danger);"
    >
      {error}
    </div>
  {/if}

  <div class="space-y-3.5">
    <label class="block space-y-1.5">
      <span class="block text-[12px] font-medium text-[var(--text-secondary)]">
        {appStore.t('auth.account')}
      </span>
      <input
        bind:value={username}
        autocomplete="username"
        placeholder={appStore.t('auth.accountPlaceholder')}
        class="k-input h-10 w-full px-3 text-[13.5px]"
      />
    </label>

    <label class="block space-y-1.5">
      <span class="block text-[12px] font-medium text-[var(--text-secondary)]">
        {appStore.t('auth.password')}
      </span>
      <div class="relative flex items-center">
        <input
          bind:this={passwordInputEl}
          bind:value={password}
          type={showPassword ? 'text' : 'password'}
          autocomplete="current-password"
          placeholder={appStore.t('auth.passwordPlaceholder')}
          class="k-input h-10 w-full pr-10 pl-3 text-[13.5px]"
        />
        <button
          type="button"
          onclick={() => (showPassword = !showPassword)}
          class="k-tap absolute right-1.5 flex h-7 w-7 items-center justify-center rounded-md text-[var(--text-muted)] hover:bg-[var(--surface-hover)] hover:text-[var(--text-primary)]"
          title={showPassword ? appStore.t('auth.hidePassword') : appStore.t('auth.showPassword')}
          tabindex="-1"
        >
          {#if showPassword}
            <svg viewBox="0 0 24 24" width="15" height="15" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M17.94 17.94A10.07 10.07 0 0 1 12 20c-7 0-11-8-11-8a18.45 18.45 0 0 1 5.06-5.94M9.9 4.24A9.12 9.12 0 0 1 12 4c7 0 11 8 11 8a18.5 18.5 0 0 1-2.16 3.19m-6.72-1.07a3 3 0 1 1-4.24-4.24" /><line x1="1" y1="1" x2="23" y2="23" /></svg>
          {:else}
            <svg viewBox="0 0 24 24" width="15" height="15" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M1 12s4-8 11-8 11 8 11 8-4 8-11 8-11-8-11-8z" /><circle cx="12" cy="12" r="3" /></svg>
          {/if}
        </button>
      </div>
    </label>
  </div>

  <button
    type="submit"
    disabled={loading}
    class="k-btn-primary k-tap h-10 w-full text-[13.5px]"
  >
    {loading ? appStore.t('auth.loggingIn') : buttonText}
  </button>
{/snippet}

{#if previewMode}
  <div
    class="fixed top-4 left-1/2 z-[120] flex max-w-[calc(100vw-1.5rem)] -translate-x-1/2 items-center gap-1 overflow-x-auto rounded-lg border border-[var(--border-default)] bg-[var(--surface-elevated)] p-1 shadow-lg no-scrollbar"
  >
    {#each PREVIEW_STYLES as st}
      <button
        type="button"
        onclick={() => onSelectPreviewStyle?.(st.id)}
        class="k-tap shrink-0 whitespace-nowrap rounded-md px-2.5 py-1 text-[12px] font-medium transition {loginStyle === st.id
          ? 'bg-[var(--accent)] text-white'
          : 'text-[var(--text-secondary)] hover:bg-[var(--surface-hover)] hover:text-[var(--text-primary)]'}"
      >{st.label}</button>
    {/each}
    <div class="mx-1 h-4 w-px shrink-0 bg-[var(--border-subtle)]"></div>
    <button
      type="button"
      onclick={() => onClosePreview?.()}
      class="k-tap shrink-0 whitespace-nowrap rounded-md px-2.5 py-1 text-[12px] font-medium text-[var(--text-primary)] hover:bg-[var(--surface-hover)]"
    >{appStore.t('settings.exitPreviewBtn')}</button>
  </div>
{/if}

{#if previewMode && hasCustomBg}
  <div
    aria-hidden="true"
    class="pointer-events-none fixed top-0 left-0 z-0 overflow-hidden bg-[var(--bg-page)]"
    style="width: var(--bg-lock-w, 100vw); height: var(--bg-lock-h, 100lvh);"
  >
    <img src={customBgUrl} alt="" decoding="async" class="block h-full w-full object-cover object-center select-none" />
    <div class="absolute inset-0" style="background: var(--bg-scrim, rgba(8, 10, 14, 0.56));"></div>
  </div>
{/if}

{#if loginStyle === 'split'}
  <!-- Enterprise Two-Column Split (Desktop) / Clean Single Column (Mobile) -->
  <div class="no-scrollbar h-full w-full overflow-y-auto {previewMode ? 'relative z-10' : ''}">
    <div class="grid min-h-full w-full grid-cols-1 lg:grid-cols-[1.08fr_1fr]">
      <div
        class="hidden flex-col justify-between border-r border-[var(--border-subtle)] p-12 lg:flex {hasCustomBg ? 'bg-black/20 backdrop-blur-md dark:bg-black/35' : 'bg-[var(--surface-card-glass)] backdrop-blur-xl'}"
      >
        <div class="flex items-center gap-2.5">
          <img src={iconSrc} alt="logo" class="h-8 w-8 rounded-md object-contain" />
          <span class="text-[15px] font-semibold tracking-tight text-[var(--text-primary)]">{titleText}</span>
        </div>

        <div class="max-w-md space-y-3">
          <div class="font-mono text-[12px] uppercase tracking-wider text-[var(--text-muted)]">
            {dateStr} · {timeStr}
          </div>
          <h1 class="text-3xl font-semibold tracking-tight text-[var(--text-primary)]">
            {titleText}
          </h1>
          {#if subtitleText}
            <p class="text-[14px] leading-relaxed text-[var(--text-secondary)]">{subtitleText}</p>
          {/if}
        </div>

        <div class="text-[12px] text-[var(--text-muted)]">
          {appStore.lang === 'en' ? 'Private File & Media Workspace' : appStore.lang === 'zh-tw' ? '私有檔案與媒體工作台' : '私有文件与媒体工作台'}
        </div>
      </div>

      <div class="flex min-h-full items-center justify-center p-5 sm:p-8">
        <form onsubmit={submit} class="glass-panel k-view-enter w-full max-w-[360px] space-y-6 rounded-2xl p-6 sm:p-7">
          <div class="space-y-1.5">
            <div class="mb-4 flex items-center gap-2.5 lg:hidden">
              <img src={iconSrc} alt="logo" class="h-8 w-8 rounded-md object-contain" />
              <span class="text-[15px] font-semibold tracking-tight">{titleText}</span>
            </div>
            <h2 class="text-xl font-semibold tracking-tight text-[var(--text-primary)]">
              {appStore.t('auth.login')}
            </h2>
            {#if subtitleText}
              <p class="text-[13px] text-[var(--text-secondary)] lg:hidden">{subtitleText}</p>
            {/if}
          </div>
          {@render formFields()}
        </form>
      </div>
    </div>
  </div>
{:else if loginStyle === 'clock'}
  <!-- Editorial Clock + Form -->
  <div class="no-scrollbar h-full w-full overflow-y-auto {previewMode ? 'relative z-10' : ''}">
    <div class="flex min-h-full w-full items-center justify-center p-5 sm:p-8">
      <div class="grid w-full max-w-[780px] grid-cols-1 gap-8 md:grid-cols-[1fr_360px] md:items-center">
        <div class="space-y-3 text-center md:text-left">
          <div class="inline-flex items-center gap-2.5">
            <img src={iconSrc} alt="logo" class="h-8 w-8 rounded-md object-contain" />
            <span class="text-[15px] font-semibold tracking-tight">{titleText}</span>
          </div>
          <div class="font-mono text-5xl font-light tracking-tight tabular-nums text-[var(--text-primary)] sm:text-6xl">
            {timeStr}
          </div>
          <div class="text-[13px] text-[var(--text-muted)]">{dateStr}</div>
          {#if subtitleText}
            <p class="mx-auto max-w-xs text-[13px] leading-relaxed text-[var(--text-secondary)] md:mx-0">{subtitleText}</p>
          {/if}
        </div>

        <form
          onsubmit={submit}
          class="glass-panel k-view-enter w-full space-y-5 rounded-xl p-6 sm:p-7"
        >
          <div class="space-y-1">
            <h2 class="text-[16px] font-semibold tracking-tight">{appStore.t('auth.login')}</h2>
          </div>
          {@render formFields()}
        </form>
      </div>
    </div>
  </div>
{:else if loginStyle === 'minimal'}
  <!-- Pure Borderless Minimal -->
  <div class="no-scrollbar h-full w-full overflow-y-auto {previewMode ? 'relative z-10' : ''}">
    <div class="flex min-h-full w-full items-center justify-center p-5 sm:p-8">
      <form onsubmit={submit} class="glass-panel k-view-enter w-full max-w-[360px] space-y-6 rounded-2xl p-6 sm:p-7">
        <div class="space-y-2">
          <img src={iconSrc} alt="logo" class="h-9 w-9 rounded-md object-contain" />
          <h1 class="text-xl font-semibold tracking-tight text-[var(--text-primary)]">{titleText}</h1>
          {#if subtitleText}
            <p class="text-[13px] text-[var(--text-secondary)]">{subtitleText}</p>
          {/if}
        </div>
        {@render formFields()}
      </form>
    </div>
  </div>
{:else if loginStyle === 'elevated'}
  <!-- Clean Centered Elevated Card -->
  <div class="no-scrollbar h-full w-full overflow-y-auto {previewMode ? 'relative z-10' : ''}">
    <div class="flex min-h-full w-full items-center justify-center p-5 sm:p-8">
      <form
        onsubmit={submit}
        class="glass-panel k-view-enter w-full max-w-[380px] space-y-6 rounded-xl p-6 sm:p-8"
        style="box-shadow: var(--shadow-md);"
      >
        <div class="flex flex-col items-center space-y-2.5 text-center">
          <img src={iconSrc} alt="logo" class="h-11 w-11 rounded-lg object-contain" />
          <h1 class="text-[19px] font-semibold tracking-tight text-[var(--text-primary)]">{titleText}</h1>
          {#if subtitleText}
            <p class="text-[13px] text-[var(--text-secondary)]">{subtitleText}</p>
          {/if}
        </div>
        {@render formFields()}
      </form>
    </div>
  </div>
{:else}
  <!-- Default: Focused Precision Card -->
  <div class="no-scrollbar h-full w-full overflow-y-auto {previewMode ? 'relative z-10' : ''}">
    <div class="flex min-h-full w-full items-center justify-center p-5 sm:p-8">
      <div class="w-full max-w-[380px] space-y-5">
        <div class="flex items-center justify-between px-1">
          <div class="flex items-center gap-2.5">
            <img src={iconSrc} alt="logo" class="h-7 w-7 rounded-md object-contain" />
            <span class="text-[15px] font-semibold tracking-tight text-[var(--text-primary)]">{titleText}</span>
          </div>
          <button
            type="button"
            onclick={() => appStore.toggleQuickTheme(!previewMode)}
            class="flex h-7 w-7 items-center justify-center rounded-md text-[var(--text-muted)] transition hover:bg-[var(--surface-hover)] hover:text-[var(--text-primary)]"
            title={appStore.theme === 'dark' ? (appStore.lang === 'en' ? 'Switch to Light' : appStore.lang === 'zh-tw' ? '切換至淺色模式' : '切换至浅色模式') : (appStore.lang === 'en' ? 'Switch to Dark' : appStore.lang === 'zh-tw' ? '切換至深色模式' : '切换至深色模式')}
          >
            {#if appStore.theme === 'dark'}
              <svg viewBox="0 0 24 24" width="15" height="15" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><circle cx="12" cy="12" r="4" /><path d="M12 2v2M12 20v2M4.93 4.93l1.41 1.41M17.66 17.66l1.41 1.41M2 12h2M20 12h2M6.34 17.66l-1.41 1.41M19.07 4.93l-1.41 1.41" /></svg>
            {:else}
              <svg viewBox="0 0 24 24" width="15" height="15" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M21 12.79A9 9 0 1 1 11.21 3 7 7 0 0 0 21 12.79z" /></svg>
            {/if}
          </button>
        </div>

        <form onsubmit={submit} class="glass-panel k-view-enter space-y-5 rounded-xl p-6 sm:p-7">
          <div class="space-y-1">
            <h1 class="text-[17px] font-semibold tracking-tight text-[var(--text-primary)]">
              {appStore.t('auth.login')}
            </h1>
            {#if subtitleText}
              <p class="text-[13px] text-[var(--text-secondary)]">{subtitleText}</p>
            {/if}
          </div>
          {@render formFields()}
        </form>
      </div>
    </div>
  </div>
{/if}
