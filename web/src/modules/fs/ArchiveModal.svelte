<script lang="ts">
  import { onMount } from 'svelte';
  import { api, type FileEntry } from '../../shared/api/client';
  import { appStore } from '../../shared/stores/app.svelte';
  import { backdropClose } from '../../shared/actions/backdrop';
  import { portal } from '../../shared/actions/portal';

  interface ArchiveEntry {
    path: string;
    is_dir: boolean;
    size: number;
    packed_size: number;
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
  }: { mount: string; path: string; onClose: () => void; onExtracted: () => void } = $props();

  const initialParentDir = $derived(path.includes('/') ? path.slice(0, path.lastIndexOf('/')) : '');

  let entries = $state<ArchiveEntry[]>([]);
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

  function fmtSize(bytes: number): string {
    if (!bytes || bytes <= 0) return '0 B';
    const units = ['B', 'KB', 'MB', 'GB'];
    const i = Math.min(units.length - 1, Math.floor(Math.log(bytes) / Math.log(1024)));
    return `${(bytes / 1024 ** i).toFixed(i > 1 ? 1 : 0)} ${units[i]}`;
  }

  async function loadPickerDirs(dir: string) {
    pickerLoading = true;
    try {
      const list = await api<FileEntry[]>(
        `/fs/list?mount=${encodeURIComponent(mount)}&path=${encodeURIComponent(dir)}`
      );
      pickerPath = dir;
      pickerDirs = list.filter((x) => x.is_dir);
    } catch (e: any) {
      error = appStore.err(e?.message);
    } finally {
      pickerLoading = false;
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

  async function loadList(pwAttempt?: string) {
    loading = true;
    error = '';
    passwordError = '';
    try {
      const pwVal = pwAttempt !== undefined ? pwAttempt : password;
      const pw = pwVal ? `&password=${encodeURIComponent(pwVal)}` : '';
      const res = await api<ArchiveListResp | ArchiveEntry[]>(
        `/fs/archive/list?mount=${encodeURIComponent(mount)}&path=${encodeURIComponent(path)}${pw}`
      );
      if (Array.isArray(res)) {
        entries = res;
        archiveEncrypted = res.some((e) => e.encrypted);
      } else {
        entries = res.entries || [];
        archiveEncrypted = Boolean(res.encrypted);
      }
      headerPasswordNeeded = false;
      showPasswordModal = false;
    } catch (e: any) {
      const raw = String(e?.message || '');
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
      loading = false;
    }
  }

  function triggerExtract() {
    error = '';
    passwordError = '';
    if (archiveEncrypted && !password.trim()) {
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
      try {
        const list = await api<FileEntry[]>(
          `/fs/list?mount=${encodeURIComponent(mount)}&path=${encodeURIComponent(targetDir)}`,
        );
        const existing = new Set(list.map((x) => x.name));
        const conflicts = topNames.filter((n) => existing.has(n));
        if (conflicts.length > 0) {
          showPasswordModal = false;
          extractConflictModal = { conflicts };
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
      await api('/fs/archive/extract', {
        method: 'POST',
        body: JSON.stringify({
          mount,
          archive_path: path,
          target_dir: targetDir,
          password: password.trim() || null,
          conflict,
        }),
      });
      extractConflictModal = null;
      showPasswordModal = false;
      onExtracted();
      onClose();
    } catch (e: any) {
      const raw = String(e?.message || '');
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
    if (!password.trim()) {
      passwordError = appStore.t('archive.enterPassword');
      return;
    }
    if (headerPasswordNeeded) {
      loadList(password.trim());
    } else {
      void checkConflictAndExtract();
    }
  }

  onMount(() => {
    targetDir = initialParentDir;
    loadList();
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key !== 'Escape') return;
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
</script>

<div
  use:portal
  use:backdropClose={onClose}
  class="k-anim-backdrop fixed inset-0 z-50 flex items-end justify-center bg-black/60 backdrop-blur-sm sm:items-center sm:p-4"
>
  <div class="glass-float k-anim-sheet flex max-h-[88vh] w-full max-w-2xl flex-col rounded-t-3xl sm:rounded-2xl">
    <!-- 顶部栏 -->
    <div class="flex items-center justify-between gap-2 border-b border-black/8 px-4 py-3 text-sm font-medium dark:border-white/10">
      <div class="flex min-w-0 items-center gap-2">
        <span class="truncate text-[15px] font-semibold">{path.split('/').pop()}</span>
        {#if archiveEncrypted}
          <span class="shrink-0 rounded-full bg-amber-500/15 px-2 py-0.5 text-[11px] font-medium text-amber-400">
            🔒 {appStore.t('archive.encryptedBadge')}
          </span>
        {/if}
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

    <!-- 解压目标目录栏 + 内嵌逐级可视化目录选择器 -->
    {#if !isReadonly}
      <div class="space-y-2 border-b border-black/8 px-4 py-3 text-xs dark:border-white/10">
        <div class="flex flex-wrap items-center justify-between gap-2">
          <div class="flex min-w-0 flex-1 items-center gap-2">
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
                <div class="py-4 text-center opacity-60">{appStore.t('app.loading')}</div>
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
      <div class="mx-4 mt-3 rounded-2xl border border-red-500/30 bg-red-500/10 px-3.5 py-2.5 text-xs text-red-400">
        {error}
      </div>
    {/if}

    <!-- 压缩包内容文件预览列表 -->
    <div class="flex-1 divide-y divide-black/5 overflow-y-auto px-4 py-2 text-xs dark:divide-white/8">
      {#if loading}
        <div class="py-8 text-center opacity-60">{appStore.t('archive.parsing')}</div>
      {:else if entries.length === 0 && headerPasswordNeeded}
        <div class="flex flex-col items-center justify-center gap-3 py-10 text-center">
          <span class="opacity-70">{appStore.t('archive.encryptedNeedPw')}</span>
          <button
            type="button"
            onclick={() => (showPasswordModal = true)}
            class="k-pill k-tap h-8 rounded-full bg-[var(--accent)] px-4 text-white"
          >{appStore.t('archive.inputPassword')}</button>
        </div>
      {:else}
        {#each entries as ent}
          <div class="flex items-center justify-between gap-2 py-2.5">
            <div class="min-w-0 flex-1">
              <span class="block truncate">{ent.is_dir ? '📁' : '📄'} {ent.path}</span>
              {#if !ent.is_dir}
                <span class="text-[11px] opacity-50">{fmtSize(ent.size)}{ent.encrypted ? ' · 🔒' : ''}</span>
              {/if}
            </div>
            {#if !ent.is_dir && !ent.encrypted}
              <a
                target="_blank"
                href={`/api/v1/fs/archive/entry?mount=${encodeURIComponent(mount)}&path=${encodeURIComponent(path)}&entry=${encodeURIComponent(ent.path)}${password ? `&password=${encodeURIComponent(password)}` : ''}`}
                class="k-pill k-tap h-6 shrink-0 rounded-full bg-black/6 px-2.5 text-[11px] hover:opacity-80 dark:bg-white/10"
              >{appStore.t('archive.preview')}</a>
            {/if}
          </div>
        {/each}
      {/if}
    </div>
  </div>

  <!-- 按需弹出的压缩包密码验证框（无密码压缩包绝不打扰，密码错误明确提示并支持重输） -->
  {#if showPasswordModal}
    <div
      use:backdropClose={() => (showPasswordModal = false)}
      class="k-anim-backdrop fixed inset-0 z-[60] flex items-center justify-center bg-black/60 p-4 backdrop-blur-xs"
    >
      <form
        onsubmit={submitPasswordForm}
        class="glass-float k-anim-pop w-full max-w-sm space-y-3.5 rounded-3xl p-5 shadow-2xl"
      >
        <div class="text-[15px] font-semibold">🔒 {appStore.t('archive.passwordTitle')}</div>
        <p class="text-xs opacity-70">{appStore.t('archive.passwordDesc')}</p>
        {#if passwordError}
          <div class="rounded-xl border border-red-500/35 bg-red-500/10 px-3 py-2 text-xs font-medium text-red-400">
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
      class="k-anim-backdrop fixed inset-0 z-[65] flex items-center justify-center bg-black/60 p-4 backdrop-blur-xs"
    >
      <div class="glass-float k-anim-pop w-full max-w-md space-y-3.5 rounded-3xl p-5 text-xs shadow-2xl">
        <div class="flex items-center justify-between gap-2">
          <div class="text-[15px] font-semibold">解压目标中已存在同名项</div>
          <button
            type="button"
            disabled={extracting}
            onclick={() => (extractConflictModal = null)}
            class="k-tap flex h-7 w-7 items-center justify-center rounded-full bg-black/6 hover:bg-black/10 disabled:opacity-40 dark:bg-white/10"
            aria-label={appStore.t('common.close')}
          >✕</button>
        </div>
        <p class="leading-relaxed opacity-75">
          目录 <span class="font-mono font-medium opacity-100">/{targetDir || ''}</span> 中已存在 {extractConflictModal.conflicts.length} 个同名文件或文件夹：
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
            class="k-pill k-tap flex h-9 w-full items-center justify-between rounded-xl bg-[var(--accent)] px-3.5 font-medium text-white shadow hover:brightness-110 disabled:opacity-50"
          >
            <span>替换目标中的文件</span>
            <span class="text-[11px] opacity-85">覆盖原有内容</span>
          </button>
          <button
            type="button"
            disabled={extracting}
            data-extract-conflict="rename"
            onclick={() => executeExtract('rename')}
            class="k-pill k-tap flex h-9 w-full items-center justify-between rounded-xl border border-black/10 bg-black/[0.04] px-3.5 font-medium hover:bg-black/[0.08] disabled:opacity-50 dark:border-white/12 dark:bg-white/[0.06] dark:hover:bg-white/[0.1]"
          >
            <span>保留两者（自动改名）</span>
            <span class="text-[11px] opacity-60">如 名称 (1)</span>
          </button>
          <button
            type="button"
            disabled={extracting}
            data-extract-conflict="skip"
            onclick={() => executeExtract('skip')}
            class="k-pill k-tap flex h-9 w-full items-center justify-between rounded-xl border border-black/10 bg-black/[0.04] px-3.5 font-medium hover:bg-black/[0.08] disabled:opacity-50 dark:border-white/12 dark:bg-white/[0.06] dark:hover:bg-white/[0.1]"
          >
            <span>跳过同名项</span>
            <span class="text-[11px] opacity-60">保留目标不变</span>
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
