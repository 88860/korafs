<script lang="ts">
  import { appStore } from '../stores/app.svelte';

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
  const ext = $derived(name.includes('.') ? name.split('.').pop()?.toLowerCase() || '' : '');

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

  const kind = $derived.by((): FileKind => {
    if (isDir) return 'dir';
    if (mime.startsWith('video/') || /^(mp4|mkv|webm|mov|avi|ts|m4v|flv|wmv|m2ts|rmvb)$/i.test(ext)) return 'video';
    if (mime.startsWith('audio/') || /^(mp3|flac|wav|m4a|ogg|aac|opus|ape|wma)$/i.test(ext)) return 'audio';
    if (mime.startsWith('image/') || /^(jpg|jpeg|png|webp|gif|bmp|avif|svg|ico|heic|tif|tiff)$/i.test(ext)) return 'image';
    if (ext === 'pdf' || mime === 'application/pdf') return 'pdf';
    if (/^(doc|docx|rtf|odt)$/i.test(ext)) return 'word';
    if (/^(xls|xlsx|xlsm|csv|ods|numbers)$/i.test(ext)) return 'excel';
    if (/^(ppt|pptx|odp|key)$/i.test(ext)) return 'ppt';
    if (/^(md|mdx|markdown)$/i.test(ext)) return 'markdown';
    if (/^(zip|7z|rar|tar|gz|tgz|bz2|xz|zst)$/i.test(ext)) return 'archive';
    if (ext === 'apk' || ext === 'xapk' || ext === 'ipa') return 'apk';
    if (/^(iso|img|dmg|vhd|vmdk)$/i.test(ext)) return 'iso';
    if (/^(exe|msi|deb|rpm|appimage|pkg|bat|cmd)$/i.test(ext)) return 'exe';
    if (ext === 'torrent') return 'torrent';
    if (/^(srt|ass|ssa|vtt|sub|lrc)$/i.test(ext)) return 'subtitle';
    if (/^(ttf|otf|woff|woff2|eot)$/i.test(ext)) return 'font';
    if (/^(epub|mobi|azw3|fb2|djvu)$/i.test(ext)) return 'ebook';
    if (/^(js|mjs|cjs|ts|tsx|jsx|rs|py|go|java|kt|c|cpp|h|hpp|cs|php|rb|swift|html|htm|css|scss|less|svelte|vue|json|yaml|yml|toml|xml|sql|sh|bash|zsh|dockerfile|env|ini|conf|cfg)$/i.test(ext)) return 'code';
    if (mime.startsWith('text/') || /^(txt|log|nfo|readme)$/i.test(ext)) return 'text';
    return 'file';
  });

  const badgeText = $derived.by(() => {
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
  });

  const palette = $derived.by(() => {
    const p = effectivePack;
    const isPastel = p === 'pastel';
    const isMinimal = p === 'minimal';
    const map: Record<FileKind, { bg: string; fg: string; fold: string; badge: string }> = {
      dir: {
        bg: isPastel ? '#60a5fa' : isMinimal ? '#64748b' : '#3b82f6',
        fg: '#ffffff',
        fold: isPastel ? '#3b82f6' : isMinimal ? '#475569' : '#2563eb',
        badge: '#2563eb',
      },
      pdf: { bg: isPastel ? '#fda4af' : '#ef4444', fg: '#ffffff', fold: '#dc2626', badge: '#dc2626' },
      word: { bg: isPastel ? '#93c5fd' : '#2563eb', fg: '#ffffff', fold: '#1d4ed8', badge: '#1d4ed8' },
      excel: { bg: isPastel ? '#6ee7b7' : '#16a34a', fg: '#ffffff', fold: '#15803d', badge: '#15803d' },
      ppt: { bg: isPastel ? '#fdba74' : '#ea580c', fg: '#ffffff', fold: '#c2410c', badge: '#c2410c' },
      markdown: { bg: isPastel ? '#a5b4fc' : '#4f46e5', fg: '#ffffff', fold: '#4338ca', badge: '#4338ca' },
      text: { bg: isPastel ? '#cbd5e1' : '#64748b', fg: '#ffffff', fold: '#475569', badge: '#475569' },
      archive: { bg: isPastel ? '#fcd34d' : '#d97706', fg: '#ffffff', fold: '#b45309', badge: '#b45309' },
      audio: { bg: isPastel ? '#f9a8d4' : '#ec4899', fg: '#ffffff', fold: '#db2777', badge: '#db2777' },
      video: { bg: isPastel ? '#c4b5fd' : '#7c3aed', fg: '#ffffff', fold: '#6d28d9', badge: '#6d28d9' },
      image: { bg: isPastel ? '#67e8f9' : '#0891b2', fg: '#ffffff', fold: '#0e7490', badge: '#0e7490' },
      code: { bg: isPastel ? '#5eead4' : '#0d9488', fg: '#ffffff', fold: '#0f766e', badge: '#0f766e' },
      apk: { bg: isPastel ? '#86efac' : '#22c55e', fg: '#ffffff', fold: '#16a34a', badge: '#16a34a' },
      iso: { bg: isPastel ? '#a5b4fc' : '#6366f1', fg: '#ffffff', fold: '#4f46e5', badge: '#4f46e5' },
      exe: { bg: isPastel ? '#94a3b8' : '#334155', fg: '#ffffff', fold: '#1e293b', badge: '#1e293b' },
      torrent: { bg: isPastel ? '#6ee7b7' : '#059669', fg: '#ffffff', fold: '#047857', badge: '#047857' },
      subtitle: { bg: isPastel ? '#fde047' : '#ca8a04', fg: '#ffffff', fold: '#a16207', badge: '#a16207' },
      font: { bg: isPastel ? '#d8b4fe' : '#9333ea', fg: '#ffffff', fold: '#7e22ce', badge: '#7e22ce' },
      ebook: { bg: isPastel ? '#fbbf24' : '#b45309', fg: '#ffffff', fold: '#92400e', badge: '#92400e' },
      file: { bg: isPastel ? '#cbd5e1' : '#6b7280', fg: '#ffffff', fold: '#4b5563', badge: '#4b5563' },
    };
    return map[kind];
  });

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
      <!-- apple / classic -->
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
      <!-- apple / pastel / classic 折角纸张 + 专属格式色标 -->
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
