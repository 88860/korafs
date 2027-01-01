<script module lang="ts">
  type FileKind =
    | 'dir'
    | 'video'
    | 'audio'
    | 'image'
    | 'pdf'
    | 'word'
    | 'excel'
    | 'ppt'
    | 'markdown'
    | 'text'
    | 'archive'
    | 'code'
    | 'apk'
    | 'iso'
    | 'exe'
    | 'torrent'
    | 'subtitle'
    | 'font'
    | 'ebook'
    | 'file';

  type IconPalette = { bg: string; fg: string; fold: string; badge: string };

  const EXT_TO_KIND: Record<string, FileKind> = {
    mp4: 'video', mkv: 'video', webm: 'video', mov: 'video', avi: 'video', ts: 'video', m4v: 'video', flv: 'video', wmv: 'video', m2ts: 'video', rmvb: 'video',
    mp3: 'audio', flac: 'audio', wav: 'audio', m4a: 'audio', ogg: 'audio', aac: 'audio', opus: 'audio', ape: 'audio', wma: 'audio',
    jpg: 'image', jpeg: 'image', png: 'image', webp: 'image', gif: 'image', bmp: 'image', avif: 'image', svg: 'image', ico: 'image', heic: 'image', tif: 'image', tiff: 'image',
    pdf: 'pdf',
    doc: 'word', docx: 'word', rtf: 'word', odt: 'word',
    xls: 'excel', xlsx: 'excel', xlsm: 'excel', csv: 'excel', ods: 'excel', numbers: 'excel',
    ppt: 'ppt', pptx: 'ppt', odp: 'ppt', key: 'ppt',
    md: 'markdown', mdx: 'markdown', markdown: 'markdown',
    zip: 'archive', '7z': 'archive', rar: 'archive', tar: 'archive', gz: 'archive', tgz: 'archive', bz2: 'archive', xz: 'archive', zst: 'archive',
    apk: 'apk', xapk: 'apk', ipa: 'apk',
    iso: 'iso', img: 'iso', dmg: 'iso', vhd: 'iso', vmdk: 'iso',
    exe: 'exe', msi: 'exe', deb: 'exe', rpm: 'exe', appimage: 'exe', pkg: 'exe', bat: 'exe', cmd: 'exe',
    torrent: 'torrent',
    srt: 'subtitle', ass: 'subtitle', ssa: 'subtitle', vtt: 'subtitle', sub: 'subtitle', lrc: 'subtitle',
    ttf: 'font', otf: 'font', woff: 'font', woff2: 'font', eot: 'font',
    epub: 'ebook', mobi: 'ebook', azw3: 'ebook', fb2: 'ebook', djvu: 'ebook',
    js: 'code', mjs: 'code', cjs: 'code', tsx: 'code', jsx: 'code', rs: 'code', py: 'code', go: 'code', java: 'code', kt: 'code',
    c: 'code', cpp: 'code', h: 'code', hpp: 'code', cs: 'code', php: 'code', rb: 'code', swift: 'code', html: 'code', htm: 'code',
    css: 'code', scss: 'code', less: 'code', svelte: 'code', vue: 'code', json: 'code', yaml: 'code', yml: 'code', toml: 'code',
    xml: 'code', sql: 'code', sh: 'code', bash: 'code', zsh: 'code', dockerfile: 'code', env: 'code', ini: 'code', conf: 'code', cfg: 'code',
    txt: 'text', log: 'text', nfo: 'text', readme: 'text',
  };

  const PALETTES_DEFAULT: Record<FileKind, IconPalette> = {
    dir: { bg: '#3b82f6', fg: '#fff', fold: '#2563eb', badge: '#2563eb' },
    pdf: { bg: '#ef4444', fg: '#fff', fold: '#dc2626', badge: '#dc2626' },
    word: { bg: '#2563eb', fg: '#fff', fold: '#1d4ed8', badge: '#1d4ed8' },
    excel: { bg: '#16a34a', fg: '#fff', fold: '#15803d', badge: '#15803d' },
    ppt: { bg: '#ea580c', fg: '#fff', fold: '#c2410c', badge: '#c2410c' },
    markdown: { bg: '#4f46e5', fg: '#fff', fold: '#4338ca', badge: '#4338ca' },
    text: { bg: '#64748b', fg: '#fff', fold: '#475569', badge: '#475569' },
    archive: { bg: '#d97706', fg: '#fff', fold: '#b45309', badge: '#b45309' },
    audio: { bg: '#ec4899', fg: '#fff', fold: '#db2777', badge: '#db2777' },
    video: { bg: '#7c3aed', fg: '#fff', fold: '#6d28d9', badge: '#6d28d9' },
    image: { bg: '#0891b2', fg: '#fff', fold: '#0e7490', badge: '#0e7490' },
    code: { bg: '#0d9488', fg: '#fff', fold: '#0f766e', badge: '#0f766e' },
    apk: { bg: '#22c55e', fg: '#fff', fold: '#16a34a', badge: '#16a34a' },
    iso: { bg: '#6366f1', fg: '#fff', fold: '#4f46e5', badge: '#4f46e5' },
    exe: { bg: '#334155', fg: '#fff', fold: '#1e293b', badge: '#1e293b' },
    torrent: { bg: '#059669', fg: '#fff', fold: '#047857', badge: '#047857' },
    subtitle: { bg: '#ca8a04', fg: '#fff', fold: '#a16207', badge: '#a16207' },
    font: { bg: '#9333ea', fg: '#fff', fold: '#7e22ce', badge: '#7e22ce' },
    ebook: { bg: '#b45309', fg: '#fff', fold: '#92400e', badge: '#92400e' },
    file: { bg: '#6b7280', fg: '#fff', fold: '#4b5563', badge: '#4b5563' },
  };

  const PALETTES_PASTEL: Record<FileKind, IconPalette> = {
    dir: { bg: '#60a5fa', fg: '#fff', fold: '#3b82f6', badge: '#2563eb' },
    pdf: { bg: '#fda4af', fg: '#fff', fold: '#dc2626', badge: '#dc2626' },
    word: { bg: '#93c5fd', fg: '#fff', fold: '#1d4ed8', badge: '#1d4ed8' },
    excel: { bg: '#6ee7b7', fg: '#fff', fold: '#15803d', badge: '#15803d' },
    ppt: { bg: '#fdba74', fg: '#fff', fold: '#c2410c', badge: '#c2410c' },
    markdown: { bg: '#a5b4fc', fg: '#fff', fold: '#4338ca', badge: '#4338ca' },
    text: { bg: '#cbd5e1', fg: '#fff', fold: '#475569', badge: '#475569' },
    archive: { bg: '#fcd34d', fg: '#fff', fold: '#b45309', badge: '#b45309' },
    audio: { bg: '#f9a8d4', fg: '#fff', fold: '#db2777', badge: '#db2777' },
    video: { bg: '#c4b5fd', fg: '#fff', fold: '#6d28d9', badge: '#6d28d9' },
    image: { bg: '#67e8f9', fg: '#fff', fold: '#0e7490', badge: '#0e7490' },
    code: { bg: '#5eead4', fg: '#fff', fold: '#0f766e', badge: '#0f766e' },
    apk: { bg: '#86efac', fg: '#fff', fold: '#16a34a', badge: '#16a34a' },
    iso: { bg: '#a5b4fc', fg: '#fff', fold: '#4f46e5', badge: '#4f46e5' },
    exe: { bg: '#94a3b8', fg: '#fff', fold: '#1e293b', badge: '#1e293b' },
    torrent: { bg: '#6ee7b7', fg: '#fff', fold: '#047857', badge: '#047857' },
    subtitle: { bg: '#fde047', fg: '#fff', fold: '#a16207', badge: '#a16207' },
    font: { bg: '#d8b4fe', fg: '#fff', fold: '#7e22ce', badge: '#7e22ce' },
    ebook: { bg: '#fbbf24', fg: '#fff', fold: '#92400e', badge: '#92400e' },
    file: { bg: '#cbd5e1', fg: '#fff', fold: '#4b5563', badge: '#4b5563' },
  };

  function resolveKind(isDir: boolean, ext: string, mime: string): FileKind {
    if (isDir) return 'dir';
    const byExt = EXT_TO_KIND[ext];
    if (byExt) return byExt;
    if (mime.startsWith('video/')) return 'video';
    if (mime.startsWith('audio/')) return 'audio';
    if (mime.startsWith('image/')) return 'image';
    if (mime === 'application/pdf') return 'pdf';
    if (mime.startsWith('text/')) return 'text';
    return 'file';
  }

  function resolveBadge(kind: FileKind, ext: string): string {
    switch (kind) {
      case 'pdf': return 'PDF';
      case 'word': return ext === 'rtf' ? 'RTF' : 'DOC';
      case 'excel': return ext === 'csv' ? 'CSV' : 'XLS';
      case 'ppt': return 'PPT';
      case 'markdown': return 'MD';
      case 'text': return ext === 'log' ? 'LOG' : 'TXT';
      case 'archive': return (ext || 'ZIP').slice(0, 3).toUpperCase();
      case 'audio': return (ext || 'MP3').slice(0, 4).toUpperCase();
      case 'video': return (ext || 'MP4').slice(0, 4).toUpperCase();
      case 'image': return (ext || 'IMG').slice(0, 4).toUpperCase();
      case 'code': return (ext || 'CODE').slice(0, 4).toUpperCase();
      case 'apk': return ext.toUpperCase();
      case 'iso': return ext.toUpperCase();
      case 'exe': return ext.slice(0, 3).toUpperCase();
      case 'torrent': return 'BT';
      case 'subtitle': return ext.toUpperCase();
      case 'font': return 'Aa';
      case 'ebook': return 'BOOK';
      default: return ext ? ext.slice(0, 4).toUpperCase() : 'FILE';
    }
  }
</script>

<script lang="ts">
  import { appStore } from '../stores/app.svelte';
  import { fileExt } from '../utils/format';

  let {
    isDir = false,
    name = '',
    mime = '',
    pack = '',
    size = 'md',
  }: {
    isDir?: boolean;
    name?: string;
    mime?: string;
    pack?: string;
    size?: 'sm' | 'md' | 'lg';
  } = $props();

  const effectivePack = $derived((pack || appStore.ui.icon_pack || 'folded').toLowerCase());
  const ext = $derived(fileExt(name));
  const kind = $derived(resolveKind(isDir, ext, mime));
  const badgeText = $derived(resolveBadge(kind, ext));
  const palette = $derived(
    effectivePack === 'pastel' ? PALETTES_PASTEL[kind] : PALETTES_DEFAULT[kind]
  );
  const dim = $derived(size === 'sm' ? 28 : size === 'lg' ? 56 : 42);
</script>

{#if kind === 'dir'}
  <svg width={dim} height={dim} viewBox="0 0 48 48" fill="none" class="shrink-0 select-none">
    {#if effectivePack === 'minimal'}
      <path d="M6 14a4 4 0 0 1 4-4h10.5l3.5 4H38a4 4 0 0 1 4 4v18a4 4 0 0 1-4 4H10a4 4 0 0 1-4-4V14z" stroke="var(--accent)" stroke-width="2.4" fill="var(--accent-15)" />
    {:else if effectivePack === 'vivid'}
      <path d="M5 13.5A4.5 4.5 0 0 1 9.5 9h10.2l3.8 4H38.5A4.5 4.5 0 0 1 43 17.5V36a5 5 0 0 1-5 5H10a5 5 0 0 1-5-5V13.5z" fill="var(--accent)" />
      <path d="M5 18.5h38V36a5 5 0 0 1-5 5H10a5 5 0 0 1-5-5V18.5z" fill="#ffffff" fill-opacity="0.16" />
    {:else if effectivePack === 'pastel'}
      <path d="M6 14a4 4 0 0 1 4-4h9.5l3.5 3.5H38a4 4 0 0 1 4 4V35a5 5 0 0 1-5 5H11a5 5 0 0 1-5-5V14z" fill="var(--accent-25)" stroke="var(--accent)" stroke-width="1.8" />
    {:else}
      <!-- folded -->
      <path d="M5 13.5A4.5 4.5 0 0 1 9.5 9h9.8a3 3 0 0 1 2.2 1l2.7 3H38.5A4.5 4.5 0 0 1 43 17.5V36a4.5 4.5 0 0 1-4.5 4.5h-29A4.5 4.5 0 0 1 5 36V13.5z" fill={palette.fold} />
      <rect x="5" y="16" width="38" height="24.5" rx="4.5" fill={palette.bg} />
      <rect x="5" y="16" width="38" height="2.2" fill="#ffffff" fill-opacity="0.22" />
    {/if}
  </svg>
{:else}
  <svg width={dim} height={dim} viewBox="0 0 48 48" fill="none" class="shrink-0 select-none">
    {#if effectivePack === 'minimal'}
      <!-- 线框极简风格 + 格式标识 -->
      <path d="M11 7.5A3.5 3.5 0 0 1 14.5 4H29l9 9v27.5A3.5 3.5 0 0 1 34.5 44h-20A3.5 3.5 0 0 1 11 40.5v-33z" fill="var(--surface-subtle)" stroke={palette.bg} stroke-width="2" />
      <path d="M29 4v6.5A2.5 2.5 0 0 0 31.5 13H38" stroke={palette.bg} stroke-width="2" stroke-linejoin="round" />
      <rect x="7" y="25" width="34" height="13" rx="4" fill={palette.bg} />
      <text x="24" y="34.2" text-anchor="middle" fill="#ffffff" font-size="8.5" font-weight="700" font-family="system-ui, -apple-system, sans-serif">{badgeText}</text>
    {:else if effectivePack === 'vivid'}
      <!-- 圆角实色卡片 + 专属符号与格式徽标 -->
      <rect x="7" y="5" width="34" height="38" rx="9" fill={palette.bg} />
      <rect x="7" y="5" width="34" height="19" rx="9" fill="#ffffff" fill-opacity="0.14" />
      {#if kind === 'audio'}
        <path d="M21 25.5a2.8 2.8 0 1 1-2.8-2.8c.5 0 1 .14 1.4.38V14.5l10-2v9.8a2.8 2.8 0 1 1-1.4-2.42V15.4l-7.2 1.44v8.66z" fill="#ffffff" />
      {:else if kind === 'video'}
        <path d="M20 15.5l11 6.5-11 6.5v-13z" fill="#ffffff" />
      {:else if kind === 'archive'}
        <rect x="22" y="10" width="4" height="3" rx="0.8" fill="#ffffff" />
        <rect x="22" y="15" width="4" height="3" rx="0.8" fill="#ffffff" />
        <rect x="20.5" y="20" width="7" height="5" rx="1.5" fill="#ffffff" />
      {:else if kind === 'code'}
        <path d="M19 16l-4.5 4.5L19 25M29 16l4.5 4.5L29 25M25.5 14.5l-3 12" stroke="#ffffff" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round" />
      {:else}
        <path d="M16 15h16M16 20h11" stroke="#ffffff" stroke-width="2.2" stroke-linecap="round" stroke-opacity="0.88" />
      {/if}
      <rect x="11" y="29" width="26" height="10" rx="4" fill="#000000" fill-opacity="0.22" />
      <text x="24" y="36.5" text-anchor="middle" fill="#ffffff" font-size="8" font-weight="700" font-family="system-ui, -apple-system, sans-serif">{badgeText}</text>
    {:else}
      <!-- folded / pastel 折角纸张 + 专属格式色标 -->
      <path d="M10 7.5A3.5 3.5 0 0 1 13.5 4H29l9 9v27.5A3.5 3.5 0 0 1 34.5 44h-21A3.5 3.5 0 0 1 10 40.5v-33z" fill="#ffffff" fill-opacity="0.94" stroke={palette.bg} stroke-opacity="0.32" stroke-width="1.4" />
      <path d="M29 4l9 9h-6.5A2.5 2.5 0 0 1 29 10.5V4z" fill={palette.bg} fill-opacity="0.24" />
      {#if kind === 'audio'}
        <path d="M21 23a2.2 2.2 0 1 1-2.2-2.2c.4 0 .78.1 1.1.28V14l8-1.6v7.8a2.2 2.2 0 1 1-1.1-1.9v-3.7l-5.8 1.15V23z" fill={palette.bg} />
      {:else if kind === 'video'}
        <circle cx="24" cy="18.5" r="6.5" fill={palette.bg} fill-opacity="0.16" />
        <path d="M22 15.2l5.8 3.3-5.8 3.3v-6.6z" fill={palette.bg} />
      {:else if kind === 'archive'}
        <rect x="22" y="10" width="4" height="2.6" rx="0.7" fill={palette.bg} />
        <rect x="22" y="14.2" width="4" height="2.6" rx="0.7" fill={palette.bg} />
        <rect x="20.5" y="18.4" width="7" height="5" rx="1.4" fill={palette.bg} />
      {:else if kind === 'code'}
        <path d="M19.5 14.5L15.5 18.5l4 4M28.5 14.5l4 4-4 4M25.5 13.5l-3 10" stroke={palette.bg} stroke-width="2" stroke-linecap="round" stroke-linejoin="round" />
      {:else if kind === 'excel'}
        <rect x="16" y="13" width="16" height="10" rx="1.5" stroke={palette.bg} stroke-width="1.6" fill={palette.bg} fill-opacity="0.12" />
        <path d="M16 17.5h16M22 13v10" stroke={palette.bg} stroke-width="1.4" />
      {:else if kind === 'ppt'}
        <rect x="16" y="13" width="16" height="9.5" rx="1.5" stroke={palette.bg} stroke-width="1.6" fill={palette.bg} fill-opacity="0.12" />
        <path d="M24 22.5v2.5M20.5 25h7" stroke={palette.bg} stroke-width="1.5" stroke-linecap="round" />
      {:else if kind === 'iso'}
        <circle cx="24" cy="18.5" r="6" stroke={palette.bg} stroke-width="1.8" fill={palette.bg} fill-opacity="0.12" />
        <circle cx="24" cy="18.5" r="2" fill={palette.bg} />
      {:else if kind === 'apk'}
        <path d="M19 19a5 5 0 0 1 10 0v3.5a1.5 1.5 0 0 1-1.5 1.5h-7A1.5 1.5 0 0 1 19 22.5V19z" fill={palette.bg} fill-opacity="0.2" stroke={palette.bg} stroke-width="1.6" />
        <path d="M21 13.5l-1.5-2M27 13.5l1.5-2" stroke={palette.bg} stroke-width="1.6" stroke-linecap="round" />
      {:else}
        <path d="M16 15h11M16 19.5h16M16 24h9" stroke={palette.bg} stroke-opacity="0.45" stroke-width="2" stroke-linecap="round" />
      {/if}
      <rect x="7" y="27.5" width="34" height="12.5" rx="4" fill={palette.badge} />
      <text x="24" y="36.2" text-anchor="middle" fill="#ffffff" font-size="8.4" font-weight="700" font-family="system-ui, -apple-system, sans-serif">{badgeText}</text>
    {/if}
  </svg>
{/if}
