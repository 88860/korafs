<script lang="ts">
  import { api } from '../../shared/api/client';
  import { appStore, getEffectiveSiteIcon } from '../../shared/stores/app.svelte';

  let username = $state('admin');
  let password = $state('');
  let showPassword = $state(false);
  let error = $state('');
  let loading = $state(false);

  const ui = $derived(appStore.ui);
  const loginStyle = $derived((ui.login_style || 'centered').toLowerCase());

  async function submit(e: Event) {
    e.preventDefault();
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
    } catch (err: any) {
      error = appStore.err(err?.message);
    } finally {
      loading = false;
    }
  }
</script>

<div class="no-scrollbar mx-auto flex min-h-dvh w-full max-w-md flex-col items-center justify-center overflow-y-auto px-4 py-6 sm:px-6">
  <form
    onsubmit={submit}
    class="k-anim-page w-full space-y-4 transition {loginStyle === 'minimal'
      ? 'rounded-3xl border border-transparent bg-transparent p-4 sm:p-6'
      : loginStyle === 'floating'
        ? 'glass-float rounded-[32px] p-6 shadow-2xl sm:p-7'
        : loginStyle === 'card'
          ? 'glass-panel rounded-3xl border-2 border-[var(--accent-25)] p-5 shadow-xl sm:p-6'
          : 'glass-panel rounded-3xl p-5 shadow-2xl sm:p-6'}"
  >
    <div class="{loginStyle === 'floating' || loginStyle === 'minimal' ? 'flex flex-col items-center text-center gap-3' : 'flex items-center gap-3.5'}">
      <img
        src={getEffectiveSiteIcon(ui)}
        alt="logo"
        class="{loginStyle === 'floating' || loginStyle === 'minimal' ? 'h-14 w-14 rounded-[18px]' : 'h-12 w-12 rounded-2xl'} shrink-0 object-cover shadow"
      />
      <div class="min-w-0 {loginStyle === 'floating' || loginStyle === 'minimal' ? 'w-full' : 'flex-1'}">
        <h1 class="truncate text-[19px] font-semibold leading-tight tracking-tight">{ui.login_title || ui.site_title || 'KoraFS'}</h1>
        {#if ui.login_subtitle}
          <p class="mt-0.5 line-clamp-2 text-[12px] leading-snug opacity-60">{ui.login_subtitle}</p>
        {/if}
      </div>
    </div>

    {#if error}
      <div class="k-anim-dock rounded-2xl border border-red-500/35 bg-red-500/10 px-3.5 py-2 text-xs text-red-400">
        {error}
      </div>
    {/if}

    <div class="space-y-3 text-xs">
      <label class="block space-y-1">
        <span class="px-1 text-[11px] opacity-65">{appStore.t('auth.account')}</span>
        <input
          bind:value={username}
          autocomplete="username"
          placeholder={appStore.t('auth.accountPlaceholder')}
          class="k-input w-full rounded-2xl px-3.5 py-2.5 text-sm"
        />
      </label>
      <label class="block space-y-1">
        <span class="px-1 text-[11px] opacity-65">{appStore.t('auth.password')}</span>
        <div class="relative flex items-center">
          <input
            bind:value={password}
            type={showPassword ? 'text' : 'password'}
            autocomplete="current-password"
            placeholder={appStore.t('auth.passwordPlaceholder')}
            class="k-input w-full rounded-2xl py-2.5 pr-10 pl-3.5 text-sm"
          />
          <button
            type="button"
            onclick={() => (showPassword = !showPassword)}
            class="k-tap absolute right-2 flex h-7 w-7 items-center justify-center rounded-full opacity-55 hover:opacity-100"
            title={showPassword ? appStore.t('auth.hidePassword') : appStore.t('auth.showPassword')}
            tabindex="-1"
          >
            {#if showPassword}
              <svg viewBox="0 0 24 24" width="16" height="16" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round"><path d="M17.94 17.94A10.07 10.07 0 0 1 12 20c-7 0-11-8-11-8a18.45 18.45 0 0 1 5.06-5.94M9.9 4.24A9.12 9.12 0 0 1 12 4c7 0 11 8 11 8a18.5 18.5 0 0 1-2.16 3.19m-6.72-1.07a3 3 0 1 1-4.24-4.24" /><line x1="1" y1="1" x2="23" y2="23" /></svg>
            {:else}
              <svg viewBox="0 0 24 24" width="16" height="16" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round"><path d="M1 12s4-8 11-8 11 8 11 8-4 8-11 8-11-8-11-8z" /><circle cx="12" cy="12" r="3" /></svg>
            {/if}
          </button>
        </div>
      </label>
    </div>

    <button
      type="submit"
      disabled={loading}
      class="k-pill k-tap h-10 w-full rounded-full bg-[var(--accent)] text-sm font-medium text-white shadow hover:brightness-110 disabled:opacity-50"
    >{loading ? appStore.t('auth.loggingIn') : appStore.t('auth.login')}</button>
  </form>
</div>
