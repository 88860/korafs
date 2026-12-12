<script lang="ts">
  import { onDestroy, onMount } from 'svelte';
  import type Artplayer from 'artplayer';
  import type Hls from 'hls.js';
  import { api } from '../../shared/api/client';
  import { appStore } from '../../shared/stores/app.svelte';

  interface TrackInfo {
    index: number;
    codec: string;
    language?: string | null;
    title?: string | null;
  }
  interface LocalSubFile {
    name: string;
    path: string;
    format: string;
  }
  interface SubtitleCandidate {
    id: string;
    provider: string;
    title: string;
    lang: string;
    format: string;
    score: number;
    download_url: string;
  }

  let {
    mount = '',
    path = '',
    title = '',
    onClose,
  }: {
    mount?: string;
    path?: string;
    title?: string;
    onClose: () => void;
  } = $props();

  let container: HTMLDivElement;
  let art: Artplayer | null = null;
  let hls: Hls | null = null;
  let resizeObserver: ResizeObserver | null = null;
  let hlsSessionId = $state<string | null>(null);
  let heartbeatTimer: any = null;
  let seekFeedbackTimer: any = null;
  let blobUrls: string[] = [];
  let playGeneration = 0;
  let isDestroyed = false;

  // 媒体探测与挂载映射
  let effectiveMount = $state('');
  let effectivePath = $state('');
  let playMode = $state('direct_play');
  let forceTranscode = $state(false);
  let fallbackDisableMkv = $state(false);
  let fallbackDisableHevc = $state(false);
  let usingHls = $state(false);
  let hlsBaseSec = $state(0);
  let isScrubbingHls = false;
  let cleanupScrubListeners: (() => void) | null = null;
  let knownDurationSec = $state(0);
  let currentPlaySec = $state(0);
  let hlsLoadedDurationSec = $state(0);
  let embeddedTitle = $state('');
  let isBufferingLoad = $state(true);
  let loadPercent = $state(0);
  let loadSpeedBps = $state(0);
  let loadError = $state('');
  let audioTracks = $state<TrackInfo[]>([]);
  let subtitleTracks = $state<TrackInfo[]>([]);
  let externalSubs = $state<LocalSubFile[]>([]);
  let selectedAudio = $state<number | null>(null);

  // 实时统计面板指标（ffprobe + hls.js + getVideoPlaybackQuality）
  let showStats = $state(false);
  let statsTimer: any = null;
  let lastFrameCount = 0;
  let lastFrameTs = 0;
  let lastBufferedEnd = 0;
  let lastBufferedTs = 0;
  let probedVideoCodec = $state<string | null>(null);
  let probedAudioCodec = $state<string | null>(null);
  let probedWidth = $state(0);
  let probedHeight = $state(0);
  let probedContainer = $state('');
  let probedFps = $state(0);
  let probedBitrateBps = $state(0);
  let lastProgressTs = 0;
  let hwPipeline = $state('remux');

  const HW_PIPELINE_LABELS: Record<string, string> = {
    nvenc: 'NVENC',
    qsv: 'Intel QSV',
    vaapi: 'VA-API',
    amf: 'AMD AMF',
    rkmpp: 'RKMPP',
    v4l2m2m: 'V4L2',
    videotoolbox: 'VideoToolbox',
  };

  const statsDecodeInfo = $derived.by(() => {
    if (!usingHls) {
      return {
        modeText: appStore.t('player.modeDirectPlay'),
        decodeText: appStore.t('player.decodeDirect'),
        toneClass: 'text-emerald-400',
      };
    }
    const pipe = (hwPipeline || '').toLowerCase();
    if (pipe === 'remux' || (!forceTranscode && playMode === 'direct_stream_remux')) {
      const aCodec = (probedAudioCodec || '').toLowerCase();
      const audioCopied = aCodec === 'aac' || aCodec === 'mp3';
      return {
        modeText: appStore.t('player.modeRemux'),
        decodeText: audioCopied ? appStore.t('player.decodeRemuxCopy') : appStore.t('player.decodeRemuxAudio'),
        toneClass: 'text-sky-400',
      };
    }
    if (pipe && pipe !== 'software' && HW_PIPELINE_LABELS[pipe]) {
      const hw = HW_PIPELINE_LABELS[pipe];
      return {
        modeText: appStore.t('player.modeHwTranscode', { hw }),
        decodeText: appStore.t('player.decodeHw', { hw }),
        toneClass: 'text-sky-400',
      };
    }
    return {
      modeText: appStore.t('player.modeSwTranscode'),
      decodeText: appStore.t('player.decodeSw'),
      toneClass: 'text-amber-300',
    };
  });
  let liveWidth = $state(0);
  let liveHeight = $state(0);
  let liveFps = $state(0);
  let liveBitrateBps = $state(0);
  let totalFrames = $state(0);
  let droppedFrames = $state(0);
  let bufferAheadSec = $state(0);

  // 控制栏显隐、倍速与浮层状态
  let controlsVisible = $state(true);
  let settingOpen = $state(false);
  let playbackRate = $state(1);
  let activeModal = $state<'none' | 'online_sub'>('none');
  let seekFeedback = $state<{ side: 'left' | 'right'; text: string } | null>(null);

  // 自适应字幕定位与字号状态
  let computedSubFontPx = $state(20);
  let subScale = $state(1.0); // 0.8 小 | 1.0 标准 | 1.2 大 | 1.4 特大

  // 字幕系统状态（默认仅自动启用内封/同目录本地字幕，绝不自动发起在线搜索；保存到本地默认不勾选）
  let subEnabled = $state(true);
  let activeSubSource = $state<
    | { kind: 'none' }
    | { kind: 'embedded'; index: number; label: string }
    | { kind: 'external'; path: string; label: string }
    | { kind: 'vtt_text'; rawVtt: string; label: string }
  >({ kind: 'none' });
  let subOffsetSec = $state(0);
  let onlineLang = $state<'zh-cn' | 'zh-tw' | 'en' | 'ja' | 'ko' | 'all'>('zh-cn');
  let onlineQuery = $state('');
  let onlineSearching = $state(false);
  let applyingSubId = $state<string | null>(null);
  let onlineResults = $state<SubtitleCandidate[]>([]);
  let onlineError = $state('');
  let matchedMeta = $state<{ imdbId?: string | null; englishTitle?: string | null } | null>(null);
  let saveBesideVideo = $state(false);
  let localSubInput: HTMLInputElement;

  const SUB_LANG_OPTIONS: Array<{ value: 'zh-cn' | 'zh-tw' | 'en' | 'ja' | 'ko' | 'all'; label: string }> = [
    { value: 'zh-cn', label: '简体中文' },
    { value: 'zh-tw', label: '繁體中文' },
    { value: 'en', label: 'English' },
    { value: 'ja', label: '日本語' },
    { value: 'ko', label: '한국어' },
    { value: 'all', label: appStore.t('player.allLangs') },
  ];

  const displayName = $derived((title || effectivePath || path || appStore.t('player.defaultTitle')).split('/').pop() || appStore.t('player.defaultTitle'));

  function fmtTransferSpeed(bps: number): string {
    if (!bps || bps <= 0) return '0 KB/s';
    if (bps >= 1024 * 1024) return `${(bps / (1024 * 1024)).toFixed(1)} MB/s`;
    return `${Math.max(1, Math.round(bps / 1024))} KB/s`;
  }

  function fmtBitrate(bitsPerSec: number): string {
    if (!bitsPerSec || bitsPerSec <= 0) return '—';
    if (bitsPerSec >= 1_000_000) return `${(bitsPerSec / 1_000_000).toFixed(2)} Mbps`;
    return `${Math.round(bitsPerSec / 1000)} Kbps`;
  }

  function subCnPriority(text: string): number {
    const s = (text || '').toLowerCase();
    if (/(zh[-_]?cn|chs|zh[-_]?hans|简体|简中|中英|双语|\.cn\b|\bsc\b)/.test(s)) return 3;
    if (/(zh|chi|zho|cht|zh[-_]?tw|zh[-_]?hk|繁体|中文|\btc\b)/.test(s)) return 2;
    return 0;
  }

  const ICON_STATS = `<svg viewBox="0 0 24 24" width="20" height="20" fill="currentColor"><path d="M5 9.2h3V19H5V9.2zM10.6 5h2.8v14h-2.8V5zm5.6 8H19v6h-2.8v-6z"/></svg>`;
  const ICON_SUBTITLE = `<svg viewBox="0 0 24 24" width="20" height="20" fill="currentColor"><path d="M20 4H4c-1.1 0-2 .9-2 2v12c0 1.1.9 2 2 2h16c1.1 0 2-.9 2-2V6c0-1.1-.9-2-2-2zM4 12h4v2H4v-2zm10 6H4v-2h10v2zm6 0h-4v-2h4v2zm0-4H10v-2h10v2z"/></svg>`;
  const ICON_AUDIO = `<svg viewBox="0 0 24 24" width="20" height="20" fill="currentColor"><path d="M12 3v9.28a4.39 4.39 0 0 0-1.5-.28C8.01 12 6 14.01 6 16.5S8.01 21 10.5 21c2.31 0 4.2-1.75 4.45-4H15V6h4V3h-7z"/></svg>`;
  const ICON_TRANSCODE = `<svg viewBox="0 0 24 24" width="20" height="20" fill="currentColor"><path d="M19 4H5a2 2 0 0 0-2 2v12a2 2 0 0 0 2 2h14c1.1 0 2-.9 2-2V6c0-1.1-.9-2-2-2zm-8 11H9.5v-2h-2v2H6V9h1.5v2.5h2V9H11v6zm2-6h4c.55 0 1 .45 1 1v4c0 .55-.45 1-1 1h-4V9zm1.5 4.5h2v-3h-2v3z"/></svg>`;
  const ICON_BACK = `<svg viewBox="0 0 24 24" width="22" height="22" fill="currentColor"><path d="M20 11H7.83l5.59-5.59L12 4l-8 8 8 8 1.41-1.41L7.83 13H20v-2z"/></svg>`;
  const ICON_OFFSET = `<svg viewBox="0 0 24 24" width="18" height="18" fill="currentColor"><path d="M15 1H9v2h6V1zm-4 13h2V8h-2v6zm8.03-6.61 1.42-1.42c-.43-.51-.9-.99-1.41-1.41l-1.42 1.42A8.962 8.962 0 0 0 12 4c-4.97 0-9 4.03-9 9s4.02 9 9 9 9-4.03 9-9c0-2.12-.74-4.07-1.97-5.61zM12 20c-3.87 0-7-3.13-7-7s3.13-7 7-7 7 3.13 7 7-3.13 7-7 7z"/></svg>`;
  const ICON_SIZE = `<svg viewBox="0 0 24 24" width="18" height="18" fill="currentColor"><path d="M9 4v3h5v12h3V7h5V4H9zm-6 8h3v7h3v-7h3V9H3v3z"/></svg>`;
  const ICON_SEARCH = `<svg viewBox="0 0 24 24" width="18" height="18" fill="currentColor"><path d="M15.5 14h-.79l-.28-.27A6.471 6.471 0 0 0 16 9.5 6.5 6.5 0 1 0 9.5 16c1.61 0 3.09-.59 4.23-1.57l.27.28v.79l5 4.99L20.49 19l-4.99-5zm-6 0C7.01 14 5 11.99 5 9.5S7.01 5 9.5 5 14 7.01 14 9.5 11.99 14 9.5 14z"/></svg>`;
  const ICON_UPLOAD = `<svg viewBox="0 0 24 24" width="18" height="18" fill="currentColor"><path d="M9 16h6v-6h4l-7-7-7 7h4v6zm-4 2h14v2H5v-2z"/></svg>`;
  const ICON_TRACK = `<svg viewBox="0 0 24 24" width="18" height="18" fill="currentColor"><path d="M4 10h12v2H4v-2zm0-4h12v2H4V6zm0 8h8v2H4v-2zm10 0v6l5-3-5-3z"/></svg>`;

  function detectMediaCaps(): { hevcOk: boolean; mkvOk: boolean } {
    if (typeof document === 'undefined') return { hevcOk: false, mkvOk: false };
    const v = document.createElement('video');
    const hevcSupported =
      !fallbackDisableHevc &&
      Boolean(
        v.canPlayType('video/mp4; codecs="hvc1.1.6.L93.B0"') === 'probably' ||
          v.canPlayType('video/mp4; codecs="hev1.1.6.L93.B0"') === 'probably' ||
          (typeof MediaSource !== 'undefined' &&
            MediaSource.isTypeSupported('video/mp4; codecs="hvc1.1.6.L93.B0"'))
      );
    const mkvSupported =
      !fallbackDisableMkv &&
      Boolean(v.canPlayType('video/x-matroska; codecs="avc1.42E01E, mp4a.40.2"'));
    return { hevcOk: hevcSupported, mkvOk: mkvSupported };
  }

  const isAudioOnlyFile = $derived(/\.(mp3|flac|wav|ogg|m4a|aac|opus|wma|ape|alac)$/i.test(effectivePath || path || ''));

  function fmtClock(sec: number): string {
    const s = Math.max(0, Math.floor(sec || 0));
    const h = Math.floor(s / 3600);
    const m = Math.floor((s % 3600) / 60);
    const r = s % 60;
    if (h > 0) return `${h}:${String(m).padStart(2, '0')}:${String(r).padStart(2, '0')}`;
    return `${String(m).padStart(2, '0')}:${String(r).padStart(2, '0')}`;
  }

  function makeVttBlobUrl(vttText: string): string {
    const url = URL.createObjectURL(new Blob([vttText], { type: 'text/vtt;charset=utf-8' }));
    blobUrls.push(url);
    return url;
  }

  function shiftVttText(vtt: string, shiftSec: number): string {
    if (Math.abs(shiftSec) < 0.01) return vtt;
    const delta = Math.round(shiftSec * 1000);
    return vtt.replace(/(\d{2}):(\d{2}):(\d{2})([.,])(\d{3})/g, (_, h, m, s, sep, ms) => {
      const tot = Math.max(0, Number(h) * 3600000 + Number(m) * 60000 + Number(s) * 1000 + Number(ms) + delta);
      const hh = String(Math.floor(tot / 3600000)).padStart(2, '0');
      const mm = String(Math.floor((tot % 3600000) / 60000)).padStart(2, '0');
      const ss = String(Math.floor((tot % 60000) / 1000)).padStart(2, '0');
      const mmm = String(tot % 1000).padStart(3, '0');
      return `${hh}:${mm}:${ss}${sep}${mmm}`;
    });
  }

  function srtToVtt(raw: string): string {
    const norm = raw.replace(/\r\n/g, '\n').replace(/\r/g, '\n');
    if (norm.trimStart().startsWith('WEBVTT')) return norm;
    return `WEBVTT\n\n${norm.replace(/(\d{2}:\d{2}:\d{2}),(\d{3})/g, '$1.$2')}`;
  }

  function computeVideoBox() {
    if (!container) return;
    const cw = container.clientWidth || window.innerWidth;
    const ch = container.clientHeight || window.innerHeight;
    const video = art?.video;

    let aspect: number | null = null;
    if (video?.videoWidth && video?.videoHeight) {
      aspect = video.videoWidth / video.videoHeight;
    }
    if (!aspect || cw <= 0 || ch <= 0) {
      return { cw, ch, left: 0, top: 0, width: cw, height: ch };
    }

    const containerAspect = cw / ch;
    let width = cw;
    let height = ch;
    if (containerAspect > aspect) {
      height = ch;
      width = ch * aspect;
    } else {
      width = cw;
      height = cw / aspect;
    }
    const left = Math.max(0, (cw - width) / 2);
    const top = Math.max(0, (ch - height) / 2);
    return { cw, ch, left, top, width, height };
  }

  function updateSubtitleLayout() {
    const box = computeVideoBox();
    if (!art || !box) return;

    const basePx = Math.max(
      13,
      Math.min(34, Math.min(box.height * 0.036, box.width * 0.042))
    );
    const fontPx = Math.max(11, Math.min(46, Math.round(basePx * subScale)));
    computedSubFontPx = fontPx;

    const letterboxBottom = Math.max(0, box.ch - (box.top + box.height));
    const inMovieInset = Math.max(10, Math.min(44, Math.round(box.height * 0.055)));
    const movieSubBottom = Math.round(letterboxBottom + inMovieInset);
    const controlClearance = controlsVisible ? 68 : 0;
    const finalBottom = Math.max(movieSubBottom, controlClearance);
    const sidePad = Math.round(box.left + 16);

    art.subtitle.style({
      fontSize: `${fontPx}px`,
      bottom: `${finalBottom}px`,
      paddingLeft: `${sidePad}px`,
      paddingRight: `${sidePad}px`,
      lineHeight: '1.38',
      textAlign: 'center',
      color: '#ffffff',
      textShadow: '0 2px 6px rgba(0,0,0,0.95), 0 0 2px rgba(0,0,0,0.95)',
      transition: 'bottom 0.18s ease, font-size 0.15s ease',
    });
  }

  function currentSubSummary(): string {
    if (!subEnabled || activeSubSource.kind === 'none') return appStore.t('player.off');
    return activeSubSource.label.length > 10
      ? `${activeSubSource.label.slice(0, 10)}…`
      : activeSubSource.label;
  }

  function currentScaleLabel(): string {
    if (subScale < 0.9) return appStore.t('player.sizeSmall');
    if (subScale > 1.3) return appStore.t('player.sizeXLarge');
    if (subScale > 1.1) return appStore.t('player.sizeLarge');
    return appStore.t('player.sizeNormal');
  }

  function currentOffsetLabel(): string {
    return `${subOffsetSec > 0 ? `+${subOffsetSec}` : subOffsetSec}s`;
  }

  function buildSubtitleSetting(): any {
    const trackSelector: any[] = [
      {
        html: appStore.t('player.subOff'),
        value: 'off',
        default: !subEnabled || activeSubSource.kind === 'none',
      },
    ];

    for (const s of externalSubs) {
      const isCur = subEnabled && activeSubSource.kind === 'external' && activeSubSource.path === s.path;
      trackSelector.push({
        html: s.name,
        tooltip: s.format.toUpperCase(),
        default: isCur,
        value: `ext:${s.path}`,
      });
    }
    for (const t of subtitleTracks) {
      const isCur = subEnabled && activeSubSource.kind === 'embedded' && activeSubSource.index === t.index;
      trackSelector.push({
        html: t.title || t.language || appStore.t('player.embeddedTrack', { index: t.index }),
        tooltip: t.codec.toUpperCase(),
        default: isCur,
        value: `emb:${t.index}`,
      });
    }
    if (activeSubSource.kind === 'vtt_text') {
      trackSelector.push({
        html: activeSubSource.label,
        tooltip: appStore.t('player.loadedTag'),
        default: subEnabled,
        value: 'vtt:current',
      });
    }

    const sizeSelector = [
      { html: appStore.t('player.sizeSmallOpt'), value: 0.8, default: Math.abs(subScale - 0.8) < 0.05 },
      { html: appStore.t('player.sizeNormalOpt'), value: 1.0, default: Math.abs(subScale - 1.0) < 0.05 },
      { html: appStore.t('player.sizeLargeOpt'), value: 1.2, default: Math.abs(subScale - 1.2) < 0.05 },
      { html: appStore.t('player.sizeXLargeOpt'), value: 1.4, default: Math.abs(subScale - 1.4) < 0.05 },
    ];

    return {
      name: 'korafs-sub',
      width: 260,
      html: appStore.t('player.subtitle'),
      icon: ICON_SUBTITLE,
      tooltip: currentSubSummary(),
      selector: [
        {
          name: 'korafs-sub-toggle',
          html: appStore.t('player.showSub'),
          icon: ICON_SUBTITLE,
          switch: subEnabled,
          tooltip: subEnabled ? appStore.t('player.on') : appStore.t('player.offShort'),
          onSwitch: async (item: any) => {
            const next = !item.switch;
            subEnabled = next;
            await applyActiveSubtitle();
            item.tooltip = next ? appStore.t('player.on') : appStore.t('player.offShort');
            const root = art?.setting.find('korafs-sub');
            if (root) root.tooltip = currentSubSummary();
            return next;
          },
        },
        {
          name: 'korafs-sub-track',
          width: 260,
          html: appStore.t('player.subTrack'),
          icon: ICON_TRACK,
          tooltip: currentSubSummary(),
          selector: trackSelector,
          onSelect: async (item: any) => {
            const val = String(item.value || '');
            if (val.startsWith('ext:')) {
              const found = externalSubs.find((x) => `ext:${x.path}` === val);
              if (found) await selectExternalSub(found, false);
            } else if (val.startsWith('emb:')) {
              const idx = Number(val.slice(4));
              const found = subtitleTracks.find((x) => x.index === idx);
              if (found) await selectEmbeddedSub(found, false);
            } else if (val === 'vtt:current') {
              subEnabled = true;
              await applyActiveSubtitle();
            } else {
              await disableSub(false);
            }
            const toggleItem = art?.setting.find('korafs-sub-toggle');
            if (toggleItem) {
              toggleItem.switch = subEnabled;
              toggleItem.tooltip = subEnabled ? appStore.t('player.on') : appStore.t('player.offShort');
            }
            const root = art?.setting.find('korafs-sub');
            if (root) root.tooltip = currentSubSummary();
            return currentSubSummary();
          },
        },
        {
          name: 'korafs-sub-online',
          html: appStore.t('player.onlineSubBtn'),
          icon: ICON_SEARCH,
          tooltip: onlineResults.length ? appStore.t('player.countItems', { count: onlineResults.length }) : appStore.t('player.clickSearch'),
          onClick: () => {
            if (art) art.setting.show = false;
            activeModal = 'online_sub';
            if (onlineResults.length === 0 && !onlineSearching) searchOnlineSubtitles(false);
          },
        },
        {
          name: 'korafs-sub-local',
          html: appStore.t('player.importLocalSub'),
          icon: ICON_UPLOAD,
          tooltip: 'SRT/ASS',
          onClick: () => {
            if (art) art.setting.show = false;
            localSubInput?.click();
          },
        },
        {
          name: 'korafs-sub-offset',
          html: appStore.t('player.subOffset'),
          icon: ICON_OFFSET,
          tooltip: currentOffsetLabel(),
          range: [subOffsetSec, -15, 15, 0.1],
          onChange: (item: any) => {
            subOffsetSec = Math.round(Number(item.range[0]) * 10) / 10;
            return currentOffsetLabel();
          },
          onRange: async (item: any) => {
            subOffsetSec = Math.round(Number(item.range[0]) * 10) / 10;
            await applyActiveSubtitle();
            return currentOffsetLabel();
          },
        },
        {
          name: 'korafs-sub-size',
          html: appStore.t('player.subSize'),
          icon: ICON_SIZE,
          tooltip: currentScaleLabel(),
          selector: sizeSelector,
          onSelect: (item: any) => {
            subScale = Number(item.value) || 1.0;
            updateSubtitleLayout();
            return currentScaleLabel();
          },
        },
      ],
    };
  }

  function buildAudioSetting(): any {
    const curTrack = audioTracks.find((t, i) => selectedAudio === t.index || (selectedAudio === null && i === 0));
    const curLabel = curTrack
      ? curTrack.title || curTrack.language || appStore.t('player.audioTrackIdx', { index: curTrack.index })
      : appStore.t('player.audioDefault');

    const selector = audioTracks.length > 0
      ? audioTracks.map((t, i) => ({
          html: `${t.title || t.language || appStore.t('player.audioTrackIdx', { index: t.index })} (${t.codec.toUpperCase()})`,
          value: t.index,
          default: selectedAudio === t.index || (selectedAudio === null && i === 0),
        }))
      : [{ html: appStore.t('player.audioDefaultTrack'), value: -1, default: true }];

    return {
      name: 'korafs-audio',
      width: 260,
      html: appStore.t('player.audio'),
      icon: ICON_AUDIO,
      tooltip: curLabel,
      selector,
      onSelect: (item: any) => {
        const nextIdx = Number(item.value);
        if (nextIdx >= 0 && nextIdx !== selectedAudio) {
          selectedAudio = nextIdx;
          if (art) art.setting.show = false;
          initPlayback((art?.currentTime || 0) + hlsBaseSec);
        }
        return item.html;
      },
    };
  }

  function buildTranscodeSetting(): any {
    const modeName = forceTranscode
      ? appStore.t('player.modeTranscode')
      : playMode === 'direct_play'
        ? appStore.t('player.modeDirect')
        : appStore.t('player.modeRemux');
    return {
      name: 'korafs-transcode',
      width: 256,
      html: appStore.t('player.transcodeMode'),
      icon: ICON_TRANSCODE,
      tooltip: modeName,
      selector: [
        { html: appStore.t('player.modeDirectDesc'), value: 'auto', default: !forceTranscode },
        { html: appStore.t('player.modeTranscodeDesc'), value: 'transcode', default: forceTranscode },
      ],
      onSelect: (item: any) => {
        const next = item.value === 'transcode';
        if (next !== forceTranscode) {
          forceTranscode = next;
          if (art) art.setting.show = false;
          initPlayback((art?.currentTime || 0) + hlsBaseSec);
        }
        return next ? appStore.t('player.modeTranscode') : appStore.t('player.modeDirect');
      },
    };
  }

  function buildStatsSetting(): any {
    return {
      name: 'korafs-stats',
      html: appStore.t('player.stats'),
      icon: ICON_STATS,
      switch: showStats,
      tooltip: showStats ? appStore.t('player.on') : appStore.t('player.offShort'),
      onSwitch: (item: any) => {
        const next = !item.switch;
        showStats = next;
        item.tooltip = next ? '开' : '关';
        sampleLivePlaybackStats();
        return next;
      },
    };
  }

  function refreshStatsSetting() {
    if (!art) return;
    art.setting.update(buildStatsSetting());
  }

  function buildAllSettings(): any[] {
    return [buildSubtitleSetting(), buildAudioSetting(), buildTranscodeSetting(), buildStatsSetting()];
  }

  function sampleLivePlaybackStats() {
    const video = art?.video as HTMLVideoElement | undefined;
    if (!video) return;
    if (video.videoWidth > 0) liveWidth = video.videoWidth;
    if (video.videoHeight > 0) liveHeight = video.videoHeight;

    const now = performance.now();
    if (typeof video.getVideoPlaybackQuality === 'function') {
      const q = video.getVideoPlaybackQuality();
      totalFrames = q.totalVideoFrames || 0;
      droppedFrames = q.droppedVideoFrames || 0;
      if (lastFrameTs > 0 && now > lastFrameTs + 300) {
        const df = Math.max(0, totalFrames - lastFrameCount);
        const dt = (now - lastFrameTs) / 1000;
        if (df > 0) {
          liveFps = Math.round((df / dt) * 10) / 10;
        }
      }
      lastFrameCount = totalFrames;
      lastFrameTs = now;
    }

    const ct = video.currentTime || 0;
    let bufEnd = ct;
    for (let i = 0; i < video.buffered.length; i++) {
      const s = video.buffered.start(i);
      const e = video.buffered.end(i);
      if (ct >= s - 0.5 && ct <= e + 0.5) {
        bufEnd = Math.max(bufEnd, e);
      }
    }
    bufferAheadSec = Math.max(0, bufEnd - ct);

    if (!usingHls) {
      const dtBuf = lastBufferedTs > 0 ? (now - lastBufferedTs) / 1000 : 0;
      const dBufSec = bufEnd - lastBufferedEnd;
      if (dtBuf >= 0.2 && dBufSec > 0.02) {
        const refBps = probedBitrateBps > 0 ? probedBitrateBps : 4_000_000;
        const estBytesPerSec = Math.round((dBufSec * (refBps / 8)) / dtBuf);
        if (estBytesPerSec > 0) {
          loadSpeedBps = loadSpeedBps > 0 ? Math.round(loadSpeedBps * 0.4 + estBytesPerSec * 0.6) : estBytesPerSec;
          lastProgressTs = now;
        }
      }
      lastBufferedEnd = bufEnd;
      lastBufferedTs = now;
    }

    if (hls && Number.isFinite((hls as any).bandwidthEstimate) && (hls as any).bandwidthEstimate > 0) {
      liveBitrateBps = Math.round((hls as any).bandwidthEstimate);
    } else if (probedBitrateBps > 0 && liveBitrateBps === 0) {
      liveBitrateBps = probedBitrateBps;
    }
  }

  function refreshSubSetting() {
    if (!art) return;
    art.setting.update(buildSubtitleSetting());
  }

  function syncNativeVideoTrack(url: string | null, label: string) {
    const video = art?.video;
    if (!video) return;
    video.querySelectorAll('track[data-korafs-track]').forEach((el) => el.remove());
    if (!url) return;
    const track = document.createElement('track');
    track.setAttribute('data-korafs-track', '1');
    track.kind = 'subtitles';
    track.srclang = 'zh-CN';
    track.label = label || appStore.t('player.zhSub');
    track.src = url;
    track.default = true;
    video.appendChild(track);
    if (track.track) {
      track.track.mode = 'hidden';
    }
  }

  async function applyActiveSubtitle() {
    if (!art) return;
    if (!subEnabled || activeSubSource.kind === 'none') {
      art.subtitle.show = false;
      syncNativeVideoTrack(null, '');
      return;
    }
    art.subtitle.show = true;
    updateSubtitleLayout();

    if (activeSubSource.kind === 'embedded') {
      const m = effectiveMount || mount;
      const p = effectivePath || path;
      const url = `/api/v1/media/subtitle/extract?mount=${encodeURIComponent(m)}&path=${encodeURIComponent(p)}&index=${activeSubSource.index}&shift=${subOffsetSec}`;
      await art.subtitle.switch(url, { name: activeSubSource.label, type: 'vtt', escape: false });
      syncNativeVideoTrack(url, activeSubSource.label);
    } else if (activeSubSource.kind === 'external') {
      const m = effectiveMount || mount;
      const url = `/api/v1/media/subtitle/file?mount=${encodeURIComponent(m)}&path=${encodeURIComponent(activeSubSource.path)}&shift=${subOffsetSec}&vtt=true`;
      await art.subtitle.switch(url, { name: activeSubSource.label, type: 'vtt', escape: false });
      syncNativeVideoTrack(url, activeSubSource.label);
    } else if (activeSubSource.kind === 'vtt_text') {
      const shifted = shiftVttText(activeSubSource.rawVtt, subOffsetSec);
      const url = makeVttBlobUrl(shifted);
      await art.subtitle.switch(url, { name: activeSubSource.label, type: 'vtt', escape: false });
      syncNativeVideoTrack(url, activeSubSource.label);
    }
  }

  async function selectEmbeddedSub(t: TrackInfo, syncMenu = true) {
    subEnabled = true;
    activeSubSource = { kind: 'embedded', index: t.index, label: `${t.language || appStore.t('player.embeddedTag')} (${t.codec})` };
    await applyActiveSubtitle();
    if (syncMenu) refreshSubSetting();
  }

  async function selectExternalSub(s: LocalSubFile, syncMenu = true) {
    subEnabled = true;
    activeSubSource = { kind: 'external', path: s.path, label: s.name };
    await applyActiveSubtitle();
    if (syncMenu) refreshSubSetting();
  }

  async function disableSub(syncMenu = true) {
    subEnabled = false;
    activeSubSource = { kind: 'none' };
    await applyActiveSubtitle();
    if (syncMenu) refreshSubSetting();
  }

  async function searchOnlineSubtitles(autoMode = false) {
    onlineSearching = true;
    if (!autoMode) onlineError = '';
    try {
      const m = effectiveMount || mount;
      const p = effectivePath || path;
      const params = new URLSearchParams({
        filename: displayName,
        lang: autoMode ? 'zh-cn' : onlineLang,
      });
      if (onlineQuery.trim()) params.set('q', onlineQuery.trim());
      if (embeddedTitle.trim()) params.set('embedded_title', embeddedTitle.trim());
      if (m && p) {
        params.set('mount', m);
        params.set('path', p);
      }
      const res = await api<{
        query: { parsed_title: string; imdb_id?: string | null; english_title?: string | null; os_moviehash?: string | null; file_hash?: string | null };
        items: SubtitleCandidate[];
      }>(`/media/subtitle/search?${params.toString()}`);

      if (!onlineQuery.trim() && res.query?.parsed_title) {
        onlineQuery = res.query.parsed_title;
      }
      matchedMeta =
        res.query?.imdb_id || res.query?.english_title || res.query?.os_moviehash || res.query?.file_hash
          ? {
              imdbId: res.query.imdb_id || (res.query.os_moviehash || res.query.file_hash ? appStore.t('player.fingerprint') : null),
              englishTitle: res.query.english_title || res.query.parsed_title,
            }
          : null;
      onlineResults = res.items || [];
      if (autoMode && activeSubSource.kind === 'none' && onlineResults.length > 0) {
        const best =
          onlineResults.find((x) => subCnPriority(`${x.lang} ${x.title}`) >= 2 && x.score >= 85) ||
          onlineResults.find((x) => subCnPriority(`${x.lang} ${x.title}`) >= 2) ||
          (onlineResults[0].score >= 98 ? onlineResults[0] : null);
        if (best) {
          await applyOnlineSubtitle(best, true);
        }
      } else if (!autoMode && onlineResults.length === 0) {
        onlineError = appStore.t('player.onlineNoMatch');
      }
      refreshSubSetting();
    } catch (err: any) {
      if (!autoMode) onlineError = err?.message || appStore.t('player.onlineSearchFail');
    } finally {
      onlineSearching = false;
    }
  }

  async function applyOnlineSubtitle(item: SubtitleCandidate, quiet = false) {
    onlineError = '';
    applyingSubId = item.id;
    try {
      const m = effectiveMount || mount;
      const p = effectivePath || path;
      const res = await api<{ saved_path: string | null; format: string; vtt_content: string }>('/media/subtitle/apply', {
        method: 'POST',
        body: JSON.stringify({
          download_url: item.download_url,
          mount: m,
          video_path: p,
          lang: item.lang,
          format: item.format,
          save_beside_video: saveBesideVideo && Boolean(m && p),
          shift: subOffsetSec,
        }),
      });
      subEnabled = true;
      activeSubSource = { kind: 'vtt_text', rawVtt: res.vtt_content, label: item.title };
      await applyActiveSubtitle();
      if (res.saved_path) {
        const fname = res.saved_path.split('/').pop() || res.saved_path;
        if (!externalSubs.some((e) => e.path === res.saved_path)) {
          externalSubs = [...externalSubs, { name: fname, path: res.saved_path, format: res.format }];
        }
      }
      refreshSubSetting();
      if (art) art.notice.show = quiet ? appStore.t('player.subAutoMatched', { title: item.title }) : appStore.t('player.subSwitched', { title: item.title });
      if (!quiet) activeModal = 'none';
    } catch (err: any) {
      if (!quiet) onlineError = err?.message || appStore.t('player.subDownloadFail');
    } finally {
      applyingSubId = null;
    }
  }

  async function onLocalSubUpload(e: Event) {
    const file = (e.target as HTMLInputElement).files?.[0];
    if (!file) return;
    const buf = await file.arrayBuffer();
    let text = new TextDecoder('utf-8', { fatal: false }).decode(buf);
    if (text.includes('\uFFFD')) {
      try {
        text = new TextDecoder('gb18030').decode(buf);
      } catch {
        // 保持 UTF-8 文本
      }
    }
    const vtt = srtToVtt(text);
    subEnabled = true;
    activeSubSource = { kind: 'vtt_text', rawVtt: vtt, label: file.name };
    await applyActiveSubtitle();
    refreshSubSetting();
    if (art) art.notice.show = appStore.t('player.localSubLoaded', { name: file.name });
  }

  function setSpeed(rate: number) {
    playbackRate = rate;
    if (art) {
      art.playbackRate = rate;
      art.notice.show = appStore.t('player.speedNotice', { rate });
    }
  }

  function triggerDoubleSeek(dir: 'left' | 'right') {
    if (!art) return;
    const delta = dir === 'left' ? -10 : 10;
    art.currentTime = Math.max(0, Math.min(art.duration || 999999, art.currentTime + delta));
    seekFeedback = { side: dir, text: dir === 'left' ? appStore.t('player.secNeg10') : appStore.t('player.secPos10') };
    clearTimeout(seekFeedbackTimer);
    seekFeedbackTimer = setTimeout(() => (seekFeedback = null), 650);
  }

  function mountNativeBackButton(player: Artplayer) {
    const host = (player as any)?.template?.$player as HTMLElement | undefined;
    if (!host) return;
    const existing = host.querySelector('.korafs-native-back');
    if (existing) existing.remove();

    const btn = document.createElement('button');
    btn.type = 'button';
    btn.className = 'korafs-native-back';
    btn.title = appStore.t('player.backEsc');
    btn.innerHTML = `<span class="art-icon">${ICON_BACK}</span>`;
    btn.addEventListener('touchstart', (e) => e.stopPropagation(), { passive: true });
    btn.addEventListener('touchend', (e) => e.stopPropagation());
    btn.addEventListener('click', (e) => {
      e.stopPropagation();
      if (player.fullscreen) {
        player.fullscreen = false;
        return;
      }
      handleClose();
    });
    host.appendChild(btn);
    const bufOv = document.querySelector('[data-korafs-buffer-overlay]');
    if (bufOv && bufOv.parentElement !== host) {
      host.appendChild(bufOv);
    }
  }

  function portalToPlayer(node: HTMLElement) {
    const host = (art as any)?.template?.$player as HTMLElement | undefined;
    if (host) {
      host.classList.add('korafs-modal-open');
      host.appendChild(node);
    }
    return {
      destroy() {
        host?.classList.remove('korafs-modal-open');
        node.remove();
      },
    };
  }

  function portalOverlayToPlayer(node: HTMLElement) {
    const host = (art as any)?.template?.$player as HTMLElement | undefined;
    if (host) host.appendChild(node);
    return {
      destroy() {
        node.remove();
      },
    };
  }

  let bufferTicker: any = null;
  let lastHlsFragLoaded = 0;
  let lastHlsFragTs = 0;
  let seekStartTotalBuf = 0;
  let bufferStallStartedAt = 0;
  let seekNotice = $state('');
  let seekNoticeTimer: any = null;

  function showPlayerNotice(msg: string) {
    seekNotice = msg;
    clearTimeout(seekNoticeTimer);
    seekNoticeTimer = setTimeout(() => { seekNotice = ''; }, 3200);
  }

  function computeRealBufferAhead(v: HTMLVideoElement): { ahead: number; total: number } {
    const ct = v.currentTime || 0;
    let ahead = 0;
    let total = 0;
    let nearSeekAhead = 0;
    for (let i = 0; i < v.buffered.length; i++) {
      const s = v.buffered.start(i);
      const e = v.buffered.end(i);
      total += Math.max(0, e - s);
      if (ct >= s - 0.5 && ct <= e + 0.35) {
        ahead = Math.max(ahead, e - ct);
      } else if (v.seeking && s >= ct - 0.5 && s <= ct + 5.0 && e > s) {
        // 手动拖动进度条时允许对齐附近关键帧（最多 5 秒内），真实反映目标区间已缓冲时长
        nearSeekAhead = Math.max(nearSeekAhead, e - s);
      }
    }
    return { ahead: ahead > 0 ? ahead : nearSeekAhead, total };
  }

  function computeRealBufferPct(v: HTMLVideoElement, ahead: number, totalBufSec = 0): number {
    if (v.readyState >= 3) return 100;
    const dur = Number.isFinite(v.duration) && v.duration > 0 ? v.duration : knownDurationSec;
    const remain = dur > 0 ? Math.max(0.25, dur - (v.currentTime || 0)) : 2.0;
    const targetBuf = Math.min(2.0, remain);
    let effectiveAhead = ahead;
    if (effectiveAhead <= 0 && v.seeking && totalBufSec > seekStartTotalBuf + 0.05) {
      effectiveAhead = totalBufSec - seekStartTotalBuf;
    }
    if (effectiveAhead <= 0) {
      return v.readyState === 2 ? 60 : 0;
    }
    const rawPct = Math.min(99, Math.max(1, Math.round((effectiveAhead / targetBuf) * 99)));
    return v.readyState === 2 ? Math.max(60, rawPct) : rawPct;
  }

  function stopBufferTicker() {
    if (bufferTicker) {
      clearInterval(bufferTicker);
      bufferTicker = null;
    }
    bufferStallStartedAt = 0;
  }

  function startBufferTicker() {
    if (bufferTicker) return;
    bufferStallStartedAt = performance.now();
    bufferTicker = setInterval(() => {
      if (!isBufferingLoad) {
        stopBufferTicker();
        return;
      }
      const v = art?.video as HTMLVideoElement | undefined;
      if (v) {
        const { ahead, total } = computeRealBufferAhead(v);
        bufferAheadSec = ahead;
        const now = performance.now();
        if (ahead > 0) {
          const realPct = computeRealBufferPct(v, ahead, total);
          loadPercent = realPct;
        }
        if (!usingHls) {
          const dtBuf = lastBufferedTs > 0 ? (now - lastBufferedTs) / 1000 : 0;
          const dBufSec = total - lastBufferedEnd;
          if (dtBuf >= 0.2 && dBufSec > 0.02) {
            const refBps = probedBitrateBps > 0 ? probedBitrateBps : 4_000_000;
            const estBps = Math.round((dBufSec * (refBps / 8)) / dtBuf);
            if (estBps > 0) {
              loadSpeedBps = loadSpeedBps > 0 ? Math.round(loadSpeedBps * 0.4 + estBps * 0.6) : estBps;
              lastProgressTs = now;
            }
          }
          lastBufferedEnd = total;
          lastBufferedTs = now;
        }
        if (now - lastProgressTs > 2500 && loadSpeedBps > 0 && ahead <= 0) {
          loadSpeedBps = 0;
        }
        if (isDestroyed) {
          stopBufferTicker();
          return;
        }

      }
    }, 150);
  }

  async function initPlayback(startSec = 0) {
    if (isDestroyed) return;
    const myGen = ++playGeneration;
    loadError = '';
    isBufferingLoad = true;
    loadPercent = 0;
    loadSpeedBps = 0;
    lastHlsFragLoaded = 0;
    lastHlsFragTs = 0;
    lastFrameCount = 0;
    lastFrameTs = 0;
    lastBufferedEnd = 0;
    lastBufferedTs = performance.now();
    stopBufferTicker();
    await stopSession();
    if (myGen !== playGeneration) return;
    startBufferTicker();

    try {
      const caps = detectMediaCaps();
      const capQs = `&hevc_ok=${caps.hevcOk ? 'true' : 'false'}&mkv_ok=${caps.mkvOk ? 'true' : 'false'}`;
      const canFastDirectPlay =
        !forceTranscode &&
        !fallbackDisableHevc &&
        !fallbackDisableMkv &&
        selectedAudio === null &&
        startSec === 0 &&
        /\.(mp4|m4v|webm|mov)$/i.test(path);

      const applyProbeMeta = (probe: any) => {
        audioTracks = probe.info?.audio_tracks || [];
        subtitleTracks = probe.info?.subtitle_tracks || [];
        externalSubs = probe.external_subtitles || [];
        knownDurationSec = Number(probe.info?.duration_sec || 0);
        probedContainer = (probe.info?.container || '').split(',')[0].toUpperCase();
        probedVideoCodec = probe.info?.video_codec || null;
        probedAudioCodec = probe.info?.audio_codec || audioTracks[0]?.codec || null;
        probedWidth = Number(probe.info?.width || 0);
        probedHeight = Number(probe.info?.height || 0);
        probedFps = Number(probe.info?.fps || 0);
        probedBitrateBps = Number(probe.info?.bit_rate || 0);
        liveWidth = probedWidth;
        liveHeight = probedHeight;
        liveFps = probedFps;
        liveBitrateBps = probedBitrateBps;
        hwPipeline = probe.hw_pipeline || 'remux';
        embeddedTitle = probe.info?.title || '';

        // 默认仅自动选择视频自带的内封或同目录本地字幕（简中优先），绝不自动发起在线搜索
        if (activeSubSource.kind === 'none') {
          const bestExt = [...externalSubs].sort((a, b) => subCnPriority(b.name) - subCnPriority(a.name))[0];
          const bestEmb = [...subtitleTracks].sort(
            (a, b) => subCnPriority(`${b.language} ${b.title}`) - subCnPriority(`${a.language} ${a.title}`)
          )[0];
          const extScore = bestExt ? subCnPriority(bestExt.name) : -1;
          const embScore = bestEmb ? subCnPriority(`${bestEmb.language} ${bestEmb.title}`) : -1;

          if (bestExt && extScore >= embScore) {
            subEnabled = true;
            activeSubSource = { kind: 'external', path: bestExt.path, label: bestExt.name };
          } else if (bestEmb) {
            subEnabled = true;
            activeSubSource = { kind: 'embedded', index: bestEmb.index, label: `${bestEmb.language || appStore.t('player.embeddedTag')} (${bestEmb.codec})` };
          }
        }
      };

      let probe: any = null;
      let directUrl = '';
      let useHls = false;

      if (canFastDirectPlay) {
        // 原生直播极速起播：MP4/WebM/MOV 零等待直接建连播放，/media/probe 在后台并行获取元数据与字幕
        effectiveMount = mount;
        effectivePath = path;
        directUrl = `/api/v1/fs/raw?mount=${encodeURIComponent(mount)}&path=${encodeURIComponent(path)}`;
        playMode = 'direct_play';
        useHls = false;
        usingHls = false;
        currentPlaySec = 0;
        hlsLoadedDurationSec = 0;
        hlsBaseSec = 0;

        void api<any>(
          `/media/probe?mount=${encodeURIComponent(mount)}&path=${encodeURIComponent(path)}${capQs}`
        )
          .then((p) => {
            if (myGen !== playGeneration) return;
            applyProbeMeta(p);
            const needTranscode = p.play_mode && p.play_mode !== 'direct_play';
            const vEl = art?.video;
            const alreadyPlayingDirect = Boolean(vEl && vEl.readyState >= 2 && vEl.videoWidth > 0);
            const firstAudioCodec = String(p.info?.audio_tracks?.[0]?.codec || '').toLowerCase();
            const audioNativeOk = !firstAudioCodec || ['aac', 'mp3', 'opus', 'flac', 'vorbis'].includes(firstAudioCodec);
            if (needTranscode && art && !(alreadyPlayingDirect && audioNativeOk && p.play_mode === 'direct_stream_remux')) {
              fallbackDisableHevc = p.play_mode.includes('transcode');
              forceTranscode = p.play_mode.includes('transcode');
              initPlayback(art.currentTime || 0);
              return;
            }
            if (art) {
              for (const s of buildAllSettings()) {
                art.setting.update(s);
              }
              if (subEnabled && activeSubSource.kind !== 'none') {
                void applyActiveSubtitle();
              }
            }
          })
          .catch(() => {});
      } else {
        effectiveMount = mount;
        effectivePath = path;
        probe = await api<any>(
          `/media/probe?mount=${encodeURIComponent(mount)}&path=${encodeURIComponent(path)}${capQs}${selectedAudio !== null ? `&audio_index=${selectedAudio}` : ''}`
        );
        directUrl = `/api/v1/fs/raw?mount=${encodeURIComponent(mount)}&path=${encodeURIComponent(path)}`;
        if (myGen !== playGeneration) return;

        applyProbeMeta(probe);
        currentPlaySec = 0;
        hlsLoadedDurationSec = 0;
        playMode = forceTranscode ? 'software_transcode' : probe.play_mode || 'direct_play';
        useHls = forceTranscode || playMode !== 'direct_play';
        usingHls = useHls;
        hlsBaseSec = useHls ? startSec : 0;
      }

      let playUrl = directUrl;

      if (useHls) {
        const curAudio = audioTracks.find((t, i) => selectedAudio === t.index || (selectedAudio === null && i === 0));
        const started = await api<{ session_id: string; playlist_url: string; pipeline?: string }>('/media/hls/start', {
          method: 'POST',
          body: JSON.stringify({
            mount: effectiveMount,
            path: effectivePath,
            start_sec: startSec,
            audio_index: selectedAudio,
            force_transcode: forceTranscode || playMode.includes('transcode'),
            video_codec: probe?.info?.video_codec || null,
            audio_codec: curAudio?.codec || null,
          }),
        });
        if (myGen !== playGeneration) {
          fetch(`/api/v1/media/hls/${started.session_id}`, { method: 'DELETE', credentials: 'include', keepalive: true }).catch(() => {});
          return;
        }
        if (started.pipeline) hwPipeline = started.pipeline;
        hlsSessionId = started.session_id;
        playUrl = started.playlist_url;
        heartbeatTimer = setInterval(
          () => hlsSessionId && api(`/media/hls/${hlsSessionId}/heartbeat`, { method: 'POST' }).catch(() => {}),
          4000
        );
      }

      if (myGen !== playGeneration) return;
      if (art) {
        try { art.destroy(); } catch {}
        art = null;
      }
      if (container) container.innerHTML = '';
      const [{ default: Artplayer }, hlsMod] = await Promise.all([
        import('artplayer'),
        useHls ? import('hls.js') : Promise.resolve(null),
      ]);
      const Hls = hlsMod?.default ?? null;
      if (myGen !== playGeneration) return;
      const attachHlsSource = (video: HTMLVideoElement, u: string) => {
        if (Hls && Hls.isSupported()) {
          hls?.destroy();
          let netRecoveryAttempts = 0;
          hls = new Hls({
            startFragPrefetch: true,
            maxBufferLength: 240,
            maxMaxBufferLength: 600,
            backBufferLength: 30,
            maxBufferSize: 350 * 1000 * 1000,
            maxBufferHole: 0.5,
            lowLatencyMode: false,
            manifestLoadingTimeOut: 20000,
            manifestLoadingMaxRetry: 6,
            manifestLoadingRetryDelay: 800,
            levelLoadingTimeOut: 20000,
            levelLoadingMaxRetry: 6,
            fragLoadingTimeOut: 30000,
            fragLoadingMaxRetry: 8,
            fragLoadingRetryDelay: 800,
          });
          hls.on(Hls.Events.FRAG_LOADING, () => {
            lastHlsFragLoaded = 0;
            lastHlsFragTs = performance.now();
          });
          if ((Hls.Events as any).FRAG_LOAD_PROGRESS) {
            hls.on((Hls.Events as any).FRAG_LOAD_PROGRESS, (_ev: any, data: any) => {
              const st = data?.stats;
              const now = performance.now();
              if (st?.loaded) {
                const dBytes = st.loaded >= lastHlsFragLoaded ? st.loaded - lastHlsFragLoaded : st.loaded;
                const dt = lastHlsFragTs > 0 ? (now - lastHlsFragTs) / 1000 : 0;
                if (dBytes > 0 && dt >= 0.05) {
                  const instantBps = Math.round(dBytes / dt);
                  loadSpeedBps = loadSpeedBps > 0 ? Math.round(loadSpeedBps * 0.45 + instantBps * 0.55) : instantBps;
                  lastProgressTs = now;
                  lastHlsFragLoaded = st.loaded;
                  lastHlsFragTs = now;
                }
                if (st.total > 0 && isBufferingLoad) {
                  loadPercent = Math.min(95, Math.max(1, Math.round((st.loaded / st.total) * 95)));
                }
              }
            });
          }
          hls.on(Hls.Events.FRAG_LOADED, (_ev, data: any) => {
            const st = data?.frag?.stats || data?.stats;
            const bytes = Number(st?.loaded || st?.total || 0);
            const tStart = Number(st?.loading?.start || lastHlsFragTs || 0);
            const tEnd = Number(st?.loading?.end || performance.now());
            lastHlsFragLoaded = 0;
            lastHlsFragTs = 0;
            if (bytes > 0) {
              const dt = Math.max(0.05, (tEnd - tStart) / 1000);
              const bps = Math.round(bytes / dt);
              loadSpeedBps = loadSpeedBps > 0 ? Math.round(loadSpeedBps * 0.35 + bps * 0.65) : bps;
              lastProgressTs = performance.now();
              const fragDur = Number(data?.frag?.duration || 0);
              if (fragDur > 0) {
                liveBitrateBps = Math.round((bytes * 8) / fragDur);
              } else if ((hls as any)?.bandwidthEstimate > 0) {
                liveBitrateBps = Math.round((hls as any).bandwidthEstimate);
              }
            }
          });
          hls.on(Hls.Events.ERROR, (_ev, data) => {
            if (!data.fatal) return;
            if (data.type === Hls.ErrorTypes.MEDIA_ERROR) {
              hls?.recoverMediaError();
              return;
            }
            if (data.type === Hls.ErrorTypes.NETWORK_ERROR) {
              const maxNetRetries = 4;
              if (netRecoveryAttempts < maxNetRetries) {
                netRecoveryAttempts += 1;
                isBufferingLoad = true;
                startBufferTicker();
                const backoffMs = Math.min(2500, 1000 * netRecoveryAttempts);
                setTimeout(() => {
                  if (myGen === playGeneration) hls?.startLoad();
                }, backoffMs);
                return;
              }
              // 网络异常重试耗尽时绝不篡改播放模式切去 CPU 软转码，仅展示清晰可重试提示
              isBufferingLoad = false;
              stopBufferTicker();
              loadError = appStore.err(data.details || appStore.t('player.streamLoadFail'));
              return;
            }
            if (!forceTranscode) {
              forceTranscode = true;
              initPlayback((art?.currentTime || 0) + hlsBaseSec);
            } else {
              loadError = appStore.err(data.details || appStore.t('player.streamLoadFail'));
            }
          });
          hls.loadSource(u);
          hls.attachMedia(video);
        } else if (video.canPlayType('application/vnd.apple.mpegurl')) {
          video.src = u;
        }
      };

      art = new Artplayer({
        container,
        url: playUrl,
        type: useHls ? 'm3u8' : '',
        title: displayName,
        theme: (typeof document !== 'undefined' && getComputedStyle(document.documentElement).getPropertyValue('--accent').trim()) || '#0a84ff',
        lang: appStore.lang === 'zh-tw' ? 'zh-tw' : appStore.lang === 'en' ? 'en' : 'zh-cn',
        autoplay: true,
        playsInline: true,
        backdrop: true,
        mutex: true,
        playbackRate: true,
        aspectRatio: false,
        flip: false,
        screenshot: false,
        subtitleOffset: false,
        setting: true,
        hotkey: true,
        pip: false,
        fullscreen: true,
        fullscreenWeb: false,
        airplay: false,
        miniProgressBar: true,
        fastForward: true,
        autoOrientation: true,
        settings: buildAllSettings(),
        contextmenu: [],
        controls: [
          {
            name: 'korafs-stats-btn',
            position: 'right',
            index: 40,
            html: ICON_STATS,
            tooltip: appStore.t('player.stats'),
            click: () => {
              showStats = !showStats;
              refreshStatsSetting();
              sampleLivePlaybackStats();
            },
          },
          {
            name: 'korafs-pip-btn',
            position: 'right',
            index: 55,
            html: '<svg viewBox="0 0 24 24" width="20" height="20" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round"><rect x="3" y="5" width="18" height="14" rx="2"/><rect x="12" y="11" width="7" height="5" rx="1" fill="currentColor"/></svg>',
            tooltip: appStore.t('player.pip'),
            click: async () => {
              const v = art?.video as any;
              if (!v) return;
              try {
                if (document.pictureInPictureElement) {
                  await document.exitPictureInPicture();
                } else if (typeof v.requestPictureInPicture === 'function') {
                  await v.requestPictureInPicture();
                } else if (
                  typeof v.webkitSupportsPresentationMode === 'function' &&
                  v.webkitSupportsPresentationMode('picture-in-picture')
                ) {
                  v.webkitSetPresentationMode(
                    v.webkitPresentationMode === 'picture-in-picture' ? 'inline' : 'picture-in-picture'
                  );
                }
              } catch {}
            },
          },
        ],
        moreVideoAttr: {
          crossOrigin: 'use-credentials',
          preload: 'auto',
          controls: false,
          playsInline: true,
          'webkit-playsinline': 'true',
          'x5-playsinline': 'true',
          'x5-video-player-type': 'h5-page',
          'x5-video-player-fullscreen': 'true',
          'x-webkit-airplay': 'allow',
        },
        customType: {
          m3u8: attachHlsSource,
        },
      });

      mountNativeBackButton(art);
      const blockContextMenu = (ev: Event) => {
        ev.preventDefault();
        ev.stopPropagation();
        ev.stopImmediatePropagation();
      };
      (art as any)?.template?.$player?.addEventListener('contextmenu', blockContextMenu, true);
      art.video?.addEventListener('contextmenu', blockContextMenu, true);

      art.on('control', (state: boolean) => {
        controlsVisible = state;
        updateSubtitleLayout();
      });
      art.on('setting', (state: boolean) => {
        settingOpen = state;
        if (state && activeModal !== 'none') activeModal = 'none';
      });
      art.on('pause', () => {
        controlsVisible = true;
        updateSubtitleLayout();
      });
      art.on('video:ratechange', () => {
        if (art) playbackRate = art.playbackRate;
      });
      const checkVideoTrackDecoded = () => {
        if (useHls || forceTranscode || isAudioOnlyFile || !art?.video) return;
        const v = art.video;
        // 仅在首帧数据已就绪 (readyState >= 2) 且仍无视频画面时才判定解码失败并降级转码，避免 loadedmetadata 阶段误判触发 CPU 软转码
        if (v.readyState >= 2 && v.videoWidth === 0 && v.videoHeight === 0) {
          fallbackDisableHevc = true;
          fallbackDisableMkv = true;
          forceTranscode = true;
          initPlayback(v.currentTime || 0);
        }
      };

      art.on('video:loadedmetadata', () => {
        if (art) {
          hlsLoadedDurationSec = Number(art.duration || 0);
        }
        sampleLivePlaybackStats();
        updateSubtitleLayout();
        syncFullDurationTimeline();
        syncDownloadedProgressBar();
      });
      art.on('video:progress', () => {
        const v = art?.video as HTMLVideoElement | undefined;
        if (!v) return;
        const now = performance.now();
        const { ahead: activeAhead, total: totalBufSec } = computeRealBufferAhead(v);
        bufferAheadSec = activeAhead;
        const dSec = totalBufSec - lastBufferedEnd;
        const dt = Math.max(0.05, (now - lastBufferedTs) / 1000);
        if (!useHls && dSec > 0.02) {
          const estBitrate = probedBitrateBps > 0 ? probedBitrateBps : 3_000_000;
          const instantBps = Math.round((dSec * (estBitrate / 8)) / dt);
          if (instantBps > 0) {
            loadSpeedBps = loadSpeedBps > 0 ? Math.round(loadSpeedBps * 0.55 + instantBps * 0.45) : instantBps;
          }
          lastProgressTs = now;
          lastBufferedEnd = totalBufSec;
          lastBufferedTs = now;
        } else if (totalBufSec < lastBufferedEnd) {
          // 拖动进度条或浏览器回收旧缓冲区间后重置基线，防止速度尖峰
          lastBufferedEnd = totalBufSec;
          lastBufferedTs = now;
        }
        if (isBufferingLoad) {
          const pct = computeRealBufferPct(v, activeAhead, totalBufSec);
          if (pct > 0) loadPercent = Math.max(loadPercent, pct);
        }
        syncFullDurationTimeline();
        syncDownloadedProgressBar();
      });
      art.on('video:loadeddata', () => {
        checkVideoTrackDecoded();
        // 弱网下首帧解码就绪立即尝试起播，无需苦等 canplay 攒满数秒缓冲
        if (art?.video?.paused && art.video.currentTime < 0.5) {
          art.video.play().catch(() => {});
        }
      });
      art.on('video:canplay', () => {
        loadPercent = 100;
        isBufferingLoad = false;
        stopBufferTicker();
        sampleLivePlaybackStats();
      });
      art.on('video:playing', () => {
        loadPercent = 100;
        isBufferingLoad = false;
        stopBufferTicker();
      });
      const fmtClock = (sec: number) => {
        const s = Math.max(0, Math.floor(sec || 0));
        const h = Math.floor(s / 3600);
        const m = Math.floor((s % 3600) / 60);
        const r = s % 60;
        return h > 0
          ? `${h}:${String(m).padStart(2, '0')}:${String(r).padStart(2, '0')}`
          : `${String(m).padStart(2, '0')}:${String(r).padStart(2, '0')}`;
      };

      let hlsSeekSeq = 0;

      const syncFullDurationTimeline = () => {
        if (!art || !useHls || knownDurationSec <= 1 || isScrubbingHls) return;
        const root = (art as any)?.template?.$player as HTMLElement | undefined;
        if (!root) return;
        root.classList.add('kfs-hls-full-timeline');
        const v = art.video as HTMLVideoElement | undefined;
        let bufEnd = 0;
        if (v && v.buffered.length > 0) {
          for (let i = 0; i < v.buffered.length; i++) {
            bufEnd = Math.max(bufEnd, v.buffered.end(i));
          }
        }
        const curRel = Number.isFinite(art.currentTime) ? Math.max(0, art.currentTime) : 0;
        const durRel = Number.isFinite(art.duration) ? Math.max(0, art.duration) : 0;
        const absCur = Math.min(knownDurationSec, Math.max(0, hlsBaseSec + curRel));
        const absLoaded = Math.min(
          knownDurationSec,
          Math.max(absCur, hlsBaseSec + Math.max(hlsLoadedDurationSec, durRel, bufEnd))
        );
        const timeEl = root.querySelector('.art-control-time') as HTMLElement | null;
        if (timeEl) {
          timeEl.textContent = `${fmtClock(absCur)} / ${fmtClock(knownDurationSec)}`;
        }
        const playedPct = `${Math.min(100, (absCur / knownDurationSec) * 100).toFixed(3)}%`;
        const loadedPct = `${Math.min(100, (absLoaded / knownDurationSec) * 100).toFixed(3)}%`;
        root.style.setProperty('--kfs-played-pct', playedPct);
        root.style.setProperty('--kfs-loaded-pct', loadedPct);
      };

      // HLS 原地跳转：不销毁 ArtPlayer 实例，进度条与控制栏全程常驻不消失
      const seekHlsInPlace = async (targetSec: number) => {
        const mySeek = ++hlsSeekSeq;
        const safeTarget = Math.max(0, Math.min(Math.floor(targetSec), Math.max(0, Math.floor(knownDurationSec - 1))));
        // 立即暂停并销毁旧 HLS 缓冲，杜绝等待新分片期间继续播放旧画面 2~3 秒
        if (hls) {
          try { hls.stopLoad(); hls.destroy(); } catch {}
          hls = null;
        }
        try { art?.video?.pause(); } catch {}
        hlsBaseSec = safeTarget;
        hlsLoadedDurationSec = 0;
        isBufferingLoad = true;
        loadPercent = 0;
        loadSpeedBps = 0;
        startBufferTicker();
        // 立即把进度条与时间固定在点击位置，不闪回也不消失
        const root = (art as any)?.template?.$player as HTMLElement | undefined;
        if (root && knownDurationSec > 1) {
          root.classList.add('kfs-hls-full-timeline');
          const pct = `${Math.min(100, (safeTarget / knownDurationSec) * 100).toFixed(3)}%`;
          root.style.setProperty('--kfs-played-pct', pct);
          root.style.setProperty('--kfs-loaded-pct', pct);
          const timeEl = root.querySelector('.art-control-time') as HTMLElement | null;
          if (timeEl) timeEl.textContent = `${fmtClock(safeTarget)} / ${fmtClock(knownDurationSec)}`;
        }
        try {
          if (heartbeatTimer) {
            clearInterval(heartbeatTimer);
            heartbeatTimer = null;
          }
          if (hlsSessionId) {
            const oldId = hlsSessionId;
            hlsSessionId = null;
            fetch(`/api/v1/media/hls/${oldId}`, { method: 'DELETE', credentials: 'include', keepalive: true }).catch(() => {});
          }
          const curAudio = audioTracks.find((t, i) => selectedAudio === t.index || (selectedAudio === null && i === 0));
          const started = await api<{ session_id: string; playlist_url: string; pipeline?: string }>('/media/hls/start', {
            method: 'POST',
            body: JSON.stringify({
              mount: effectiveMount,
              path: effectivePath,
                start_sec: safeTarget,
              audio_index: selectedAudio,
              force_transcode: forceTranscode || playMode.includes('transcode'),
              video_codec: probedVideoCodec || null,
              audio_codec: curAudio?.codec || null,
              }),
          });
          if (myGen !== playGeneration || mySeek !== hlsSeekSeq || !art?.video) {
            fetch(`/api/v1/media/hls/${started.session_id}`, { method: 'DELETE', credentials: 'include', keepalive: true }).catch(() => {});
            return;
          }
          if (started.pipeline) hwPipeline = started.pipeline;
          hlsSessionId = started.session_id;
          heartbeatTimer = setInterval(
            () => hlsSessionId && api(`/media/hls/${hlsSessionId}/heartbeat`, { method: 'POST' }).catch(() => {}),
            4000
          );
          if (Hls && Hls.isSupported()) {
            attachHlsSource(art.video, started.playlist_url);
          } else {
            art.video.src = started.playlist_url;
          }
          art.video.play().catch(() => {});
        } catch (err: any) {
          if (myGen === playGeneration && mySeek === hlsSeekSeq) {
            isBufferingLoad = false;
            stopBufferTicker();
            showPlayerNotice(appStore.err(err?.message));
          }
        }
      };

      // 允许在转码/重封装完整总时长进度条上直接点击跳转任意位置，拦截 mousedown/pointerdown 防止 ArtPlayer 内部短时长抢跳
      const progressBarEl = (art as any)?.template?.$progress as HTMLElement | undefined;
      if (progressBarEl && useHls && knownDurationSec > 1) {
        syncFullDurationTimeline();
        let pendingScrubSec = 0;
        const calcSecFromClientX = (clientX: number) => {
          const rect = progressBarEl.getBoundingClientRect();
          if (rect.width <= 0) return 0;
          const ratio = Math.min(1, Math.max(0, (clientX - rect.left) / rect.width));
          return ratio * knownDurationSec;
        };
        const paintScrubPreview = (sec: number) => {
          const root = (art as any)?.template?.$player as HTMLElement | undefined;
          if (!root) return;
          const pct = `${Math.min(100, (sec / knownDurationSec) * 100).toFixed(3)}%`;
          root.style.setProperty('--kfs-played-pct', pct);
          const timeEl = root.querySelector('.art-control-time') as HTMLElement | null;
          if (timeEl) timeEl.textContent = `${fmtClock(sec)} / ${fmtClock(knownDurationSec)}`;
          const tipEl = root.querySelector('.art-progress-tip') as HTMLElement | null;
          if (tipEl) tipEl.textContent = fmtClock(sec);
        };
        const commitHlsSeek = (targetSec: number) => {
          const loadedEnd = hlsBaseSec + Math.max(hlsLoadedDurationSec, art?.duration || 0);
          if (targetSec < hlsBaseSec - 0.5 || targetSec > loadedEnd - 1.5) {
            void seekHlsInPlace(Math.floor(targetSec));
          } else if (art) {
            art.currentTime = Math.max(0, targetSec - hlsBaseSec);
            syncFullDurationTimeline();
          }
        };
        const onPointerMove = (ev: PointerEvent) => {
          if (!isScrubbingHls) return;
          pendingScrubSec = calcSecFromClientX(ev.clientX);
          paintScrubPreview(pendingScrubSec);
        };
        const onPointerUp = (ev: PointerEvent) => {
          if (!isScrubbingHls) return;
          isScrubbingHls = false;
          pendingScrubSec = calcSecFromClientX(ev.clientX);
          commitHlsSeek(pendingScrubSec);
        };
        const blockArtMouse = (ev: Event) => {
          ev.stopImmediatePropagation();
          ev.preventDefault();
        };
        progressBarEl.addEventListener('mousedown', blockArtMouse, true);
        progressBarEl.addEventListener('click', blockArtMouse, true);
        progressBarEl.addEventListener('pointerdown', (ev: PointerEvent) => {
          ev.stopImmediatePropagation();
          ev.preventDefault();
          isScrubbingHls = true;
          pendingScrubSec = calcSecFromClientX(ev.clientX);
          paintScrubPreview(pendingScrubSec);
        }, true);
        progressBarEl.addEventListener('mousemove', (ev: MouseEvent) => {
          if (isScrubbingHls) return;
          const tipEl = (art as any)?.template?.$player?.querySelector('.art-progress-tip') as HTMLElement | null;
          if (tipEl) tipEl.textContent = fmtClock(calcSecFromClientX(ev.clientX));
        }, false);
        window.addEventListener('pointermove', onPointerMove);
        window.addEventListener('pointerup', onPointerUp);
        window.addEventListener('pointercancel', onPointerUp);
        cleanupScrubListeners?.();
        cleanupScrubListeners = () => {
          isScrubbingHls = false;
          window.removeEventListener('pointermove', onPointerMove);
          window.removeEventListener('pointerup', onPointerUp);
          window.removeEventListener('pointercancel', onPointerUp);
        };
      }

      art.on('video:seeking', () => {
        const v = art?.video as HTMLVideoElement | undefined;
        if (v) {
          const { ahead, total } = computeRealBufferAhead(v);
          seekStartTotalBuf = total;
          lastBufferedEnd = total;
          lastBufferedTs = performance.now();
          if (v.readyState < 3) {
            isBufferingLoad = true;
            loadPercent = computeRealBufferPct(v, ahead, total);
            startBufferTicker();
          }
        }
        syncFullDurationTimeline();
      });
      art.on('video:seeked', () => {
        if ((art?.video?.readyState || 0) >= 3) {
          loadPercent = 100;
          isBufferingLoad = false;
          stopBufferTicker();
        }
        syncFullDurationTimeline();
      });
      art.on('video:waiting', () => {
        const v = art?.video as HTMLVideoElement | undefined;
        if (v && !v.paused) {
          isBufferingLoad = true;
          sampleLivePlaybackStats();
          if (performance.now() - lastProgressTs > 1500) {
            loadSpeedBps = 0;
          }
          const { ahead } = computeRealBufferAhead(v);
          bufferAheadSec = ahead;
          loadPercent = computeRealBufferPct(v, ahead);
          startBufferTicker();
        }
      });
      art.on('video:durationchange', () => {
        if (art) hlsLoadedDurationSec = Number(art.duration || 0);
        syncFullDurationTimeline();
      });
      art.on('video:timeupdate', () => {
        if (isDestroyed) return;
        if (art) {
          currentPlaySec = Number(art.currentTime || 0);
        }
        syncFullDurationTimeline();
      });
      art.on('video:resize', () => {
        sampleLivePlaybackStats();
        updateSubtitleLayout();
      });
      art.on('resize', updateSubtitleLayout);
      art.on('fullscreen', () => setTimeout(updateSubtitleLayout, 60));
      art.on('video:error', () => {
        if (isDestroyed) return;
        const mediaErrCode = art?.video?.error?.code ?? 0;
        // 1 = MEDIA_ERR_ABORTED（正常切集/跳转中止），直接忽略
        if (mediaErrCode === 1) return;
        // 2 = MEDIA_ERR_NETWORK（纯网络波动），绝不误改解码参数或强切 CPU 软转码
        if (mediaErrCode === 2) {
          isBufferingLoad = false;
          stopBufferTicker();
          loadError = appStore.t('player.streamLoadFail');
          return;
        }
        if (!useHls) {
          fallbackDisableHevc = true;
          fallbackDisableMkv = true;
          forceTranscode = true;
          initPlayback(startSec);
        } else if (!fallbackDisableHevc && (probe?.info?.video_codec || probedVideoCodec) === 'hevc') {
          fallbackDisableHevc = true;
          forceTranscode = true;
          initPlayback(startSec);
        } else if (!forceTranscode) {
          forceTranscode = true;
          initPlayback(startSec);
        } else {
          isBufferingLoad = false;
          stopBufferTicker();
          loadError = appStore.t('player.decodeFail');
        }
      });

      art.on('ready', async () => {
        if (art) hlsLoadedDurationSec = Number(art.duration || 0);
        if (art && !useHls && startSec > 0.5) {
          art.currentTime = startSec;
        }
        if (art && playbackRate !== 1) {
          art.playbackRate = playbackRate;
        }
        loadPercent = 100;
        isBufferingLoad = false;
        stopBufferTicker();
        sampleLivePlaybackStats();
        updateSubtitleLayout();
        if (activeSubSource.kind !== 'none') {
          await applyActiveSubtitle();
        }
      });
    } catch (err: any) {
      isBufferingLoad = false;
      stopBufferTicker();
      loadError = appStore.err(err?.message) || appStore.t('player.initFail');
    }
  }

  function stopSessionBeacon() {
    if (heartbeatTimer) {
      clearInterval(heartbeatTimer);
      heartbeatTimer = null;
    }
    const id = hlsSessionId;
    if (id) {
      hlsSessionId = null;
      if (typeof navigator !== 'undefined' && navigator.sendBeacon) {
        navigator.sendBeacon(`/api/v1/media/hls/${id}/stop`);
      } else {
        fetch(`/api/v1/media/hls/${id}/stop`, { method: 'POST', credentials: 'include', keepalive: true }).catch(() => {});
      }
    }
    const video = art?.video as HTMLVideoElement | undefined;
    if (video) {
      try {
        video.pause();
        video.removeAttribute('src');
        video.load();
      } catch {
        // 忽略清理异常
      }
    }
  }

  function killMediaElement(el: HTMLMediaElement | null | undefined) {
    if (!el) return;
    try {
      el.muted = true;
      el.volume = 0;
      el.pause();
      el.removeAttribute('src');
      el.srcObject = null;
      el.load();
      el.remove();
    } catch {}
  }

  function forceStopAllMedia() {
    isDestroyed = true;
    playGeneration++;
    cleanupScrubListeners?.();
    cleanupScrubListeners = null;
    stopBufferTicker();
    if (heartbeatTimer) {
      clearInterval(heartbeatTimer);
      heartbeatTimer = null;
    }
    clearInterval(statsTimer);
    clearTimeout(seekFeedbackTimer);
    clearTimeout(seekNoticeTimer);
    resizeObserver?.disconnect();
    const curHls = hls;
    hls = null;
    if (curHls) {
      try { curHls.stopLoad(); curHls.detachMedia(); curHls.destroy(); } catch {}
    }
    const curArt = art;
    art = null;
    killMediaElement(curArt?.video as HTMLVideoElement | undefined);
    if (container) {
      container.querySelectorAll('video, audio').forEach((node) => killMediaElement(node as HTMLMediaElement));
    }
    try { curArt?.destroy(true); } catch {}
    if (container) container.innerHTML = '';
    stopSessionBeacon();
  }

  function handleClose() {
    forceStopAllMedia();
    onClose();
  }

  async function stopSession() {
    stopBufferTicker();
    if (heartbeatTimer) {
      clearInterval(heartbeatTimer);
      heartbeatTimer = null;
    }
    const curHls = hls;
    hls = null;
    if (curHls) {
      try { curHls.stopLoad(); curHls.detachMedia(); curHls.destroy(); } catch {}
    }
    const oldArt = art;
    art = null;
    killMediaElement(oldArt?.video as HTMLVideoElement | undefined);
    if (container) {
      container.querySelectorAll('video, audio').forEach((node) => killMediaElement(node as HTMLMediaElement));
    }
    try { oldArt?.destroy(true); } catch {}
    if (container) container.innerHTML = '';
    if (hlsSessionId) {
      const id = hlsSessionId;
      hlsSessionId = null;
      await fetch(`/api/v1/media/hls/${id}`, { method: 'DELETE', credentials: 'include', keepalive: true }).catch(() => {});
    }
  }

  function onKeyDown(e: KeyboardEvent) {
    const tag = (e.target as HTMLElement)?.tagName;
    if (tag === 'INPUT' || tag === 'TEXTAREA' || tag === 'SELECT') return;
    if (e.key === 'Escape') {
      if (activeModal !== 'none') activeModal = 'none';
      else handleClose();
      return;
    }
    if (!art) return;
    if (e.key === 'k' || e.key === 'K') {
      e.preventDefault();
      art.toggle();
    } else if (e.key === 'j' || e.key === 'J') {
      e.preventDefault();
      triggerDoubleSeek('left');
    } else if (e.key === 'l' || e.key === 'L') {
      e.preventDefault();
      triggerDoubleSeek('right');
    } else if (e.key === 'c' || e.key === 'C') {
      e.preventDefault();
      subEnabled = !subEnabled;
      applyActiveSubtitle();
      refreshSubSetting();
      art.notice.show = subEnabled ? appStore.t('player.subOnNotice') : appStore.t('player.subOffNotice');
    } else if (e.key === '>') {
      e.preventDefault();
      const rates = [0.5, 0.75, 1, 1.25, 1.5, 2];
      const next = rates.find((r) => r > playbackRate) || 2;
      setSpeed(next);
    } else if (e.key === '<') {
      e.preventDefault();
      const rates = [2, 1.5, 1.25, 1, 0.75, 0.5];
      const next = rates.find((r) => r < playbackRate) || 0.5;
      setSpeed(next);
    }
  }

  onMount(() => {
    if (container && typeof ResizeObserver !== 'undefined') {
      resizeObserver = new ResizeObserver(() => updateSubtitleLayout());
      resizeObserver.observe(container);
    }
    window.addEventListener('pagehide', stopSessionBeacon);
    window.addEventListener('beforeunload', stopSessionBeacon);
    statsTimer = setInterval(() => {
      if (!document.hidden && (showStats || isBufferingLoad)) {
        sampleLivePlaybackStats();
        if (isBufferingLoad && performance.now() - lastProgressTs > 2200) {
          loadSpeedBps = 0;
        }
      }
    }, 1000);
    initPlayback(0);
  });

  onDestroy(() => {
    window.removeEventListener('pagehide', stopSessionBeacon);
    window.removeEventListener('beforeunload', stopSessionBeacon);
    forceStopAllMedia();
    for (const u of blobUrls) URL.revokeObjectURL(u);
  });
</script>

<svelte:window onkeydown={onKeyDown} onresize={updateSubtitleLayout} />

<div
  role="application"
  oncontextmenu={(e) => { e.preventDefault(); e.stopPropagation(); }}
  style="-webkit-touch-callout: none; -webkit-user-select: none; user-select: none;"
  class="fixed inset-0 z-50 overflow-hidden bg-black text-white select-none {activeModal !== 'none' ? 'korafs-modal-open' : ''}"
  ontouchend={(e) => {
    const t = e.changedTouches[0];
    if (!t) return;
    const w = window.innerWidth;
    const now = Date.now();
    const side = t.clientX < w * 0.25 ? 'left' : t.clientX > w * 0.75 ? 'right' : null;
    if (side && (window as any).__kfsLastTap && now - (window as any).__kfsLastTap.t < 280 && (window as any).__kfsLastTap.side === side) {
      triggerDoubleSeek(side);
      (window as any).__kfsLastTap = null;
    } else {
      (window as any).__kfsLastTap = side ? { t: now, side } : null;
    }
  }}
>
  <div bind:this={container} class="korafs-art-root absolute inset-0 h-full w-full"></div>

  <!-- 隐藏本地字幕选择器（由设置 -> 字幕 -> 导入本地字幕触发） -->
  <input bind:this={localSubInput} type="file" accept=".srt,.ass,.ssa,.vtt" class="hidden" onchange={onLocalSubUpload} />

  <!-- 加载与出错态时的兜底返回按钮（位置与原生控制栏保持一致） -->
  {#if isBufferingLoad || loadError}
    <button
      onclick={handleClose}
      class="korafs-native-back is-visible"
      title={appStore.t('player.backEsc')}
    >
      <span class="art-icon">{@html ICON_BACK}</span>
    </button>
  {/if}

  <!-- 与 Artplayer 原生设置菜单同款的实时媒体统计面板 -->
  {#if showStats}
    <div use:portalToPlayer class="kfs-art-panel pointer-events-auto absolute top-14 left-3.5 z-[60] w-80 max-w-[calc(100vw-1.75rem)] overflow-hidden text-[12px] text-white/90 sm:w-96">
      <div class="flex h-10 items-center justify-between border-b border-white/[0.08] px-3.5">
        <span class="font-medium tracking-tight">{appStore.t('player.statsTitle')}</span>
        <button
          type="button"
          onclick={() => {
            showStats = false;
            refreshStatsSetting();
          }}
          class="rounded px-1.5 py-0.5 text-white/60 hover:bg-white/10 hover:text-white"
        >✕</button>
      </div>
      <div class="space-y-1.5 px-3.5 py-2.5 text-[11.5px] tabular-nums">
        <div class="flex justify-between gap-2">
          <span class="text-white/55">{appStore.t('player.statsContainer')}</span>
          <span class="truncate font-mono uppercase">{probedContainer || '—'} · {probedVideoCodec || '—'} / {probedAudioCodec || '—'}</span>
        </div>
        <div class="flex justify-between gap-2">
          <span class="text-white/55">{appStore.t('player.statsRes')}</span>
          <span class="font-mono">{probedWidth ? `${probedWidth} × ${probedHeight}` : liveWidth ? `${liveWidth} × ${liveHeight}` : '—'}</span>
        </div>
        <div class="flex justify-between gap-2">
          <span class="text-white/55">{appStore.t('player.statsBitrateFps')}</span>
          <span class="font-mono">{fmtBitrate(probedBitrateBps)} · {probedFps ? `${probedFps} fps` : '—'}</span>
        </div>
        <div class="my-1 border-t border-white/[0.06]"></div>
        <div class="flex items-start justify-between gap-2">
          <span class="shrink-0 text-white/55">{appStore.t('player.statsMode')}</span>
          <span class="text-right font-mono font-medium {statsDecodeInfo.toneClass}">{statsDecodeInfo.modeText}</span>
        </div>
        <div class="flex items-start justify-between gap-2">
          <span class="shrink-0 text-white/55">{appStore.t('player.statsDecode')}</span>
          <span class="text-right font-mono text-[11px] text-white/85">{statsDecodeInfo.decodeText}</span>
        </div>
        <div class="flex justify-between gap-2">
          <span class="text-white/55">{appStore.t('player.statsLiveBitrate')}</span>
          <span class="font-mono">{fmtBitrate(liveBitrateBps || probedBitrateBps)} · {fmtTransferSpeed(loadSpeedBps)}</span>
        </div>
        <div class="flex justify-between gap-2">
          <span class="text-white/55">{appStore.t('player.statsLiveFps')}</span>
          <span class="font-mono">{liveFps ? `${liveFps} fps` : probedFps ? `${probedFps} fps` : '—'}</span>
        </div>
        <div class="flex justify-between gap-2">
          <span class="text-white/55">{appStore.t('player.statsFrames')}</span>
          <span class="font-mono">{totalFrames} / <span class={droppedFrames > 0 ? 'text-amber-300' : 'text-emerald-400'}>{droppedFrames}</span></span>
        </div>
        <div class="flex justify-between gap-2">
          <span class="text-white/55">{appStore.t('player.statsBuffer')}</span>
          <span class="font-mono">{bufferAheadSec.toFixed(1)} s ({Math.min(100, Math.round((bufferAheadSec / 20) * 100))}%)</span>
        </div>
      </div>
    </div>
  {/if}

  {#if seekFeedback}
    <div
      class="k-pill k-anim-dock pointer-events-none absolute top-1/2 z-30 h-8 -translate-y-1/2 rounded-full bg-black/75 px-4 text-sm font-medium text-white backdrop-blur-md {seekFeedback.side === 'left' ? 'left-8' : 'right-8'}"
    >{seekFeedback.text}</div>
  {/if}

  {#if seekNotice}
    <div
      use:portalOverlayToPlayer
      class="pointer-events-none absolute top-14 left-1/2 z-[125] -translate-x-1/2 rounded-full bg-black/75 px-3.5 py-1.5 text-xs font-medium text-white shadow-lg backdrop-blur-md"
    >{seekNotice}</div>
  {/if}
  {#if isBufferingLoad && !loadError}
    <div use:portalOverlayToPlayer data-korafs-buffer-overlay class="pointer-events-none absolute inset-0 z-[55] flex flex-col items-center justify-center gap-2">
      <svg viewBox="0 0 36 36" class="h-9 w-9 animate-spin drop-shadow-[0_2px_8px_rgba(0,0,0,0.75)]">
        <circle cx="18" cy="18" r="14" fill="none" stroke="rgba(255,255,255,0.22)" stroke-width="2.6" />
        <path d="M18 4a14 14 0 0 1 14 14" fill="none" stroke="#ffffff" stroke-width="2.6" stroke-linecap="round" />
      </svg>
      <div class="flex items-center gap-1.5 text-[12px] font-medium tracking-tight text-white/95 tabular-nums drop-shadow-[0_1px_4px_rgba(0,0,0,0.9)]">
        <span>{loadPercent}%</span>
        <span class="opacity-55">·</span>
        <span class="text-white/85">{fmtTransferSpeed(loadSpeedBps)}</span>
      </div>
    </div>
  {/if}

  {#if loadError}
    <div class="k-anim-backdrop absolute inset-0 z-20 flex flex-col items-center justify-center gap-3 bg-black/85 p-6 text-center">
      <div class="text-base font-medium text-red-400">{appStore.t('player.loadFailed')}</div>
      <div class="max-w-md text-xs text-white/70">{loadError}</div>
      <div class="flex gap-2 text-xs">
        <button onclick={() => initPlayback(0)} class="k-pill k-tap h-8 rounded-full bg-[var(--accent)] px-4 font-medium">{appStore.t('player.retry')}</button>
        <button onclick={handleClose} class="k-pill k-tap h-8 rounded-full bg-white/15 px-4">{appStore.t('player.back')}</button>
      </div>
    </div>
  {/if}

  <!-- 与 Artplayer 原生设置菜单完全统一的暗色浮层面板（挂载进播放器层，全屏模式下同样原生可见） -->
  {#if activeModal !== 'none'}
    <!-- svelte-ignore a11y_no_static_element_interactions -->
    <!-- svelte-ignore a11y_click_events_have_key_events -->
    <div use:portalToPlayer class="absolute inset-0 z-[75]" onclick={() => (activeModal = 'none')}>
      <div
        class="kfs-art-panel absolute right-2.5 bottom-14 left-2.5 flex max-h-[66vh] flex-col overflow-hidden sm:right-4 sm:bottom-14 sm:left-auto sm:max-h-[calc(100%-80px)] sm:w-[336px]"
        onclick={(e) => e.stopPropagation()}
      >
        <!-- Artplayer 同款顶栏：左返回箭头 + 标题 + 右侧轻量动作 -->
        <div class="flex h-10 shrink-0 items-center justify-between border-b border-white/[0.08] px-2.5">
          <button
            onclick={() => (activeModal = 'none')}
            class="flex items-center gap-1.5 rounded-md px-1.5 py-1 text-[13px] font-medium text-white/90 transition hover:bg-white/10"
          >
            <svg viewBox="0 0 24 24" width="16" height="16" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round"><path d="M15 18l-6-6 6-6"/></svg>
            <span>{appStore.t('player.onlineSubTitle')}</span>
          </button>

          <label class="flex cursor-pointer items-center gap-1.5 pr-1 text-[11px] text-white/60 hover:text-white/90">
            <input type="checkbox" bind:checked={saveBesideVideo} class="h-3.5 w-3.5 accent-[var(--accent)]" />
            <span>{appStore.t('player.saveLocal')}</span>
          </label>
        </div>

        <div class="shrink-0 space-y-2 border-b border-white/[0.07] p-2.5">
            <form
              onsubmit={(e) => { e.preventDefault(); searchOnlineSubtitles(false); }}
              class="flex items-center gap-1.5"
            >
              <select
                bind:value={onlineLang}
                onchange={() => searchOnlineSubtitles(false)}
                aria-label={appStore.t('player.subLang')}
                class="kfs-art-select h-8 shrink-0 rounded-xl px-2.5 text-[12px] text-white/90 focus:outline-none"
              >
                {#each SUB_LANG_OPTIONS as opt}
                  <option value={opt.value} class="bg-[#18181b] text-white">{opt.label}</option>
                {/each}
              </select>
              <div class="relative flex min-w-0 flex-1 items-center">
                <input
                  bind:value={onlineQuery}
                  placeholder={appStore.t('player.searchSubPlaceholder')}
                  class="h-8 w-full rounded-xl border border-white/10 bg-white/[0.07] pr-8 pl-2.5 text-[12px] text-white placeholder:text-white/35 focus:border-[var(--accent)] focus:outline-none"
                />
                <button
                  type="submit"
                  disabled={onlineSearching}
                  class="absolute right-1 flex h-6 w-6 items-center justify-center rounded text-white/70 transition hover:bg-white/12 hover:text-white disabled:opacity-40"
                  title={appStore.t('player.search')}
                >
                  {#if onlineSearching}
                    <span class="h-3.5 w-3.5 animate-spin rounded-full border border-white/25 border-t-white"></span>
                  {:else}
                    <svg viewBox="0 0 24 24" width="14" height="14" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round"><circle cx="11" cy="11" r="7"/><path d="M20 20l-3.5-3.5"/></svg>
                  {/if}
                </button>
              </div>
            </form>

            {#if matchedMeta}
              <div class="truncate px-0.5 text-[11px] text-white/55">
                {appStore.t('player.identified')}{matchedMeta.englishTitle || ''} {matchedMeta.imdbId ? `· ${matchedMeta.imdbId}` : ''}
              </div>
            {/if}
            {#if onlineError}
              <div class="px-0.5 text-[11px] text-amber-300/90">{onlineError}</div>
            {/if}
          </div>

          <div class="no-scrollbar min-h-0 flex-1 divide-y divide-white/[0.05] overflow-y-auto py-1">
            {#if onlineSearching && onlineResults.length === 0}
              <div class="flex items-center justify-center gap-2 py-8 text-[12px] text-white/55">
                <span class="h-4 w-4 animate-spin rounded-full border-2 border-white/20 border-t-white/80"></span>
                <span>{appStore.t('player.searchingSubs')}</span>
              </div>
            {:else}
              {#each onlineResults as item (item.id + item.download_url)}
                {@const isCurrent = subEnabled && activeSubSource.kind === 'vtt_text' && activeSubSource.label === item.title}
                <button
                  onclick={() => applyOnlineSubtitle(item)}
                  disabled={applyingSubId !== null}
                  class="flex w-full items-center justify-between gap-2.5 px-3 py-2.5 text-left transition hover:bg-white/10 disabled:opacity-60"
                >
                  <div class="min-w-0 flex-1">
                    <div class="truncate text-[12.5px] leading-snug text-white/92">{item.title}</div>
                    <div class="mt-0.5 flex items-center gap-1.5 text-[10.5px] text-white/45">
                      <span>{item.provider}</span>
                      <span>·</span>
                      <span class="uppercase">{item.lang}</span>
                      <span>·</span>
                      <span class="uppercase">{item.format}</span>
                    </div>
                  </div>
                  <div class="shrink-0 text-[11px] text-white/70">
                    {#if applyingSubId === item.id}
                      <span class="inline-block h-3.5 w-3.5 animate-spin rounded-full border border-white/25 border-t-white"></span>
                    {:else if isCurrent}
                      <svg viewBox="0 0 24 24" width="16" height="16" fill="none" stroke="currentColor" stroke-width="2.3" stroke-linecap="round" stroke-linejoin="round"><path d="M5 13l4 4L19 7"/></svg>
                    {/if}
                  </div>
                </button>
              {/each}
            {/if}
          </div>
      </div>
    </div>
  {/if}
</div>

<style>
  :global(.korafs-native-back) {
    position: absolute;
    top: 12px;
    left: 14px;
    z-index: 45;
    display: flex;
    align-items: center;
    justify-content: center;
    width: 36px;
    height: 36px;
    padding: 0;
    border: none;
    border-radius: 50%;
    background: transparent;
    color: rgba(255, 255, 255, 0.9);
    cursor: pointer;
    filter: drop-shadow(0 1px 3px rgba(0, 0, 0, 0.75));
    opacity: 0;
    pointer-events: none;
    transition: opacity 0.2s ease, background-color 0.2s ease, transform 0.15s ease;
  }
  :global(.korafs-native-back.is-visible),
  :global(.art-video-player.art-control-show .korafs-native-back),
  :global(.art-video-player.art-hover .korafs-native-back) {
    opacity: 0.92;
    pointer-events: auto;
  }
  :global(.korafs-native-back:hover) {
    opacity: 1;
    background: rgba(255, 255, 255, 0.12);
  }
  :global(.korafs-native-back:active) {
    transform: scale(0.92);
  }
  :global(.art-video-player .art-settings) {
    z-index: 65 !important;
    max-height: calc(100% - 76px);
    overflow-y: auto;
    background: rgba(20, 20, 22, 0.88) !important;
    backdrop-filter: blur(18px) !important;
    -webkit-backdrop-filter: blur(18px) !important;
    border: 1px solid rgba(255, 255, 255, 0.09) !important;
    border-radius: 16px !important;
    box-shadow: 0 12px 34px rgba(0, 0, 0, 0.65) !important;
  }
  :global(.kfs-art-panel) {
    background: rgba(20, 20, 22, 0.88);
    backdrop-filter: blur(18px);
    -webkit-backdrop-filter: blur(18px);
    border: 1px solid rgba(255, 255, 255, 0.09);
    border-radius: 16px;
    box-shadow: 0 12px 34px rgba(0, 0, 0, 0.65);
    transform-origin: bottom right;
    animation: kfs-art-panel-in 0.16s cubic-bezier(0.22, 1, 0.36, 1) both;
  }
  :global(.kfs-art-select) {
    background-color: rgba(255, 255, 255, 0.08);
    border: 1px solid rgba(255, 255, 255, 0.1);
  }
  :global(.kfs-art-select:hover),
  :global(.kfs-art-select:focus) {
    border-color: rgba(255, 255, 255, 0.28);
  }
  @keyframes kfs-art-panel-in {
    from {
      opacity: 0;
      transform: translateY(6px) scale(0.97);
    }
    to {
      opacity: 1;
      transform: translateY(0) scale(1);
    }
  }
  :global(.art-video-player.art-setting-show .art-state),
  :global(.korafs-modal-open .art-state) {
    opacity: 0 !important;
    pointer-events: none !important;
  }
  :global(.art-video-player.art-setting-show .art-subtitle),
  :global(.korafs-modal-open .art-subtitle) {
    opacity: 0.2 !important;
    pointer-events: none !important;
  }
  :global(.art-video-player .art-loading),
  :global(.art-video-player .art-contextmenu),
  :global(.art-video-player .art-notice),
  :global(.art-video-player .art-info) {
    display: none !important;
    pointer-events: none !important;
  }
  :global(.art-video-player video::-webkit-media-controls),
  :global(.art-video-player video::-webkit-media-controls-enclosure) {
    display: none !important;
  }
  :global(.kfs-hls-full-timeline .art-progress-played) {
    width: var(--kfs-played-pct, 0%) !important;
  }
  :global(.kfs-hls-full-timeline .art-progress-loaded) {
    width: var(--kfs-loaded-pct, 0%) !important;
  }
  :global(.kfs-hls-full-timeline .art-progress-indicator) {
    left: var(--kfs-played-pct, 0%) !important;
  }
  :global(.korafs-art-root),
  :global(.korafs-art-root *) {
    -webkit-touch-callout: none !important;
    -webkit-user-select: none !important;
    user-select: none !important;
  }
</style>
