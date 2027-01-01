<script lang="ts">
  import { onDestroy, onMount } from 'svelte';
  import { api, type FileEntry } from '../../shared/api/client';
  import { appStore } from '../../shared/stores/app.svelte';
  import ActivitySpinner from '../../shared/components/ActivitySpinner.svelte';
  import { backdropClose } from '../../shared/actions/backdrop';
  import { portal } from '../../shared/actions/portal';
  import { formatBytes } from '../../shared/utils/format';
  import FileIcon from '../../shared/components/FileIcon.svelte';

  interface ArchiveEntry {
    path: string;
    is_dir: boolean;
    size: number;
    encrypted: boolean;
  }
  interface ArchiveListResp {
    encrypted: boolean;
    entries: ArchiveEntry[];
  }

  let {
    mount,
    path,
    onClose,
    onExtracted,
  }: { mount: string; path: string; onClose: () => void; onExtracted: (taskId?: string) => void } = $props();

  const initialParentDir = $derived(path.includes('/') ? path.slice(0, path.lastIndexOf('/')) : '');

  let entries = $state.raw<ArchiveEntry[]>([]);
  let listAbort: AbortController | null = null;
  let archiveDestroyed = false;
  let viewMode = $state<'grid' | 'list'>('grid');
  let archiveEncrypted = $state(false);
  let headerPasswordNeeded = $state(false);
  let showPasswordModal = $state(false);
  let password = $state('');
  let passwordError = $state('');

  let targetDir = $state('');
  let showDirPicker = $state(false);
  let pickerPath = $state('');
  let pickerDirs = $state<FileEntry[]>([]);
  let pickerLoading = $state(false);

  let loading = $state(true);
  let error = $state('');
  let extracting = $state(false);
  // 纯内存解压同名冲突状态：页面刷新即取消，绝不自动执行解压
  let extractConflictModal = $state<{ conflicts: string[] } | null>(null);

  const isReadonly = $derived(Boolean(appStore.user?.readonly) && appStore.user?.role !== 'admin');

  const fmtSize = formatBytes;

  function entryDisplayName(rawPath: string): string {
    const clean = rawPath.replace(/\\/g, '/').replace(/\/+$/, '');
    const idx = clean.lastIndexOf('/');
    return idx >= 0 ? clean.slice(idx + 1) : clean;
  }

  function entryParentPath(rawPath: string): string {
    const clean = rawPath.replace(/\\/g, '/').replace(/\/+$/, '');
    const idx = clean.lastIndexOf('/');
    return idx > 0 ? clean.slice(0, idx) : '';
  }

  let pickerSeq = 0;

  async function loadPickerDirs(dir: string) {
    const seq = ++pickerSeq;
    pickerLoading = true;
    try {
      const list = await api<FileEntry[]>(
        `/fs/list?mount=${encodeURIComponent(mount)}&path=${encodeURIComponent(dir)}`
      );
      if (archiveDestroyed || seq !== pickerSeq) return;
      pickerPath = dir;
      pickerDirs = list.filter((x) => x.is_dir);
    } catch (e: unknown) {
      if (archiveDestroyed || seq !== pickerSeq) return;
      error = appStore.err(e);
    } finally {
      if (!archiveDestroyed && seq === pickerSeq) {
        pickerLoading = false;
      }
    }
  }

  function openDirPicker() {
    showDirPicker = !showDirPicker;
    if (showDirPicker) {
      loadPickerDirs(targetDir);
    }
  }

  function pickerGoUp() {
    if (!pickerPath) return;
    const next = pickerPath.includes('/') ? pickerPath.slice(0, pickerPath.lastIndexOf('/')) : '';
    loadPickerDirs(next);
  }

  function encodeUtf8Base64(text: string): string {
    const bytes = new TextEncoder().encode(text);
    let bin = '';
    for (let i = 0; i < bytes.length; i += 1) bin += String.fromCharCode(bytes[i]);
    return btoa(bin);
  }

  async function loadList(pwAttempt?: string) {
    listAbort?.abort();
    const ctrl = new AbortController();
    listAbort = ctrl;
    loading = true;
    error = '';
    passwordError = '';
    try {
      const pwVal = pwAttempt !== undefined ? pwAttempt : password;
      const headers = pwVal ? { 'X-Archive-Password-B64': encodeUtf8Base64(pwVal) } : undefined;
      const res = await api<ArchiveListResp | ArchiveEntry[]>(
        `/fs/archive/list?mount=${encodeURIComponent(mount)}&path=${encodeURIComponent(path)}`,
        { ...(headers ? { headers } : {}), signal: ctrl.signal },
      );
      if (archiveDestroyed || ctrl.signal.aborted) return;
      if (Array.isArray(res)) {
        entries = res;
        archiveEncrypted = res.some((e) => e.encrypted);
      } else {
        entries = res.entries || [];
        archiveEncrypted = Boolean(res.encrypted);
      }
      headerPasswordNeeded = false;
      showPasswordModal = false;
    } catch (e: unknown) {
      if (archiveDestroyed || ctrl.signal.aborted) return;
      const raw = e instanceof Error ? e.message : String(e ?? '');
      if (raw.includes('ARCHIVE_PASSWORD_REQUIRED')) {
        archiveEncrypted = true;
        headerPasswordNeeded = true;
        showPasswordModal = true;
      } else if (raw.includes('ARCHIVE_WRONG_PASSWORD')) {
        archiveEncrypted = true;
        headerPasswordNeeded = true;
        showPasswordModal = true;
        passwordError = appStore.t('archive.wrongPassword');
      } else if (raw.startsWith('ARCHIVE_CORRUPT:')) {
        const detail = raw.slice('ARCHIVE_CORRUPT:'.length).trim();
        error = `${appStore.t('archive.extractFailed')}：${detail}`;
      } else {
        error = raw ? `${appStore.t('archive.extractFailed')}：${appStore.err(raw)}` : appStore.t('archive.readError');
      }
    } finally {
      if (!archiveDestroyed && listAbort === ctrl) {
        listAbort = null;
        loading = false;
      }
    }
  }

  function triggerExtract() {
    error = '';
    passwordError = '';
    if (archiveEncrypted && !password) {
      showPasswordModal = true;
      return;
    }
    void checkConflictAndExtract();
  }

  async function checkConflictAndExtract() {
    const topNames = [
      ...new Set(
        entries
          .map((e) => e.path.replace(/\\/g, '/').replace(/^\/+/, '').split('/')[0])
          .filter(Boolean),
      ),
    ];
    if (topNames.length > 0) {
      extracting = true;
      try {
        const list = await api<FileEntry[]>(
          `/fs/list?mount=${encodeURIComponent(mount)}&path=${encodeURIComponent(targetDir)}`,
        );
        if (archiveDestroyed) return;
        const existing = new Set(list.map((x) => x.name));
        const conflicts = topNames.filter((n) => existing.has(n));
        if (conflicts.length > 0) {
          showPasswordModal = false;
          extractConflictModal = { conflicts };
          extracting = false;
          return;
        }
      } catch {
        // 目标目录不存在时无冲突，直接解压
      }
    }
    await executeExtract('overwrite');
  }

  async function executeExtract(conflict: 'overwrite' | 'rename' | 'skip' = 'overwrite') {
    extracting = true;
    error = '';
    passwordError = '';
    try {
      const res = await api<{ task_id?: string }>('/fs/archive/extract', {
        method: 'POST',
        body: JSON.stringify({
          mount,
          archive_path: path,
          target_dir: targetDir,
          password: password || null,
          conflict,
        }),
      });
      extractConflictModal = null;
      showPasswordModal = false;
      onExtracted(res?.task_id);
      onClose();
    } catch (e: unknown) {
      const raw = e instanceof Error ? e.message : String(e ?? '');
      if (raw.includes('ARCHIVE_PASSWORD_REQUIRED')) {
        extractConflictModal = null;
        archiveEncrypted = true;
        showPasswordModal = true;
      } else if (raw.includes('ARCHIVE_WRONG_PASSWORD')) {
        extractConflictModal = null;
        archiveEncrypted = true;
        showPasswordModal = true;
        passwordError = appStore.t('archive.wrongPassword');
      } else if (raw.startsWith('ARCHIVE_CORRUPT:')) {
        extractConflictModal = null;
        showPasswordModal = false;
        error = `${appStore.t('archive.extractFailed')}：${raw.slice('ARCHIVE_CORRUPT:'.length).trim()}`;
      } else {
        extractConflictModal = null;
        error = `${appStore.t('archive.extractFailed')}：${appStore.err(raw)}`;
      }
    } finally {
      extracting = false;
    }
  }

  function submitPasswordForm(e: Event) {
    e.preventDefault();
    if (!password) {
      passwordError = appStore.t('archive.enterPassword');
      return;
    }
    if (headerPasswordNeeded) {
      loadList(password);
    } else {
      void checkConflictAndExtract();
    }
  }

  onMount(() => {
    targetDir = initialParentDir;
    loadList();
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.defaultPrevented || e.key !== 'Escape') return;
      e.preventDefault();
      e.stopPropagation();
      if (extractConflictModal) {
        if (!extracting) extractConflictModal = null;
      } else if (showPasswordModal) {
        showPasswordModal = false;
      } else {
        onClose();
      }
    };
    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
  });

  onDestroy(() => {
    archiveDestroyed = true;
    listAbort?.abort();
    listAbort = null;
  });
</script>

<div
  use:portal
  use:backdropClose={onClose}
  class="k-anim-backdrop fixed inset-0 z-[65] flex items-end justify-center bg-black/60 sm:items-center sm:p-4"
>
  <div class="glass-float k-anim-sheet flex max-h-[88dvh] w-full min-w-0 max-w-full flex-col overflow-hidden rounded-t-3xl pb-[env(safe-area-inset-bottom,0px)] sm:max-w-2xl sm:rounded-2xl sm:pb-0">
    <!-- 顶部栏 -->
    <div class="flex items-center justify-between gap-2 border-b border-black/8 px-4 py-3 text-sm font-medium dark:border-white/10">
      <div class="flex min-w-0 items-center gap-2">
        <span class="truncate text-[15px] font-semibold">{path.split('/').pop()}</span>
        {#if archiveEncrypted}
          <span class="shrink-0 rounded-full bg-amber-500/15 px-2 py-0.5 text-[11px] font-medium text-amber-600 dark:text-amber-400">
            🔒 {appStore.t('archive.encryptedBadge')}
          </span>
        {/if}
      </div>
      <div class="flex shrink-0 items-center gap-1.5">
        <div class="inline-flex h-8 items-center rounded-lg border border-[var(--border-subtle)] bg-black/[0.04] p-0.5 dark:bg-white/[0.06]">
          <button
            type="button"
            onclick={() => (viewMode = 'grid')}
            data-archive-view="grid"
            class="k-tap flex h-7 w-7 items-center justify-center rounded-md {viewMode === 'grid' ? 'bg-black/8 dark:bg-white/14' : 'opacity-55 hover:opacity-100'}"
            title={appStore.t('fs.gridView')}
            aria-label={appStore.t('fs.gridView')}
          >
            <svg viewBox="0 0 24 24" width="14" height="14" fill="currentColor"><rect x="3" y="3" width="7.5" height="7.5" rx="1.5"/><rect x="13.5" y="3" width="7.5" height="7.5" rx="1.5"/><rect x="3" y="13.5" width="7.5" height="7.5" rx="1.5"/><rect x="13.5" y="13.5" width="7.5" height="7.5" rx="1.5"/></svg>
          </button>
          <button
            type="button"
            onclick={() => (viewMode = 'list')}
            data-archive-view="list"
            class="k-tap flex h-7 w-7 items-center justify-center rounded-md {viewMode === 'list' ? 'bg-black/8 dark:bg-white/14' : 'opacity-55 hover:opacity-100'}"
            title={appStore.t('fs.listView')}
            aria-label={appStore.t('fs.listView')}
          >
            <svg viewBox="0 0 24 24" width="14" height="14" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round"><path d="M4 6h16M4 12h16M4 18h16"/></svg>
          </button>
        </div>
        <button
          type="button"
          onclick={onClose}
          class="k-tap flex h-8 w-8 shrink-0 items-center justify-center rounded-full bg-black/6 hover:bg-black/10 dark:bg-white/10 dark:hover:bg-white/15"
          title={appStore.t('common.close')}
          aria-label={appStore.t('common.close')}
        >
          <svg viewBox="0 0 24 24" width="16" height="16" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round"><path d="M18 6L6 18M6 6l12 12" /></svg>
        </button>
      </div>
    </div>

    <!-- 解压目标目录栏 + 内嵌逐级可视化目录选择器 -->
    {#if !isReadonly}
      <div class="space-y-2 border-b border-black/8 px-4 py-3 text-xs dark:border-white/10">
        <div class="flex flex-wrap items-center justify-between gap-2">
          <div class="flex min-w-[180px] flex-1 items-center gap-2">
            <span class="shrink-0 opacity-65">{appStore.t('archive.targetDir')}：</span>
            <button
              type="button"
              onclick={openDirPicker}
              class="k-input flex h-8 min-w-0 flex-1 items-center justify-between gap-2 rounded-xl px-3 text-left text-xs hover:border-[var(--accent)]"
            >
              <span class="truncate font-medium">/{targetDir || ''}</span>
              <span class="shrink-0 text-[11px] text-[var(--accent)]">{showDirPicker ? appStore.t('common.collapse') : appStore.t('archive.chooseDir')}</span>
            </button>
          </div>
          <button
            type="button"
            onclick={triggerExtract}
            disabled={extracting || loading}
            class="k-pill k-tap h-8 shrink-0 rounded-full bg-[var(--accent)] px-4 font-medium text-white shadow hover:brightness-110 disabled:opacity-50"
          >{extracting ? appStore.t('archive.extracting') : appStore.t('archive.startExtract')}</button>
        </div>

        {#if showDirPicker}
          <div class="rounded-2xl border border-black/8 bg-black/[0.03] p-2.5 dark:border-white/10 dark:bg-white/[0.04]">
            <div class="mb-2 flex items-center justify-between gap-2">
              <div class="flex min-w-0 items-center gap-1.5">
                <button
                  type="button"
                  onclick={pickerGoUp}
                  disabled={!pickerPath}
                  class="k-pill k-tap h-7 rounded-full bg-black/6 px-2.5 text-[11px] disabled:opacity-35 dark:bg-white/10"
                >↑ {appStore.t('fs.goUp')}</button>
                <span class="truncate font-mono text-[11px] opacity-75">/{pickerPath}</span>
              </div>
              <button
                type="button"
                onclick={() => {
                  targetDir = pickerPath;
                  showDirPicker = false;
                }}
                class="k-pill k-tap h-7 shrink-0 rounded-full bg-[var(--accent)] px-3 text-[11px] font-medium text-white"
              >{appStore.t('archive.selectThisDir')}</button>
            </div>

            <div class="max-h-36 divide-y divide-black/5 overflow-y-auto dark:divide-white/6">
              {#if pickerLoading}
                <div class="flex items-center justify-center py-4"><ActivitySpinner class="h-5 w-5 opacity-75" label={appStore.t('app.loading')} /></div>
              {:else if pickerDirs.length === 0}
                <div class="py-3 text-center opacity-50">{appStore.t('archive.noSubdirs')}</div>
              {:else}
                {#each pickerDirs as d}
                  <button
                    type="button"
                    onclick={() => loadPickerDirs(d.path)}
                    class="flex w-full items-center justify-between rounded-lg px-2.5 py-1.5 text-left hover:bg-black/6 dark:hover:bg-white/8"
                  >
                    <span class="truncate">📁 {d.name}</span>
                    <span class="text-[11px] opacity-50">→</span>
                  </button>
                {/each}
              {/if}
            </div>
          </div>
        {/if}
      </div>
    {/if}

    {#if error}
      <div class="mx-4 mt-3 rounded-2xl border border-red-500/30 bg-red-500/10 px-3.5 py-2.5 text-xs text-red-600 dark:text-red-400">
        {error}
      </div>
    {/if}

    <!-- 压缩包内容文件展示（支持宫格 / 列表视图，默认宫格，不含单文件预览） -->
    <div class="min-h-[260px] min-w-0 flex-1 overflow-y-auto px-4 py-3 text-xs">
      {#if loading}
        <div class="flex min-h-[236px] items-center justify-center opacity-60">{appStore.t('archive.parsing')}</div>
      {:else if entries.length === 0 && headerPasswordNeeded}
        <div class="flex min-h-[236px] flex-col items-center justify-center gap-3 text-center">
          <span class="opacity-70">{appStore.t('archive.encryptedNeedPw')}</span>
          <button
            type="button"
            onclick={() => (showPasswordModal = true)}
            class="k-pill k-tap h-8 rounded-full bg-[var(--accent)] px-4 text-white"
          >{appStore.t('archive.inputPassword')}</button>
        </div>
      {:else if entries.length === 0 && !error}
        <div class="flex min-h-[236px] items-center justify-center opacity-60">{appStore.t('archive.empty')}</div>
      {:else if viewMode === 'grid'}
        <div class="grid grid-cols-2 gap-2.5 min-[420px]:grid-cols-3 sm:grid-cols-4" data-archive-entries="grid">
          {#each entries as ent, idx (`${ent.path}\0${idx}`)}
            {@const displayName = entryDisplayName(ent.path)}
            {@const parent = entryParentPath(ent.path)}
            <div
              class="k-cv-card flex min-w-0 flex-col items-center rounded-2xl border border-black/8 bg-black/[0.025] p-3 text-center dark:border-white/10 dark:bg-white/[0.04]"
              title={ent.path}
            >
              <div class="relative mb-2 flex h-12 w-12 items-center justify-center">
                <FileIcon isDir={ent.is_dir} name={displayName} mime="" pack={appStore.ui.icon_pack} size="md" />
                {#if ent.encrypted}
                  <span class="absolute -right-1 -top-1 rounded-full bg-amber-500/20 px-1 text-[10px]">🔒</span>
                {/if}
              </div>
              <div class="w-full truncate font-medium">{displayName}</div>
              {#if parent}
                <div class="mt-0.5 w-full truncate text-[10px] opacity-45">{parent}</div>
              {/if}
              {#if !ent.is_dir}
                <div class="mt-0.5 text-[10.5px] opacity-55">{fmtSize(ent.size)}</div>
              {/if}
            </div>
          {/each}
        </div>
      {:else}
        <div class="divide-y divide-black/5 dark:divide-white/8" data-archive-entries="list">
          {#each entries as ent, idx (`${ent.path}\0${idx}`)}
            {@const displayName = entryDisplayName(ent.path)}
            <div class="k-cv-row flex min-w-0 items-center justify-between gap-2.5 py-2.5" title={ent.path}>
              <div class="flex min-w-0 flex-1 items-center gap-2.5">
                <span class="shrink-0">
                  <FileIcon isDir={ent.is_dir} name={displayName} mime="" pack={appStore.ui.icon_pack} size="sm" />
                </span>
                <div class="min-w-0 flex-1">
                  <span class="block truncate font-medium">{ent.path}</span>
                </div>
              </div>
              <div class="shrink-0 text-[11px] opacity-55">
                {#if !ent.is_dir}
                  {fmtSize(ent.size)}{ent.encrypted ? ' · 🔒' : ''}
                {:else if ent.encrypted}
                  🔒
                {/if}
              </div>
            </div>
          {/each}
        </div>
      {/if}
    </div>
  </div>

  <!-- 按需弹出的压缩包密码验证框（无密码压缩包绝不打扰，密码错误明确提示并支持重输） -->
  {#if showPasswordModal}
    <div
      use:backdropClose={() => (showPasswordModal = false)}
      class="k-anim-backdrop fixed inset-0 z-[70] flex items-center justify-center bg-black/60 p-4"
    >
      <form
        onsubmit={submitPasswordForm}
        class="glass-float k-anim-pop w-full max-w-sm space-y-3.5 rounded-xl p-5 shadow-lg"
      >
        <div class="text-[15px] font-semibold">🔒 {appStore.t('archive.passwordTitle')}</div>
        <p class="text-xs opacity-70">{appStore.t('archive.passwordDesc')}</p>
        {#if passwordError}
          <div class="rounded-xl border border-red-500/35 bg-red-500/10 px-3 py-2 text-xs font-medium text-red-600 dark:text-red-400">
            {passwordError}
          </div>
        {/if}
        <input
          bind:value={password}
          type="password"
          placeholder={appStore.t('archive.enterPassword')}
          class="k-input h-10 w-full rounded-2xl px-3.5 text-sm"
        />
        <div class="flex justify-end gap-2 pt-1 text-xs">
          <button
            type="button"
            onclick={() => (showPasswordModal = false)}
            class="k-pill k-tap h-9 rounded-full bg-black/6 px-4 dark:bg-white/10"
          >{appStore.t('common.cancel')}</button>
          <button
            type="submit"
            disabled={extracting || loading}
            class="k-pill k-tap h-9 rounded-full bg-[var(--accent)] px-5 font-medium text-white shadow disabled:opacity-50"
          >{extracting || loading ? appStore.t('archive.verifying') : appStore.t('common.confirm')}</button>
        </div>
      </form>
    </div>
  {/if}

  <!-- 解压同名文件/目录冲突弹窗（纯内存状态，刷新即取消） -->
  {#if extractConflictModal}
    <div
      use:backdropClose={() => { if (!extracting) extractConflictModal = null; }}
      class="k-anim-backdrop fixed inset-0 z-[72] flex items-center justify-center bg-black/60 p-4"
    >
      <div class="glass-float k-anim-pop w-full max-w-md space-y-3.5 rounded-xl p-5 text-xs shadow-lg">
        <div class="flex items-center justify-between gap-2">
          <div class="text-[15px] font-semibold">{appStore.t('archive.conflictTitle')}</div>
          <button
            type="button"
            disabled={extracting}
            onclick={() => (extractConflictModal = null)}
            class="k-tap flex h-7 w-7 items-center justify-center rounded-full bg-black/6 hover:bg-black/10 disabled:opacity-40 dark:bg-white/10"
            aria-label={appStore.t('common.close')}
          >✕</button>
        </div>
        <p class="leading-relaxed opacity-75">
          {appStore.t('archive.conflictDesc', { dir: targetDir || '', n: extractConflictModal.conflicts.length })}
        </p>
        <div class="max-h-32 space-y-1 overflow-y-auto rounded-2xl border border-black/8 bg-black/[0.03] px-3 py-2 font-mono text-[11.5px] dark:border-white/10 dark:bg-white/[0.04]">
          {#each extractConflictModal.conflicts as cname}
            <div class="truncate">• {cname}</div>
          {/each}
        </div>
        <div class="flex flex-col gap-2 pt-1">
          <button
            type="button"
            disabled={extracting}
            data-extract-conflict="overwrite"
            onclick={() => executeExtract('overwrite')}
            class="k-pill k-tap flex h-9 w-full min-w-0 items-center justify-between gap-2 rounded-xl bg-[var(--accent)] px-3.5 font-medium text-white shadow hover:brightness-110 disabled:opacity-50"
          >
            <span class="shrink-0">{appStore.t('archive.replaceFiles')}</span>
            <span class="min-w-0 truncate text-[11px] opacity-85">{appStore.t('archive.replaceDesc')}</span>
          </button>
          <button
            type="button"
            disabled={extracting}
            data-extract-conflict="rename"
            onclick={() => executeExtract('rename')}
            class="k-pill k-tap flex h-9 w-full min-w-0 items-center justify-between gap-2 rounded-xl border border-black/10 bg-black/[0.04] px-3.5 font-medium hover:bg-black/[0.08] disabled:opacity-50 dark:border-white/12 dark:bg-white/[0.06] dark:hover:bg-white/[0.1]"
          >
            <span class="shrink-0">{appStore.t('archive.keepBoth')}</span>
            <span class="min-w-0 truncate text-[11px] opacity-60">{appStore.t('archive.keepBothDesc')}</span>
          </button>
          <button
            type="button"
            disabled={extracting}
            data-extract-conflict="skip"
            onclick={() => executeExtract('skip')}
            class="k-pill k-tap flex h-9 w-full min-w-0 items-center justify-between gap-2 rounded-xl border border-black/10 bg-black/[0.04] px-3.5 font-medium hover:bg-black/[0.08] disabled:opacity-50 dark:border-white/12 dark:bg-white/[0.06] dark:hover:bg-white/[0.1]"
          >
            <span class="shrink-0">{appStore.t('archive.skipSame')}</span>
            <span class="min-w-0 truncate text-[11px] opacity-60">{appStore.t('archive.skipSameDesc')}</span>
          </button>
          <button
            type="button"
            disabled={extracting}
            data-extract-conflict="cancel"
            onclick={() => (extractConflictModal = null)}
            class="k-pill k-tap h-8 w-full rounded-xl bg-black/5 opacity-75 hover:opacity-100 disabled:opacity-40 dark:bg-white/8"
          >{appStore.t('common.cancel')}</button>
        </div>
      </div>
    </div>
  {/if}
</div>
