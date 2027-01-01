<script module lang="ts">
  interface RawMediaCaps {
    hevc: boolean;
    hevc10: boolean;
    vp9Ok: boolean;
    av1Ok: boolean;
    mkv: boolean;
    ac3Ok: boolean;
    eac3Ok: boolean;
  }
  let cachedRawMediaCaps: RawMediaCaps | null = null;
  function getRawMediaCaps(): RawMediaCaps {
    if (cachedRawMediaCaps) return cachedRawMediaCaps;
    if (typeof document === 'undefined') {
      return { hevc: false, hevc10: false, vp9Ok: true, av1Ok: false, mkv: false, ac3Ok: false, eac3Ok: false };
    }
    const v = document.createElement('video');
    const can = (t: string) => Boolean(v.canPlayType(t));
    cachedRawMediaCaps = {
      hevc: can('video/mp4; codecs="hvc1.1.6.L93.B0"') || can('video/mp4; codecs="hev1.1.6.L93.B0"'),
      hevc10: can('video/mp4; codecs="hvc1.2.4.L123.B0"') || can('video/mp4; codecs="hev1.2.4.L123.B0"'),
      vp9Ok: can('video/webm; codecs="vp9"') || can('video/mp4; codecs="vp09.00.10.08"'),
      av1Ok: can('video/mp4; codecs="av01.0.04M.08"'),
      mkv: can('video/x-matroska; codecs="avc1.42E01E"') || can('video/x-matroska'),
      ac3Ok: can('audio/mp4; codecs="ac-3"'),
      eac3Ok: can('audio/mp4; codecs="ec-3"'),
    };
    return cachedRawMediaCaps;
  }
</script>

<script lang="ts">
  import { onDestroy, onMount, untrack } from 'svelte';
  import type Hls from 'hls.js';
  import { api, notifyUnauthorized } from '../../shared/api/client';
  import { appStore } from '../../shared/stores/app.svelte';
  import { uploadStore } from '../../shared/stores/uploads.svelte';
  import { suspendThumbs, resumeThumbs } from '../../shared/actions/thumb';
  import { portal } from '../../shared/actions/portal';
  import { formatBitrate, formatClock } from '../../shared/utils/format';
  import { usesMobileUnderlayCompositor } from '../../shared/utils/platform';
  import { isEditableTarget } from '../../shared/utils/shortcuts';
  import ActivitySpinner from '../../shared/components/ActivitySpinner.svelte';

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

  interface PlaylistItem {
    mount: string;
    path: string;
    name: string;
  }

  let {
    mount = '',
    path = '',
    title = '',
    playlist = [],
    onSelectMedia,
    onClose,
  }: {
    mount?: string;
    path?: string;
    title?: string;
    playlist?: PlaylistItem[];
    onSelectMedia?: (mount: string, path: string) => void;
    onClose: () => void;
  } = $props();

  const isReadonly = $derived(Boolean(appStore.user?.readonly) && appStore.user?.role !== 'admin');
  const useUnderlaySafeCompositor = usesMobileUnderlayCompositor();
  let activeMediaKey = '';

  const RESUME_STORAGE_KEY = 'korafs_media_resume_v1';
  const PREFS_STORAGE_KEY = 'korafs_media_prefs_v1';

  const playlistIndex = $derived(playlist.findIndex((it) => it.path === path && (!it.mount || it.mount === mount)));
  const prevMediaItem = $derived(playlistIndex > 0 ? playlist[playlistIndex - 1] : null);
  const nextMediaItem = $derived(playlistIndex >= 0 && playlistIndex < playlist.length - 1 ? playlist[playlistIndex + 1] : null);

  let playerRoot: HTMLDivElement;
  let videoEl = $state<HTMLVideoElement | undefined>(undefined);
  let progressBarEl = $state<HTMLDivElement | null>(null);
  let footerEl = $state<HTMLElement | null>(null);
  let localSubInput: HTMLInputElement;
  let stageWidth = $state(0);
  let stageHeight = $state(0);
  let lockedStageH = 0;
  let imeLockedHeight = $state(0);
  let footerHeight = $state(0);
  let videoNaturalW = $state(0);
  let videoNaturalH = $state(0);
  let stageResizeObserver: ResizeObserver | null = null;

  let hls: Hls | null = null;
  let hlsSessionId = $state<string | null>(null);
  let heartbeatTimer: ReturnType<typeof setInterval> | null = null;
  let bufferTicker: ReturnType<typeof setInterval> | null = null;
  let boundTextTrack: TextTrack | null = null;
  let boundCueListener: (() => void) | null = null;
  let geometryRaf: number | null = null;
  let hideControlsTimer: ReturnType<typeof setTimeout> | null = null;
  let seekFeedbackTimer: ReturnType<typeof setTimeout> | null = null;
  let noticeTimer: ReturnType<typeof setTimeout> | null = null;
  let prefsSaveTimer: ReturnType<typeof setTimeout> | null = null;
  let barMoveRaf: number | null = null;
  let barMovePendingX = 0;
  let stageMoveRaf: number | null = null;
  let stageMovePending: { x: number; y: number; pointerId: number; pointerType: string } | null = null;
  let lastMouseRevealTs = 0;
  let progressBarRect: { left: number; width: number } | null = null;
  let resumeMapCache: Record<string, { sec: number; dur: number; at: number }> | null = null;
  let cachedProbeKey = '';
  let cachedProbeData: any = null;
  let blobUrls: string[] = [];
  let playGeneration = 0;
  let isDestroyed = false;

  // 媒体探测与播放策略
  let effectiveMount = $state('');
  let effectivePath = $state('');
  let playMode = $state('direct_play');
  let forceTranscode = $state(false);
  let directPlayUnsupported = $state(false);
  let skipFastDirectPlay = $state(false);
  let fallbackDisableMkv = $state(false);
  let fallbackDisableHevc = $state(false);
  let usingHls = $state(false);
  let hlsBaseSec = $state(0);
  let knownDurationSec = $state(0);
  let embeddedTitle = $state('');
  let probedIsInterlaced = false;
  let audioTracks = $state<TrackInfo[]>([]);
  let subtitleTracks = $state<TrackInfo[]>([]);
  let externalSubs = $state<LocalSubFile[]>([]);
  let selectedAudio = $state<number | null>(null);

  // 实时播放状态
  let isPlaying = $state(false);
  let hasPlayedOnce = $state(false);
  let isBufferingLoad = $state(true);
  let autoplayBlocked = $state(false);
  let loadPercent = $state(0);
  let loadSpeedBps = $state(0);
  let loadError = $state('');
  let currentSec = $state(0);
  let durationSec = $state(0);
  let bufferedSec = $state(0);
  let volume = $state(1);
  let muted = $state(false);
  let volumeHover = $state(false);
  let isFullscreen = $state(false);
  let isLocked = $state(false);
  let lockHintVisible = $state(false);
  let lockHintTimer: ReturnType<typeof setTimeout> | null = null;
  let playbackRate = $state(1);
  let skipIntervalSec = $state(10);
  let videoFit = $state<'contain' | 'cover'>('contain');
  let stageBrightness = $state(1);
  let controlsVisible = $state(true);
  let toastNotice = $state('');
  let seekFeedback = $state<{ side: 'left' | 'right' | 'center'; text: string } | null>(null);
  let showShortcuts = $state(false);
  let resumeBanner = $state<{ sec: number } | null>(null);
  let resumeBannerTimer: ReturnType<typeof setTimeout> | null = null;
  let lastResumeSaveTs = 0;
  let autoNextCountdown = $state<number | null>(null);
  let autoNextTimer: ReturnType<typeof setInterval> | null = null;
  let pendingDirectSeekSec = 0;
  let initInFlight = false;

  // 进度条悬停、拖拽与缩略图预览（支持鼠标悬停、拖拽及 PC 键盘左右键快进预览）
  let isHoveringBar = $state(false);
  let hoverBarPct = $state(0);
  let hoverBarSec = $state(0);
  let isDraggingBar = $state(false);
  let dragBarSec = $state(0);
  let previewThumbUrl = $state<string | null>(null);
  let previewDebounceTimer: ReturnType<typeof setTimeout> | null = null;
  let previewAbortCtrl: AbortController | null = null;
  let previewLastBucket = -1;
  const previewThumbCache = new Map<number, string>();

  // 顶栏双毛玻璃菜单与下钻子菜单状态（7movies 风格）
  type OpenMenu = 'none' | 'quality' | 'audio_sub';
  type SubMenu = 'root' | 'speed' | 'skip' | 'sub_style' | 'sub_sync' | 'online_sub';
  let openMenu = $state<OpenMenu>('none');
  let subMenu = $state<SubMenu>('root');
  const showCenterPlayBtn = $derived(
    (autoplayBlocked || (!isPlaying && hasPlayedOnce && !isBufferingLoad)) &&
      !loadError &&
      !isLocked &&
      openMenu === 'none',
  );

  // 实时统计浮层状态
  let showStats = $state(false);
  let lastFrameCount = 0;
  let lastFrameTs = 0;
  let lastBufferedEnd = 0;
  let lastBufferedTs = 0;
  let lastHlsFragLoaded = 0;
  let lastHlsFragTs = 0;
  let lastProgressTs = 0;
  let probedVideoCodec = $state<string | null>(null);
  let probedAudioCodec = $state<string | null>(null);
  let probedWidth = $state(0);
  let probedHeight = $state(0);
  let probedContainer = $state('');
  let probedFps = $state(0);
  let probedBitrateBps = $state(0);
  let hwPipeline = $state('remux');
  let liveWidth = $state(0);
  let liveHeight = $state(0);
  let liveFps = $state(0);
  let liveBitrateBps = $state(0);
  let totalFrames = $state(0);
  let droppedFrames = $state(0);
  let bufferAheadSec = $state(0);

  // 字幕系统状态
  let subEnabled = $state(true);
  let userDisabledSub = $state(false);
  let subScale = $state(1.0);
  let subOffsetSec = $state(0);
  let activeCueLines = $state<string[]>([]);
  type SubSource =
    | { kind: 'none' }
    | { kind: 'embedded'; index: number; label: string }
    | { kind: 'external'; path: string; label: string }
    | { kind: 'vtt_text'; rawVtt: string; label: string };
  let activeSubSource = $state<SubSource>({ kind: 'none' });
  let lastSubSource = $state<SubSource>({ kind: 'none' });
  let onlineLang = $state<'zh-cn' | 'zh-tw' | 'en' | 'ja' | 'ko' | 'all'>('zh-cn');
  let onlineQuery = $state('');
  let onlineSearching = $state(false);
  let applyingSubId = $state<string | null>(null);
  let onlineResults = $state<SubtitleCandidate[]>([]);
  let onlineError = $state('');
  let matchedMeta = $state<{ imdbId?: string | null; englishTitle?: string | null } | null>(null);
  let saveBesideVideo = $state(false);

  // 移动端纯触屏长按倍速（左右滑调速 + 下滑锁定倍速 + 再次长按取消）+ 桌面左键长按倍速/锁定 + 横向 Seek + 纵向亮度/音量
  const TOUCH_BOOST_RATES = [0.5, 0.75, 1, 1.25, 1.5, 2, 2.5, 3, 4];
  const BOOST_LOCK_THRESHOLD_PX = 64;
  const BOOST_LOCK_HYSTERESIS_PX = 48;
  let touchBoostActive = $state(false);
  let touchBoostIsMouse = $state(false);
  let touchBoostRate = $state(2);
  let touchBoostDragY = $state(0);
  let touchBoostWillLock = $state(false);
  let speedBoostLocked = $state(false);
  let lockedBoostReturnRate = 1;
  let lockConfirmBurstSeq = $state(0);
  let lockConfirmVisible = $state(false);
  let lockConfirmTimer: ReturnType<typeof setTimeout> | null = null;
  let boostUnlockFeedback = $state<{ rate: number; seq: number } | null>(null);
  let boostUnlockTimer: ReturnType<typeof setTimeout> | null = null;
  let boostUnlockHoldConsumed = false;
  let centerTapFeedback = $state<{ kind: 'play' | 'pause'; seq: number } | null>(null);
  let centerTapTimer: ReturnType<typeof setTimeout> | null = null;
  let touchBoostTimer: ReturnType<typeof setTimeout> | null = null;
  let touchBoostPointerId: number | null = null;
  let stageTouchStarted = false;
  let mouseBoostPending = false;
  let mouseStartX = 0;
  let mouseStartY = 0;
  let mouseCurrentX = 0;
  let mouseCurrentY = 0;
  let touchStartX = 0;
  let touchStartY = 0;
  let touchCurrentX = 0;
  let touchCurrentY = 0;
  let touchBoostAnchorX = 0;
  let touchBoostAnchorY = 0;
  let touchBoostBaseRate = 2;
  let touchBoostPreRate = 1;
  let touchSwipeScrubbing = false;
  let touchSwipeMode: 'none' | 'seek' | 'volume' | 'brightness' = 'none';
  let touchSwipeStartVal = 1;
  let touchSwipeStartSec = 0;
  let touchSwipeTargetSec = 0;
  let touchSwipePreviewSec = $state<number | null>(null);
  let suppressNextTapUntil = 0;
  let lastTouchTs = 0;
  let lastTapInfo: { ts: number; zone: 'left' | 'center' | 'right' } | null = null;
  let singleTapTimer: ReturnType<typeof setTimeout> | null = null;

  const boostLockProgress = $derived(Math.max(0, Math.min(1, touchBoostDragY / BOOST_LOCK_THRESHOLD_PX)));
  // 渐近阻尼橡胶带位移（整体平滑下移，零元素重叠）
  const boostCapsuleOffsetY = $derived(
    touchBoostDragY <= 0 ? 0 : Math.round(18 * (1 - Math.exp(-touchBoostDragY / 44)) * 10) / 10,
  );
  const showLockedSpeedPill = $derived(
    speedBoostLocked &&
      !touchBoostActive &&
      !isLocked &&
      playbackRate !== 1 &&
      (lockConfirmVisible || controlsVisible) &&
      !toastNotice &&
      !boostUnlockFeedback,
  );

  // PC 端键盘左右键快进/快退状态机（捕获阶段接管 + 连按累加防抖 + 长按平滑步进 + 进度条实时联动）
  let keySeekActive = false;
  let keySeekDir: 'left' | 'right' = 'right';
  let keySeekBaseSec = 0;
  let keySeekDeltaSec = 0;
  let keySeekHoldStartTs = 0;
  let keySeekLastStepTs = 0;
  let keySeekIsHolding = false;
  let keySeekCommitTimer: ReturnType<typeof setTimeout> | null = null;
  let keySeekPreviewSec = $state<number | null>(null);
  let keySeekPreviewHoldTimer: ReturnType<typeof setTimeout> | null = null;
  let keySeekDeltaLabel = $state('');

  const isAudioOnlyFile = $derived(/\.(mp3|flac|wav|ogg|m4a|aac|opus)$/i.test(path));
  const displayName = $derived(
    (title || effectivePath || path || appStore.t('player.defaultTitle')).split('/').pop() ||
      appStore.t('player.defaultTitle')
  );
  const totalDuration = $derived(
    knownDurationSec > 1 ? knownDurationSec : Number.isFinite(durationSec) && durationSec > 0 ? durationSec : 0
  );
  const displayCurrentSec = $derived(
    isDraggingBar
      ? dragBarSec
      : keySeekPreviewSec !== null
        ? keySeekPreviewSec
        : touchSwipePreviewSec !== null
          ? touchSwipePreviewSec
          : currentSec
  );
  const playedPct = $derived(totalDuration > 0 ? Math.min(100, Math.max(0, (displayCurrentSec / totalDuration) * 100)) : 0);
  const isServerTranscodeSelected = $derived(
    forceTranscode || directPlayUnsupported || usingHls || playMode !== 'direct_play'
  );
  const playbackResolutionText = $derived.by(() => {
    const w = liveWidth || probedWidth;
    const h = liveHeight || probedHeight;
    return w > 0 && h > 0 ? `${w} × ${h}` : '—';
  });
  const playbackFormatText = $derived.by(() => {
    const cont = probedContainer || '';
    const codecs = [probedVideoCodec?.toUpperCase(), probedAudioCodec?.toUpperCase()].filter(Boolean).join(' / ');
    if (cont && codecs) return `${cont} · ${codecs}`;
    return cont || codecs || '—';
  });
  const previewVisible = $derived(
    totalDuration > 0 && (isHoveringBar || isDraggingBar || keySeekPreviewSec !== null)
  );
  const previewTargetSec = $derived(
    isDraggingBar
      ? dragBarSec
      : keySeekPreviewSec !== null
        ? keySeekPreviewSec
        : hoverBarSec
  );
  const previewTargetPct = $derived(
    totalDuration > 0
      ? Math.min(100, Math.max(0, (previewTargetSec / totalDuration) * 100))
      : hoverBarPct
  );
  const previewAspectRatio = $derived.by(() => {
    const w = videoNaturalW || probedWidth;
    const h = videoNaturalH || probedHeight;
    if (w > 0 && h > 0) {
      return Math.max(1.25, Math.min(2.35, w / h));
    }
    return 16 / 9;
  });
  const bufferedPct = $derived(totalDuration > 0 ? Math.min(100, Math.max(0, (bufferedSec / totalDuration) * 100)) : 0);

  // 字幕严格锚定在真实视频画面底部安全基线（以 top 像素固定，绝不随控制栏显隐或输入法弹出而跑位）
  const subtitleLayout = $derived.by(() => {
    const sw = stageWidth || (typeof window !== 'undefined' ? window.innerWidth : 1280);
    const sh = stageHeight || (typeof window !== 'undefined' ? window.innerHeight : 720);
    const vw = videoNaturalW || probedWidth;
    const vh = videoNaturalH || probedHeight;

    let renderedW = sw;
    let renderedH = sh;
    let videoBottom = sh;
    let sideInset = 0;

    if (videoFit === 'contain' && vw > 0 && vh > 0 && sw > 0 && sh > 0) {
      const vAspect = vw / vh;
      const sAspect = sw / sh;
      if (vAspect > sAspect) {
        renderedW = sw;
        renderedH = sw / vAspect;
        const videoTop = Math.max(0, (sh - renderedH) / 2);
        videoBottom = videoTop + renderedH;
      } else {
        renderedH = sh;
        renderedW = sh * vAspect;
        videoBottom = sh;
        sideInset = Math.max(0, (sw - renderedW) / 2);
      }
    }

    const insetFromVideoBottom = Math.round(Math.max(12, Math.min(44, renderedH * 0.055)));
    const baselineY = Math.max(48, Math.min(sh - 12, Math.round(videoBottom - insetFromVideoBottom)));
    const baseFontPx = Math.max(14, Math.min(26, Math.min(renderedW * 0.036, renderedH * 0.05)));
    const fontSizePx = Math.round(baseFontPx * subScale * 10) / 10;

    return {
      baselineY,
      sideInsetPx: Math.round(sideInset + 16),
      fontSizePx,
    };
  });
  const pipSupported = $derived(
    typeof document !== 'undefined' &&
      (Boolean((document as any).pictureInPictureEnabled) ||
        Boolean(videoEl && typeof (videoEl as any).webkitSupportsPresentationMode === 'function'))
  );
  const subtitleBadgeText = $derived.by(() => {
    const parts: string[] = [];
    if (probedHeight > 0) parts.push(`${probedHeight}p`);
    if (probedVideoCodec) parts.push(probedVideoCodec.toUpperCase());
    if (usingHls || playMode !== 'direct_play') {
      parts.push(playMode === 'direct_stream_remux' && !forceTranscode ? 'Remux' : 'HLS');
    } else {
      parts.push('Direct');
    }
    return parts.join(' · ');
  });

  const HW_PIPELINE_LABELS: Record<string, string> = {
    nvenc: 'NVIDIA NVENC',
    vaapi: 'Intel / AMD VAAPI',
    qsv: 'Intel Quick Sync',
    amf: 'AMD AMF',
    rkmpp: 'Rockchip MPP',
    v4l2m2m: 'V4L2 M2M',
    videotoolbox: 'Apple VideoToolbox',
    cpu: 'CPU (x264)',
    remux: 'Remux',
  };

  const statsDecodeInfo = $derived.by(() => {
    const vc = (probedVideoCodec || '').toUpperCase() || '—';
    const ac = (probedAudioCodec || '').toUpperCase() || '—';
    const ct = probedContainer || '—';
    if (!usingHls && playMode === 'direct_play') {
      return {
        modeText: appStore.t('player.statsDirectMode'),
        decodeText: appStore.t('player.statsDirectDecode', { vc, ac, ct }),
        badgeClass: 'bg-emerald-500/18 text-emerald-300 border-emerald-400/25',
      };
    }
    if (playMode === 'direct_stream_remux' && !forceTranscode) {
      return {
        modeText: appStore.t('player.statsRemuxMode'),
        decodeText: appStore.t('player.statsRemuxDecode', { vc, ac, ct }),
        badgeClass: 'bg-sky-500/18 text-sky-300 border-sky-400/25',
      };
    }
    const hwLabel = HW_PIPELINE_LABELS[hwPipeline] || hwPipeline || 'CPU (x264)';
    return {
      modeText: appStore.t('player.statsTranscodeMode', { hw: hwLabel }),
      decodeText: appStore.t('player.statsTranscodeDecode', { vc, ac }),
      badgeClass:
        hwPipeline === 'cpu'
          ? 'bg-amber-500/18 text-amber-200 border-amber-400/25'
          : 'bg-sky-500/18 text-sky-300 border-sky-400/25',
    };
  });

  const SUB_LANG_OPTIONS = $derived<Array<{ value: 'zh-cn' | 'zh-tw' | 'en' | 'ja' | 'ko' | 'all'; label: string }>>([
    { value: 'zh-cn', label: '简体中文' },
    { value: 'zh-tw', label: '繁體中文' },
    { value: 'en', label: 'English' },
    { value: 'ja', label: '日本語' },
    { value: 'ko', label: '한국어' },
    { value: 'all', label: appStore.t('player.allLangs') },
  ]);

  const SPEED_OPTIONS = [0.5, 0.75, 1, 1.25, 1.5, 2, 2.5, 3];
  const SKIP_OPTIONS = [5, 10, 15, 30];

  function loadPlayerPrefs() {
    try {
      const raw = localStorage.getItem(PREFS_STORAGE_KEY);
      if (!raw) return;
      const p = JSON.parse(raw) as Partial<{
        volume: number;
        muted: boolean;
        skipIntervalSec: number;
        subScale: number;
        videoFit: 'contain' | 'cover';
      }>;
      if (typeof p.volume === 'number' && Number.isFinite(p.volume)) {
        volume = Math.max(0, Math.min(1, p.volume));
      }
      if (typeof p.muted === 'boolean') muted = p.muted;
      if (typeof p.skipIntervalSec === 'number' && SKIP_OPTIONS.includes(p.skipIntervalSec)) {
        skipIntervalSec = p.skipIntervalSec;
      }
      if (typeof p.subScale === 'number' && p.subScale >= 0.6 && p.subScale <= 2.0) {
        subScale = p.subScale;
      }
      if (p.videoFit === 'contain' || p.videoFit === 'cover') {
        videoFit = p.videoFit;
      }
    } catch {}
  }

  function flushPlayerPrefs() {
    if (prefsSaveTimer) {
      clearTimeout(prefsSaveTimer);
      prefsSaveTimer = null;
    }
    try {
      localStorage.setItem(
        PREFS_STORAGE_KEY,
        JSON.stringify({ volume, muted, skipIntervalSec, subScale, videoFit }),
      );
    } catch {}
  }

  function savePlayerPrefs(immediate = false) {
    if (immediate) {
      flushPlayerPrefs();
      return;
    }
    if (prefsSaveTimer) clearTimeout(prefsSaveTimer);
    prefsSaveTimer = setTimeout(() => {
      prefsSaveTimer = null;
      flushPlayerPrefs();
    }, 250);
  }

  function getResumeMap(): Record<string, { sec: number; dur: number; at: number }> {
    if (resumeMapCache) return resumeMapCache;
    try {
      const raw = localStorage.getItem(RESUME_STORAGE_KEY);
      resumeMapCache = raw ? (JSON.parse(raw) as Record<string, { sec: number; dur: number; at: number }>) : {};
    } catch {
      resumeMapCache = {};
    }
    return resumeMapCache;
  }

  function readResumeSec(mediaKey: string): number {
    const map = getResumeMap();
    const rec = map[mediaKey];
    if (!rec || typeof rec.sec !== 'number' || rec.sec < 5) return 0;
    if (rec.dur > 30 && rec.sec >= rec.dur * 0.95) return 0;
    return Math.floor(rec.sec);
  }

  function persistResumeProgress(forceClear = false) {
    const key = activeMediaKey || `${mount}\0${path}`;
    if (!key) return;
    try {
      const map = getResumeMap();
      const cur = getCurrentAbsSec();
      const dur = totalDuration;
      if (forceClear || (dur > 30 && cur >= dur * 0.95)) {
        if (key in map) {
          delete map[key];
          localStorage.setItem(RESUME_STORAGE_KEY, JSON.stringify(map));
        }
        return;
      }
      if (dur <= 30 || cur < 5) return;
      map[key] = { sec: Math.floor(cur), dur: Math.floor(dur), at: Date.now() };
      const entries = Object.entries(map);
      if (entries.length > 120) {
        entries.sort((a, b) => (b[1]?.at || 0) - (a[1]?.at || 0));
        resumeMapCache = Object.fromEntries(entries.slice(0, 120));
        localStorage.setItem(RESUME_STORAGE_KEY, JSON.stringify(resumeMapCache));
      } else {
        localStorage.setItem(RESUME_STORAGE_KEY, JSON.stringify(map));
      }
    } catch {}
  }

  function clearAutoNext() {
    if (autoNextTimer) {
      clearInterval(autoNextTimer);
      autoNextTimer = null;
    }
    autoNextCountdown = null;
  }

  function switchEpisode(item: PlaylistItem | null) {
    if (!item || !onSelectMedia) return;
    clearAutoNext();
    speedBoostLocked = false;
    clearLockConfirmBurst();
    clearBoostUnlockFeedback();
    persistResumeProgress(false);
    onSelectMedia(item.mount || mount, item.path);
  }

  function startAutoNextCountdown() {
    clearAutoNext();
    if (!nextMediaItem || !onSelectMedia) return;
    autoNextCountdown = 5;
    autoNextTimer = setInterval(() => {
      if (autoNextCountdown === null) {
        clearAutoNext();
        return;
      }
      if (autoNextCountdown <= 1) {
        const nextItem = nextMediaItem;
        clearAutoNext();
        switchEpisode(nextItem);
        return;
      }
      autoNextCountdown -= 1;
    }, 1000);
  }

  function stepFrame(dir: -1 | 1) {
    if (!videoEl || !videoEl.paused || videoEl.readyState < 2) return;
    const fps = liveFps > 5 ? liveFps : probedFps > 5 ? probedFps : 30;
    const frameSec = 1 / fps;
    const next = clampAbsSec(getCurrentAbsSec() + dir * frameSec);
    if (usingHls) {
      const local = next - hlsBaseSec;
      if (local >= 0) videoEl.currentTime = local;
    } else {
      videoEl.currentTime = next;
    }
    currentSec = next;
    const ms = Math.floor((next % 1) * 1000);
    const label = `${fmtClock(next)}.${String(ms).padStart(3, '0')}`;
    showSeekHud('center', appStore.t(dir < 0 ? 'player.framePrev' : 'player.frameNext', { time: label }), 700);
  }

  function syncMediaSession() {
    if (typeof navigator === 'undefined' || !('mediaSession' in navigator)) return;
    try {
      const ms = navigator.mediaSession;
      if (typeof MediaMetadata !== 'undefined') {
        ms.metadata = new MediaMetadata({
          title: displayName,
          artist: appStore.ui.site_title || 'KoraFS',
        });
      }
      ms.setActionHandler('play', () => togglePlay());
      ms.setActionHandler('pause', () => togglePlay());
      ms.setActionHandler('seekbackward', () => stepSeek(-skipIntervalSec, 'left'));
      ms.setActionHandler('seekforward', () => stepSeek(skipIntervalSec, 'right'));
      ms.setActionHandler('previoustrack', prevMediaItem ? () => switchEpisode(prevMediaItem) : null);
      ms.setActionHandler('nexttrack', nextMediaItem ? () => switchEpisode(nextMediaItem) : null);
      ms.setActionHandler('seekto', (details) => {
        if (typeof details.seekTime === 'number') seekAbsoluteSec(details.seekTime);
      });
    } catch {}
  }

  const fmtClock = formatClock;

  function fmtTransferSpeed(bps: number): string {
    if (!bps || bps <= 0) return '0 KB/s';
    if (bps >= 1024 * 1024) return `${(bps / (1024 * 1024)).toFixed(1)} MB/s`;
    return `${Math.max(1, Math.round(bps / 1024))} KB/s`;
  }

  const fmtBitrate = (bitsPerSec: number) => formatBitrate(bitsPerSec, '—');

  function fmtBoostRate(rate: number): string {
    return Number.isInteger(rate) ? `${rate}.0` : String(rate);
  }

  function subCnPriority(text: string): number {
    const s = (text || '').toLowerCase();
    if (/(zh[-_]?cn|chs|zh[-_]?hans|简体|简中|中英|双语|\.cn\b|\bsc\b)/.test(s)) return 3;
    if (/(zh|chi|zho|cht|zh[-_]?tw|zh[-_]?hk|繁体|中文|\btc\b)/.test(s)) return 2;
    return 0;
  }

  function clearToastNotice() {
    if (noticeTimer) {
      clearTimeout(noticeTimer);
      noticeTimer = null;
    }
    toastNotice = '';
  }

  function clearLockConfirmBurst() {
    if (lockConfirmTimer) {
      clearTimeout(lockConfirmTimer);
      lockConfirmTimer = null;
    }
    lockConfirmBurstSeq = 0;
    lockConfirmVisible = false;
  }

  function triggerLockConfirmBurst() {
    clearLockConfirmBurst();
    lockConfirmBurstSeq = Date.now();
    lockConfirmVisible = true;
    lockConfirmTimer = setTimeout(() => {
      lockConfirmVisible = false;
      lockConfirmBurstSeq = 0;
      lockConfirmTimer = null;
    }, 1300);
  }

  function clearBoostUnlockFeedback() {
    if (boostUnlockTimer) {
      clearTimeout(boostUnlockTimer);
      boostUnlockTimer = null;
    }
    boostUnlockFeedback = null;
  }

  function showBoostUnlockFeedback(rate: number) {
    clearToastNotice();
    clearLockConfirmBurst();
    clearBoostUnlockFeedback();
    boostUnlockFeedback = { rate, seq: Date.now() };
    boostUnlockTimer = setTimeout(() => {
      boostUnlockFeedback = null;
      boostUnlockTimer = null;
    }, 1080);
  }

  function showToast(msg: string, ttlMs = 1600) {
    clearBoostUnlockFeedback();
    toastNotice = msg;
    if (noticeTimer) clearTimeout(noticeTimer);
    noticeTimer = setTimeout(() => {
      toastNotice = '';
      noticeTimer = null;
    }, ttlMs);
  }

  function showSeekHud(side: 'left' | 'right' | 'center', text: string, ttlMs = 650) {
    seekFeedback = { side, text };
    if (seekFeedbackTimer) clearTimeout(seekFeedbackTimer);
    if (ttlMs > 0) {
      seekFeedbackTimer = setTimeout(() => {
        seekFeedback = null;
      }, ttlMs);
    }
  }

  function hideControlsNow() {
    controlsVisible = false;
    isHoveringBar = false;
    volumeHover = false;
  }

  function revealControls(autoHide = true) {
    if (isLocked) {
      lockHintVisible = true;
      if (lockHintTimer) clearTimeout(lockHintTimer);
      lockHintTimer = setTimeout(() => (lockHintVisible = false), 2200);
      return;
    }
    if (!isDraggingBar && keySeekPreviewSec === null && touchSwipePreviewSec === null && videoEl && !initInFlight) {
      currentSec = getCurrentAbsSec();
    }
    controlsVisible = true;
    if (hideControlsTimer) {
      clearTimeout(hideControlsTimer);
      hideControlsTimer = null;
    }
    if (autoHide && isPlaying && openMenu === 'none' && !isDraggingBar) {
      hideControlsTimer = setTimeout(() => {
        if (isPlaying && openMenu === 'none' && !isDraggingBar && !volumeHover) {
          hideControlsNow();
        }
      }, 2800);
    }
  }

  function toggleMenu(menu: OpenMenu) {
    if (singleTapTimer) {
      clearTimeout(singleTapTimer);
      singleTapTimer = null;
    }
    if (openMenu === menu) {
      openMenu = 'none';
      subMenu = 'root';
      revealControls(true);
    } else {
      openMenu = menu;
      subMenu = 'root';
      if (!isDraggingBar && keySeekPreviewSec === null && touchSwipePreviewSec === null && videoEl && !initInFlight) {
        currentSec = getCurrentAbsSec();
      }
      controlsVisible = true;
      if (hideControlsTimer) {
        clearTimeout(hideControlsTimer);
        hideControlsTimer = null;
      }
      if (menu === 'quality') sampleLivePlaybackStats();
    }
  }

  function closeMenus() {
    if (openMenu !== 'none') {
      openMenu = 'none';
      subMenu = 'root';
      revealControls(true);
    }
  }

  function detectMediaCaps() {
    const raw = getRawMediaCaps();
    return {
      hevcOk: !fallbackDisableHevc && raw.hevc,
      hevc10Ok: !fallbackDisableHevc && raw.hevc10,
      vp9Ok: raw.vp9Ok,
      av1Ok: raw.av1Ok,
      mkvOk: !fallbackDisableMkv && raw.mkv,
      ac3Ok: raw.ac3Ok,
      eac3Ok: raw.eac3Ok,
    };
  }

  function parseVttTime(ts: string): number {
    const p = ts.trim().replace(',', '.').split(':');
    if (p.length === 3) return Number(p[0]) * 3600 + Number(p[1]) * 60 + Number(p[2]);
    if (p.length === 2) return Number(p[0]) * 60 + Number(p[1]);
    return Number(p[0]) || 0;
  }

  function formatVttTime(sec: number): string {
    const totalMs = Math.round(Math.max(0, sec) * 1000);
    const h = Math.floor(totalMs / 3_600_000);
    const m = Math.floor((totalMs % 3_600_000) / 60_000);
    const s = Math.floor((totalMs % 60_000) / 1000);
    const ms = totalMs % 1000;
    return `${String(h).padStart(2, '0')}:${String(m).padStart(2, '0')}:${String(s).padStart(2, '0')}.${String(ms).padStart(3, '0')}`;
  }

  function shiftVttText(vtt: string, shiftSec: number): string {
    if (Math.abs(shiftSec) < 0.001) return vtt;
    const blocks = vtt.split(/\r?\n\r?\n/);
    const out: string[] = [];
    const cueRe = /(\d{1,2}:\d{2}(?::\d{2})?[.,]\d{3})\s*-->\s*(\d{1,2}:\d{2}(?::\d{2})?[.,]\d{3})/;
    for (const block of blocks) {
      const m = block.match(cueRe);
      if (!m) {
        out.push(block);
        continue;
      }
      const nextStart = parseVttTime(m[1]) + shiftSec;
      const nextEnd = parseVttTime(m[2]) + shiftSec;
      if (nextEnd <= 0) continue;
      out.push(
        block.replace(cueRe, `${formatVttTime(Math.max(0, nextStart))} --> ${formatVttTime(nextEnd)}`)
      );
    }
    return out.join('\n\n');
  }

  function assTimeToVtt(t: string): string {
    const m = t.trim().match(/^(\d+):(\d{1,2}):(\d{1,2})[.,](\d{1,3})$/);
    if (!m) return '00:00:00.000';
    const h = m[1].padStart(2, '0');
    const min = m[2].padStart(2, '0');
    const sec = m[3].padStart(2, '0');
    const frac = m[4].length === 1 ? `${m[4]}00` : m[4].length === 2 ? `${m[4]}0` : m[4].slice(0, 3);
    return `${h}:${min}:${sec}.${frac}`;
  }

  function assToVtt(clean: string): string {
    const lines = clean.split('\n');
    let inEvents = false;
    let startIdx = 1;
    let endIdx = 2;
    let textIdx = 9;
    const cues: string[] = [];

    for (const rawLine of lines) {
      const line = rawLine.trim();
      if (!line) continue;
      if (line.startsWith('[') && line.endsWith(']')) {
        inEvents = line.toLowerCase() === '[events]';
        continue;
      }
      if (inEvents && /^Format\s*:/i.test(line)) {
        const fields = line
          .slice(line.indexOf(':') + 1)
          .split(',')
          .map((s) => s.trim().toLowerCase());
        const si = fields.indexOf('start');
        const ei = fields.indexOf('end');
        const ti = fields.indexOf('text');
        if (si >= 0) startIdx = si;
        if (ei >= 0) endIdx = ei;
        if (ti >= 0) textIdx = ti;
        continue;
      }
      if (!/^Dialogue\s*:/i.test(line)) continue;
      const body = line.slice(line.indexOf(':') + 1);
      const parts: string[] = [];
      let pos = 0;
      for (let i = 0; i < textIdx; i++) {
        const comma = body.indexOf(',', pos);
        if (comma === -1) break;
        parts.push(body.slice(pos, comma).trim());
        pos = comma + 1;
      }
      parts.push(body.slice(pos));
      const startRaw = parts[startIdx];
      const endRaw = parts[endIdx];
      const textRaw = parts[textIdx] || '';
      if (!startRaw || !endRaw) continue;
      // 跳过 ASS 矢量绘图指令行（\p1 等），避免把坐标数字当作台词渲染到画面
      if (/\{[^}]*\\p[1-9]\d*/.test(textRaw)) continue;
      const text = textRaw
        .replace(/\{[^}]*\}/g, '')
        .replace(/\\[Nn]/g, '\n')
        .replace(/\\h/g, ' ')
        .trim();
      if (!text) continue;
      cues.push(`${assTimeToVtt(startRaw)} --> ${assTimeToVtt(endRaw)}\n${text}`);
    }
    return `WEBVTT\n\n${cues.join('\n\n')}`;
  }

  function srtToVtt(raw: string): string {
    const clean = raw.replace(/^\uFEFF/, '').replace(/\r\n/g, '\n').replace(/\r/g, '\n');
    if (clean.trimStart().startsWith('WEBVTT')) return clean;
    if (/^\[Script Info\]/im.test(clean) || /^Dialogue\s*:/im.test(clean)) {
      return assToVtt(clean);
    }
    const body = clean.replace(
      /(\d{1,2}):(\d{2}:\d{2}),(\d{3})/g,
      (_m, h: string, rest: string, ms: string) => `${h.padStart(2, '0')}:${rest}.${ms}`
    );
    return `WEBVTT\n\n${body}`;
  }

  function makeVttBlobUrl(vttText: string): string {
    while (blobUrls.length > 0) {
      const old = blobUrls.pop();
      if (old) URL.revokeObjectURL(old);
    }
    const blob = new Blob([vttText], { type: 'text/vtt;charset=utf-8' });
    const url = URL.createObjectURL(blob);
    blobUrls.push(url);
    return url;
  }

  function getCurrentAbsSec(): number {
    if (!usingHls && pendingDirectSeekSec > 0 && (!videoEl || videoEl.readyState < 1)) {
      return pendingDirectSeekSec;
    }
    if (!videoEl) return currentSec;
    return (usingHls ? hlsBaseSec : 0) + (Number.isFinite(videoEl.currentTime) ? videoEl.currentTime : 0);
  }

  function clampAbsSec(sec: number): number {
    const maxDur = totalDuration > 1 ? totalDuration : 999999;
    return Math.max(0, Math.min(maxDur, sec));
  }

  function seekAbsoluteSec(targetSec: number) {
    if (!videoEl) return;
    cancelPreviewThumb();
    const clamped = clampAbsSec(targetSec);
    if (initInFlight) {
      pendingDirectSeekSec = 0;
      currentSec = clamped;
      void initPlayback(clamped, { skipResume: true });
      return;
    }
    if (usingHls) {
      const localTarget = clamped - hlsBaseSec;
      const vidDur =
        Number.isFinite(videoEl.duration) && videoEl.duration > 0
          ? videoEl.duration
          : videoEl.seekable.length > 0
            ? videoEl.seekable.end(videoEl.seekable.length - 1)
            : 0;
      // 目标点位于当前 HLS 切片窗口内则直接精准跳转，否则平滑重启 HLS 会话到目标秒数
      if (localTarget >= 0 && vidDur > 0 && localTarget <= vidDur - 0.5) {
        videoEl.currentTime = localTarget;
        currentSec = clamped;
      } else {
        currentSec = clamped;
        void initPlayback(clamped, { skipResume: true });
      }
    } else {
      if (videoEl.readyState < 1) {
        pendingDirectSeekSec = clamped;
        currentSec = clamped;
      } else {
        pendingDirectSeekSec = 0;
        videoEl.currentTime = clamped;
        currentSec = clamped;
      }
    }
  }

  function restartFromBeginning() {
    if (resumeBannerTimer) {
      clearTimeout(resumeBannerTimer);
      resumeBannerTimer = null;
    }
    resumeBanner = null;
    pendingDirectSeekSec = 0;
    persistResumeProgress(true);
    currentSec = 0;

    if (initInFlight || (usingHls && hlsBaseSec > 0) || !videoEl || !videoEl.src) {
      void initPlayback(0, { skipResume: true });
      return;
    }

    if (videoEl.readyState >= 1) {
      try {
        videoEl.currentTime = 0;
      } catch {}
    }
    currentSec = 0;
    if (videoEl.paused) {
      const p = videoEl.play();
      if (p && typeof p.catch === 'function') p.catch(() => {});
    }
    revealControls(true);
  }

  function togglePlay() {
    if (!videoEl) return;
    if (videoEl.paused) {
      const p = videoEl.play();
      if (p && typeof p.catch === 'function') p.catch(() => {});
    } else {
      videoEl.pause();
    }
    revealControls(true);
  }

  function setSpeed(rate: number) {
    speedBoostLocked = false;
    clearLockConfirmBurst();
    clearBoostUnlockFeedback();
    playbackRate = rate;
    if (videoEl) {
      const v = videoEl as any;
      if ('preservesPitch' in v) v.preservesPitch = true;
      else if ('webkitPreservesPitch' in v) v.webkitPreservesPitch = true;
      videoEl.playbackRate = rate;
    }
    showToast(`${fmtBoostRate(rate)}×`, 900);
  }

  function cancelLockedBoostSpeed() {
    const target = lockedBoostReturnRate && lockedBoostReturnRate !== playbackRate ? lockedBoostReturnRate : 1;
    speedBoostLocked = false;
    playbackRate = target;
    if (videoEl) {
      const v = videoEl as any;
      if ('preservesPitch' in v) v.preservesPitch = true;
      else if ('webkitPreservesPitch' in v) v.webkitPreservesPitch = true;
      videoEl.playbackRate = target;
    }
    boostUnlockHoldConsumed = true;
    suppressNextTapUntil = Date.now() + 480;
    showBoostUnlockFeedback(target);
    try { navigator.vibrate?.(12); } catch {}
  }

  function triggerCenterTapFeedback(kind: 'play' | 'pause') {
    centerTapFeedback = { kind, seq: Date.now() };
    if (centerTapTimer) clearTimeout(centerTapTimer);
    centerTapTimer = setTimeout(() => {
      centerTapFeedback = null;
      centerTapTimer = null;
    }, 520);
  }

  function stepSeek(deltaSec: number, side: 'left' | 'right') {
    const target = clampAbsSec(getCurrentAbsSec() + deltaSec);
    seekAbsoluteSec(target);
    revealControls(true);
    const sign = deltaSec >= 0 ? '+' : '';
    showSeekHud(side, `${sign}${deltaSec}s · ${fmtClock(target)}`, 650);
  }

  function setVolumeVal(v: number, immediate = false) {
    const clamped = Math.max(0, Math.min(1, v));
    volume = clamped;
    muted = clamped === 0;
    if (videoEl) {
      videoEl.volume = clamped;
      videoEl.muted = muted;
    }
    savePlayerPrefs(immediate);
  }

  function toggleMute() {
    if (!videoEl) return;
    if (muted || volume === 0) {
      muted = false;
      if (volume === 0) volume = 0.8;
      videoEl.muted = false;
      videoEl.volume = volume;
    } else {
      muted = true;
      videoEl.muted = true;
    }
    savePlayerPrefs(true);
  }

  async function togglePip() {
    if (!videoEl) return;
    const v = videoEl as any;
    try {
      if (document.pictureInPictureElement) {
        await document.exitPictureInPicture();
      } else if (typeof v.requestPictureInPicture === 'function') {
        await v.requestPictureInPicture();
      } else if (typeof v.webkitSupportsPresentationMode === 'function' && v.webkitSupportsPresentationMode('picture-in-picture')) {
        v.webkitSetPresentationMode(v.webkitPresentationMode === 'picture-in-picture' ? 'inline' : 'picture-in-picture');
      }
    } catch {}
  }

  async function toggleFullscreen() {
    const doc = document as any;
    const curFs = doc.fullscreenElement || doc.webkitFullscreenElement;
    if (curFs) {
      try {
        await (doc.exitFullscreen?.() || doc.webkitExitFullscreen?.());
      } catch {}
      return;
    }
    const root = playerRoot as any;
    const v = videoEl as any;
    try {
      if (root?.requestFullscreen) {
        await root.requestFullscreen();
      } else if (root?.webkitRequestFullscreen) {
        await root.webkitRequestFullscreen();
      } else if (v?.webkitEnterFullscreen) {
        v.webkitEnterFullscreen();
      }
    } catch {}
  }

  function detachBoundTrackListener() {
    if (boundTextTrack && boundCueListener) {
      boundTextTrack.removeEventListener('cuechange', boundCueListener);
    }
    boundTextTrack = null;
    boundCueListener = null;
  }

  function sameCueLines(a: string[], b: string[]): boolean {
    if (a.length !== b.length) return false;
    for (let i = 0; i < a.length; i++) {
      if (a[i] !== b[i]) return false;
    }
    return true;
  }

  // 字幕加载与 TextTrack cue 同步
  function bindTrackCues(url: string | null, label: string) {
    detachBoundTrackListener();
    if (activeCueLines.length > 0) activeCueLines = [];
    if (!videoEl) return;
    videoEl.querySelectorAll('track[data-korafs-track]').forEach((el) => el.remove());
    if (!url) return;

    const track = document.createElement('track');
    track.setAttribute('data-korafs-track', '1');
    track.kind = 'subtitles';
    track.srclang = 'zh-CN';
    track.label = label || appStore.t('player.zhSub');
    track.src = url;
    track.default = true;
    videoEl.appendChild(track);

    const textTrack = track.track;
    if (textTrack) {
      textTrack.mode = isFullscreen && typeof (videoEl as any)?.webkitDisplayingFullscreen === 'boolean' && (videoEl as any).webkitDisplayingFullscreen ? 'showing' : 'hidden';
      const syncActiveCues = () => {
        if (!subEnabled) {
          if (activeCueLines.length > 0) activeCueLines = [];
          return;
        }
        const cues = textTrack.activeCues;
        if (!cues || cues.length === 0) {
          if (activeCueLines.length > 0) activeCueLines = [];
          return;
        }
        const lines: string[] = [];
        for (let i = 0; i < cues.length; i++) {
          const rawText = String((cues[i] as any)?.text || '')
            .replace(/<[^>]+>/g, '')
            .trim();
          if (rawText) lines.push(rawText);
        }
        if (!sameCueLines(activeCueLines, lines)) activeCueLines = lines;
      };
      boundTextTrack = textTrack;
      boundCueListener = syncActiveCues;
      textTrack.addEventListener('cuechange', syncActiveCues);
      track.addEventListener('load', syncActiveCues, { once: true });
    }
  }

  function applyActiveSubtitle() {
    if (!videoEl) return;
    if (!subEnabled || activeSubSource.kind === 'none') {
      bindTrackCues(null, '');
      return;
    }
    const shift = subOffsetSec - (usingHls ? hlsBaseSec : 0);
    if (activeSubSource.kind === 'embedded') {
      const m = effectiveMount || mount;
      const p = effectivePath || path;
      const url = `/api/v1/media/subtitle/extract?mount=${encodeURIComponent(m)}&path=${encodeURIComponent(p)}&index=${activeSubSource.index}&shift=${shift}`;
      bindTrackCues(url, activeSubSource.label);
    } else if (activeSubSource.kind === 'external') {
      const m = effectiveMount || mount;
      const url = `/api/v1/media/subtitle/file?mount=${encodeURIComponent(m)}&path=${encodeURIComponent(activeSubSource.path)}&shift=${shift}&vtt=true`;
      bindTrackCues(url, activeSubSource.label);
    } else if (activeSubSource.kind === 'vtt_text') {
      const shifted = shiftVttText(activeSubSource.rawVtt, shift);
      const url = makeVttBlobUrl(shifted);
      bindTrackCues(url, activeSubSource.label);
    }
  }

  async function selectEmbeddedSub(t: TrackInfo) {
    userDisabledSub = false;
    subEnabled = true;
    activeSubSource = { kind: 'embedded', index: t.index, label: `${t.language || appStore.t('player.embeddedTag')} (${t.codec})` };
    lastSubSource = activeSubSource;
    await applyActiveSubtitle();
  }

  async function selectExternalSub(s: LocalSubFile) {
    userDisabledSub = false;
    subEnabled = true;
    activeSubSource = { kind: 'external', path: s.path, label: s.name };
    lastSubSource = activeSubSource;
    await applyActiveSubtitle();
  }

  async function disableSub() {
    userDisabledSub = true;
    subEnabled = false;
    if (activeSubSource.kind !== 'none') {
      lastSubSource = activeSubSource;
    }
    activeSubSource = { kind: 'none' };
    await applyActiveSubtitle();
  }

  let subSearchSeq = 0;

  async function onLocalSubUpload(e: Event) {
    const file = (e.currentTarget as HTMLInputElement).files?.[0];
    if (!file) return;
    (e.currentTarget as HTMLInputElement).value = '';
    const reqKey = activeMediaKey;
    let text: string;
    try {
      text = await file.text();
    } catch {
      if (!isDestroyed && reqKey === activeMediaKey) showToast(appStore.t('player.loadFailed'));
      return;
    }
    if (isDestroyed || reqKey !== activeMediaKey) return;
    const vtt = srtToVtt(text);
    userDisabledSub = false;
    subEnabled = true;
    activeSubSource = { kind: 'vtt_text', rawVtt: vtt, label: file.name };
    lastSubSource = activeSubSource;
    applyActiveSubtitle();
    closeMenus();
    showToast(appStore.t('player.localSubLoaded', { name: file.name }));
  }

  async function searchOnlineSubtitles() {
    const reqKey = activeMediaKey;
    const seq = ++subSearchSeq;
    onlineSearching = true;
    onlineError = '';
    try {
      const m = effectiveMount || mount;
      const p = effectivePath || path;
      const params = new URLSearchParams({ filename: displayName, lang: onlineLang });
      if (onlineQuery.trim()) params.set('q', onlineQuery.trim());
      if (embeddedTitle.trim()) params.set('embedded_title', embeddedTitle.trim());
      if (m && p) {
        params.set('mount', m);
        params.set('path', p);
      }
      const res = await api<{
        query: {
          parsed_title: string;
          detected_title?: string | null;
          imdb_id?: string | null;
          os_moviehash?: string | null;
          file_hash?: string | null;
          xunlei_cid?: string | null;
        };
        items: SubtitleCandidate[];
      }>(`/media/subtitle/search?${params.toString()}`);
      if (isDestroyed || reqKey !== activeMediaKey || seq !== subSearchSeq) return;
      if (!onlineQuery.trim() && res.query?.detected_title) onlineQuery = res.query.detected_title;
      matchedMeta =
        res.query?.detected_title || res.query?.imdb_id || res.query?.xunlei_cid || res.query?.os_moviehash || res.query?.file_hash
          ? {
              imdbId:
                res.query.imdb_id ||
                (res.query.xunlei_cid || res.query.os_moviehash || res.query.file_hash ? appStore.t('player.fingerprint') : null),
              englishTitle: res.query.detected_title || null,
            }
          : null;
      onlineResults = res.items || [];
      if (onlineResults.length === 0) onlineError = appStore.t('player.onlineNoMatch');
    } catch (err: unknown) {
      if (isDestroyed || reqKey !== activeMediaKey || seq !== subSearchSeq) return;
      onlineError = (err instanceof Error ? err.message : '') || appStore.t('player.onlineSearchFail');
    } finally {
      if (!isDestroyed && reqKey === activeMediaKey && seq === subSearchSeq) onlineSearching = false;
    }
  }

  async function applyOnlineSubtitle(item: SubtitleCandidate) {
    if (applyingSubId) return;
    const reqKey = activeMediaKey;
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
          save_beside_video: !isReadonly && saveBesideVideo && Boolean(m && p),
          shift: 0,
        }),
      });
      if (isDestroyed || reqKey !== activeMediaKey) return;
      userDisabledSub = false;
      subEnabled = true;
      if (res.saved_path) {
        const fname = res.saved_path.split('/').pop() || res.saved_path;
        if (!externalSubs.some((e) => e.path === res.saved_path)) {
          externalSubs = [...externalSubs, { name: fname, path: res.saved_path, format: res.format }];
        }
        activeSubSource = { kind: 'external', path: res.saved_path, label: fname };
      } else {
        activeSubSource = { kind: 'vtt_text', rawVtt: res.vtt_content, label: item.title };
      }
      lastSubSource = activeSubSource;
      await applyActiveSubtitle();
      if (isDestroyed || reqKey !== activeMediaKey) return;
      showToast(appStore.t('player.subSwitched', { title: item.title }));
      subMenu = 'root';
    } catch (err: unknown) {
      if (isDestroyed || reqKey !== activeMediaKey) return;
      onlineError = (err instanceof Error ? err.message : '') || appStore.t('player.subDownloadFail');
    } finally {
      if (!isDestroyed && reqKey === activeMediaKey) applyingSubId = null;
    }
  }

  // 缓冲与实时码率采样
  function computeRealBufferAhead(v: HTMLVideoElement): { ahead: number; total: number } {
    const ct = v.currentTime || 0;
    let ahead = 0;
    let total = 0;
    for (let i = 0; i < v.buffered.length; i++) {
      const s = v.buffered.start(i);
      const e = v.buffered.end(i);
      total += Math.max(0, e - s);
      if (ct >= s - 0.5 && ct <= e + 0.5) {
        ahead = Math.max(ahead, e - ct);
      }
    }
    return { ahead, total };
  }

  function sampleDirectBufferSpeed(totalBufSec: number, now: number) {
    const estBps = probedBitrateBps > 0 ? probedBitrateBps / 8 : 650 * 1024;
    if (lastBufferedTs > 0 && now > lastBufferedTs + 120) {
      const dSec = totalBufSec - lastBufferedEnd;
      const dt = (now - lastBufferedTs) / 1000;
      if (dSec > 0.05 && dt > 0) {
        const bytesSec = Math.round((dSec * estBps) / dt);
        loadSpeedBps = loadSpeedBps > 0 ? Math.round(loadSpeedBps * 0.4 + bytesSec * 0.6) : bytesSec;
        lastProgressTs = now;
      }
    }
    lastBufferedEnd = totalBufSec;
    lastBufferedTs = now;
  }

  function sampleLivePlaybackStats() {
    if (!videoEl) return;
    if (videoEl.videoWidth > 0) liveWidth = videoEl.videoWidth;
    if (videoEl.videoHeight > 0) liveHeight = videoEl.videoHeight;

    const now = performance.now();
    if (typeof videoEl.getVideoPlaybackQuality === 'function') {
      const q = videoEl.getVideoPlaybackQuality();
      totalFrames = q.totalVideoFrames || 0;
      droppedFrames = q.droppedVideoFrames || 0;
      if (lastFrameTs > 0 && now > lastFrameTs + 300) {
        const df = Math.max(0, totalFrames - lastFrameCount);
        const dt = (now - lastFrameTs) / 1000;
        if (df > 0) liveFps = Math.round((df / dt) * 10) / 10;
      }
      lastFrameCount = totalFrames;
      lastFrameTs = now;
    }

    const { ahead, total } = computeRealBufferAhead(videoEl);
    bufferAheadSec = ahead;
    if (!hls) sampleDirectBufferSpeed(total, now);

    if (hls && Number.isFinite((hls as any).bandwidthEstimate) && (hls as any).bandwidthEstimate > 0) {
      liveBitrateBps = Math.round((hls as any).bandwidthEstimate);
    } else if (probedBitrateBps > 0 && liveBitrateBps === 0) {
      liveBitrateBps = probedBitrateBps;
    }
  }

  function stopBufferTicker() {
    if (bufferTicker) {
      clearInterval(bufferTicker);
      bufferTicker = null;
    }
  }

  function startBufferTicker() {
    if (bufferTicker) return;
    bufferTicker = setInterval(() => {
      if (!isBufferingLoad || isDestroyed || !videoEl) {
        stopBufferTicker();
        return;
      }
      const { ahead, total } = computeRealBufferAhead(videoEl);
      bufferAheadSec = ahead;
      const now = performance.now();
      const targetBuf = usingHls ? 2.5 : 4.0;
      const rawPct = ahead > 0 ? Math.min(99, Math.max(1, Math.round((ahead / targetBuf) * 99))) : videoEl.readyState >= 2 ? 60 : loadPercent;
      if (videoEl.readyState >= 3) {
        loadPercent = 100;
        if (hasPlayedOnce) {
          isBufferingLoad = false;
          stopBufferTicker();
          return;
        }
      } else if (rawPct > loadPercent) {
        loadPercent = rawPct;
      }
      if (!hls) sampleDirectBufferSpeed(total, now);
      if (now - lastProgressTs > 2500 && loadSpeedBps > 0 && ahead <= 0) loadSpeedBps = 0;
    }, 150);
  }

  // 会话清理（统一异步 keepalive 释放，避免 Seek / 切轨串行阻塞）
  function sendStopHlsSession(id: string) {
    if (!id || typeof fetch !== 'function') return;
    try {
      fetch(`/api/v1/media/hls/${encodeURIComponent(id)}`, {
        method: 'DELETE',
        credentials: 'include',
        keepalive: true,
      }).catch(() => {});
    } catch {}
  }

  function killMediaElement(el: HTMLMediaElement | null | undefined) {
    if (!el) return;
    try {
      el.pause();
      el.removeAttribute('src');
      el.load();
    } catch {}
  }

  function stopSession() {
    stopBufferTicker();
    if (heartbeatTimer) {
      clearInterval(heartbeatTimer);
      heartbeatTimer = null;
    }
    if (hls) {
      try { hls.stopLoad(); } catch {}
      try { hls.destroy(); } catch {}
      hls = null;
    }
    if (hlsSessionId) {
      const id = hlsSessionId;
      hlsSessionId = null;
      sendStopHlsSession(id);
    }
  }

  function forceStopAllMedia() {
    isDestroyed = true;
    playGeneration++;
    endTouchBoost(true);
    clearLockConfirmBurst();
    clearBoostUnlockFeedback();
    cancelKeyboardSeek();
    stopSession();
    killMediaElement(videoEl);
  }

  function handleClose() {
    if (isFullscreen) {
      void toggleFullscreen();
      return;
    }
    clearAutoNext();
    persistResumeProgress(false);
    forceStopAllMedia();
    onClose();
  }

  // 主播放初始化流程（保留 Fast DirectPlay + 自动探测降级 + HLS 完整能力 + 断点续播记忆）
  async function initPlayback(startSec = 0, opts?: { skipResume?: boolean }) {
    if (isDestroyed) return;
    clearAutoNext();
    const nextMediaKey = `${mount}\0${path}`;
    let effectiveStartSec = startSec;
    if (nextMediaKey !== activeMediaKey) {
      if (activeMediaKey) persistResumeProgress(false);
      activeMediaKey = nextMediaKey;
      resumeBanner = null;
      if (resumeBannerTimer) {
        clearTimeout(resumeBannerTimer);
        resumeBannerTimer = null;
      }
      for (const u of previewThumbCache.values()) {
        try { URL.revokeObjectURL(u); } catch {}
      }
      previewThumbCache.clear();
      previewThumbUrl = null;
      previewLastBucket = -1;
      for (const u of blobUrls) {
        try { URL.revokeObjectURL(u); } catch {}
      }
      blobUrls = [];
      directPlayUnsupported = false;
      skipFastDirectPlay = false;
      fallbackDisableHevc = false;
      fallbackDisableMkv = false;
      forceTranscode = false;
      selectedAudio = null;
      activeSubSource = { kind: 'none' };
      lastSubSource = { kind: 'none' };
      userDisabledSub = false;
      subEnabled = false;
      subOffsetSec = 0;
      knownDurationSec = 0;
      onlineResults = [];
      onlineQuery = '';
      onlineError = '';
      matchedMeta = null;
      probedContainer = '';
      cachedProbeKey = '';
      cachedProbeData = null;
      if (effectiveStartSec === 0 && !opts?.skipResume) {
        const saved = readResumeSec(nextMediaKey);
        if (saved >= 5) {
          effectiveStartSec = saved;
          resumeBanner = { sec: saved };
          resumeBannerTimer = setTimeout(() => {
            resumeBanner = null;
            resumeBannerTimer = null;
          }, 6500);
        }
      }
      syncMediaSession();
    }
    startSec = effectiveStartSec;
    const myGen = ++playGeneration;
    initInFlight = true;
    pendingDirectSeekSec = 0;
    loadError = '';
    isBufferingLoad = true;
    currentSec = startSec;
    const initExt = (path.split('.').pop() || '').trim().toUpperCase();
    if (!probedContainer && initExt && initExt.length <= 6) probedContainer = initExt;
    hasPlayedOnce = false;
    autoplayBlocked = false;
    loadPercent = 0;
    loadSpeedBps = 0;
    lastHlsFragLoaded = 0;
    lastHlsFragTs = 0;
    lastFrameCount = 0;
    lastFrameTs = 0;
    lastBufferedEnd = 0;
    lastBufferedTs = performance.now();
    stopBufferTicker();
    cancelPreviewThumb();
    stopSession();
    if (myGen !== playGeneration) return;
    startBufferTicker();

    try {
      const caps = detectMediaCaps();
      const capQs = `&hevc_ok=${caps.hevcOk}&hevc10_ok=${caps.hevc10Ok}&vp9_ok=${caps.vp9Ok}&av1_ok=${caps.av1Ok}&mkv_ok=${caps.mkvOk}&ac3_ok=${caps.ac3Ok}&eac3_ok=${caps.eac3Ok}`;
      const probeCacheKey = `${mount}\0${path}\0${selectedAudio ?? 'default'}\0${capQs}`;
      const canFastDirectPlay =
        !forceTranscode &&
        !skipFastDirectPlay &&
        !fallbackDisableHevc &&
        !fallbackDisableMkv &&
        selectedAudio === null &&
        /\.(mp4|m4v|webm|mov)$/i.test(path);

      const applyProbeMeta = (probe: any) => {
        audioTracks = probe.info?.audio_tracks || [];
        subtitleTracks = probe.info?.subtitle_tracks || [];
        externalSubs = probe.external_subtitles || [];
        knownDurationSec = Number(probe.info?.duration_sec || 0);
        const extFallback = (path.split('.').pop() || '').trim().toUpperCase();
        const rawCont = (probe.info?.container || '').split(',')[0].trim().toUpperCase();
        probedContainer = rawCont === 'MATROSKA' ? 'MKV' : rawCont || extFallback;
        probedVideoCodec = probe.info?.video_codec || null;
        probedAudioCodec = probe.info?.audio_codec || audioTracks[0]?.codec || null;
        probedWidth = Number(probe.info?.width || 0);
        probedHeight = Number(probe.info?.height || 0);
        probedFps = Number(probe.info?.fps || 0);
        probedBitrateBps = Number(probe.info?.bit_rate || 0);
        probedIsInterlaced = Boolean(probe.info?.is_interlaced);
        liveWidth = probedWidth;
        liveHeight = probedHeight;
        liveFps = probedFps;
        liveBitrateBps = probedBitrateBps;
        hwPipeline = probe.hw_pipeline || 'remux';
        embeddedTitle = probe.info?.title || '';

        if (!userDisabledSub && activeSubSource.kind === 'none') {
          const bestExt = [...externalSubs].sort((a, b) => subCnPriority(b.name) - subCnPriority(a.name))[0];
          const bestEmb = [...subtitleTracks].sort(
            (a, b) => subCnPriority(`${b.language} ${b.title}`) - subCnPriority(`${a.language} ${a.title}`)
          )[0];
          const extScore = bestExt ? subCnPriority(bestExt.name) : -1;
          const embScore = bestEmb ? subCnPriority(`${bestEmb.language} ${bestEmb.title}`) : -1;
          if (bestExt && extScore >= embScore) {
            subEnabled = true;
            activeSubSource = { kind: 'external', path: bestExt.path, label: bestExt.name };
            lastSubSource = activeSubSource;
          } else if (bestEmb) {
            subEnabled = true;
            activeSubSource = { kind: 'embedded', index: bestEmb.index, label: `${bestEmb.language || appStore.t('player.embeddedTag')} (${bestEmb.codec})` };
            lastSubSource = activeSubSource;
          }
        }
      };

      let probe: any = null;
      let directUrl = '';
      let useHls = false;
      let hlsModPromise: Promise<any> = canFastDirectPlay ? Promise.resolve(null) : import('hls.js');

      if (canFastDirectPlay) {
        effectiveMount = mount;
        effectivePath = path;
        directUrl = `/api/v1/fs/raw?mount=${encodeURIComponent(mount)}&path=${encodeURIComponent(path)}`;
        playMode = 'direct_play';
        useHls = false;
        usingHls = false;
        hlsBaseSec = 0;

        const applyAndHandleDirectProbe = (p: any) => {
          cachedProbeKey = probeCacheKey;
          cachedProbeData = p;
          applyProbeMeta(p);
          const needTranscode = p.play_mode && p.play_mode !== 'direct_play';
          const alreadyPlayingDirect = Boolean(videoEl && videoEl.readyState >= 2 && videoEl.videoWidth > 0);
          const firstAudioCodec = String(p.info?.audio_tracks?.[0]?.codec || '').toLowerCase();
          const audioNativeOk =
            !firstAudioCodec || ['aac', 'mp3'].includes(firstAudioCodec) || (caps.mkvOk && ['opus', 'flac'].includes(firstAudioCodec));
          if (needTranscode && !(alreadyPlayingDirect && audioNativeOk && p.play_mode === 'direct_stream_remux')) {
            directPlayUnsupported = true;
            skipFastDirectPlay = true;
            fallbackDisableHevc = p.play_mode.includes('transcode');
            forceTranscode = p.play_mode.includes('transcode');
            void initPlayback(getCurrentAbsSec());
            return;
          }
          if (subEnabled && activeSubSource.kind !== 'none') {
            void applyActiveSubtitle();
          }
        };
        if (cachedProbeKey === probeCacheKey && cachedProbeData) {
          applyProbeMeta(cachedProbeData);
        } else {
          void api<any>(`/media/probe?mount=${encodeURIComponent(mount)}&path=${encodeURIComponent(path)}${capQs}`)
            .then((p) => {
              if (myGen !== playGeneration) return;
              applyAndHandleDirectProbe(p);
            })
            .catch(() => {});
        }
      } else {
        effectiveMount = mount;
        effectivePath = path;
        probe = cachedProbeKey === probeCacheKey && cachedProbeData
          ? cachedProbeData
          : await api<any>(
              `/media/probe?mount=${encodeURIComponent(mount)}&path=${encodeURIComponent(path)}${capQs}${selectedAudio !== null ? `&audio_index=${selectedAudio}` : ''}`
            );
        cachedProbeKey = probeCacheKey;
        cachedProbeData = probe;
        directUrl = `/api/v1/fs/raw?mount=${encodeURIComponent(mount)}&path=${encodeURIComponent(path)}`;
        if (myGen !== playGeneration) return;
        applyProbeMeta(probe);
        if (probe.play_mode && probe.play_mode !== 'direct_play') directPlayUnsupported = true;
        playMode = forceTranscode ? 'software_transcode' : probe.play_mode || 'direct_play';
        useHls = forceTranscode || playMode !== 'direct_play';
        usingHls = useHls;
        hlsBaseSec = useHls ? startSec : 0;
      }

      let playUrl = directUrl;
      if (useHls) {
        hlsModPromise = hlsModPromise.then((m) => m || import('hls.js'));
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
            is_interlaced: Boolean(probe?.info?.is_interlaced || probedIsInterlaced),
          }),
        });
        const startedId = started.session_id;
        if (myGen !== playGeneration || isDestroyed) {
          sendStopHlsSession(startedId);
          return;
        }
        if (started.pipeline) hwPipeline = started.pipeline;
        hlsSessionId = startedId;
        playUrl = started.playlist_url;
        heartbeatTimer = setInterval(
          () => hlsSessionId === startedId && !isDestroyed && api(`/media/hls/${encodeURIComponent(startedId)}/heartbeat`, { method: 'POST' }).catch(() => {}),
          4000
        );
      }

      const startedHlsId = useHls ? hlsSessionId : null;
      const hlsMod = await hlsModPromise.catch(() => null);
      const HlsCtor = hlsMod?.default ?? null;
      if (myGen !== playGeneration || isDestroyed || !videoEl) {
        if (startedHlsId) {
          sendStopHlsSession(startedHlsId);
          if (hlsSessionId === startedHlsId) {
            hlsSessionId = null;
            if (heartbeatTimer) {
              clearInterval(heartbeatTimer);
              heartbeatTimer = null;
            }
          }
        }
        return;
      }

      killMediaElement(videoEl);
      videoEl.volume = volume;
      videoEl.muted = muted;
      videoEl.playbackRate = playbackRate;
      const vAny = videoEl as any;
      if ('preservesPitch' in vAny) vAny.preservesPitch = true;
      else if ('webkitPreservesPitch' in vAny) vAny.webkitPreservesPitch = true;

      if (useHls) {
        if (HlsCtor && HlsCtor.isSupported()) {
          let netRecovery = 0;
          let mediaRecovery = 0;
          const hlsInst = new HlsCtor({
            enableWorker: true,
            startPosition: 0,
            startFragPrefetch: true,
            maxBufferLength: 20,
            maxMaxBufferLength: 60,
            backBufferLength: 15,
            highBufferWatchdogPeriod: 2,
            maxBufferSize: 120 * 1000 * 1000,
            maxBufferHole: 0.6,
            nudgeOffset: 0.1,
            nudgeMaxRetry: 10,
            lowLatencyMode: false,
            manifestLoadingTimeOut: 15000,
            manifestLoadingMaxRetry: 8,
            manifestLoadingRetryDelay: 120,
            levelLoadingTimeOut: 15000,
            levelLoadingMaxRetry: 8,
            levelLoadingRetryDelay: 120,
            fragLoadingTimeOut: 25000,
            fragLoadingMaxRetry: 10,
            fragLoadingRetryDelay: 120,
          });
          hls = hlsInst;
          hlsInst.on(HlsCtor.Events.FRAG_LOADING, () => {
            if (myGen !== playGeneration || isDestroyed || hls !== hlsInst) return;
            lastHlsFragLoaded = 0;
            lastHlsFragTs = performance.now();
          });
          if ((HlsCtor.Events as any).FRAG_LOAD_PROGRESS) {
            hlsInst.on((HlsCtor.Events as any).FRAG_LOAD_PROGRESS, (_ev: any, data: any) => {
              if (myGen !== playGeneration || isDestroyed || hls !== hlsInst) return;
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
          hlsInst.on(HlsCtor.Events.MANIFEST_LOADED, () => {
            if (myGen !== playGeneration || isDestroyed || hls !== hlsInst) return;
            if (isBufferingLoad) loadPercent = Math.max(loadPercent, 20);
          });
          hlsInst.on(HlsCtor.Events.FRAG_LOADED, (_ev: unknown, data: any) => {
            if (myGen !== playGeneration || isDestroyed || hls !== hlsInst) return;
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
              if (isBufferingLoad) loadPercent = Math.max(loadPercent, data?.frag?.sn === 'initSegment' ? 45 : 88);
              const fragDur = Number(data?.frag?.duration || 0);
              if (fragDur > 0) liveBitrateBps = Math.round((bytes * 8) / fragDur);
            }
          });
          hlsInst.on(HlsCtor.Events.ERROR, (_ev: unknown, data: any) => {
            if (myGen !== playGeneration || isDestroyed || hls !== hlsInst) return;
            if (!data.fatal) return;
            if (data.type === HlsCtor.ErrorTypes.MEDIA_ERROR) {
              if (mediaRecovery < 1) {
                mediaRecovery += 1;
                hls?.recoverMediaError();
                return;
              }
              if (!forceTranscode) {
                directPlayUnsupported = true;
                skipFastDirectPlay = true;
                fallbackDisableHevc = true;
                fallbackDisableMkv = true;
                forceTranscode = true;
                void initPlayback(getCurrentAbsSec());
                return;
              }
              loadError = appStore.t('player.hlsDecodeFail');
            } else if (data.type === HlsCtor.ErrorTypes.NETWORK_ERROR && netRecovery < 3) {
              netRecovery += 1;
              hls?.startLoad();
            } else {
              loadError = data?.details || appStore.t('player.loadFailed');
            }
          });
          hlsInst.loadSource(playUrl);
          hlsInst.attachMedia(videoEl);
        } else if (videoEl.canPlayType('application/vnd.apple.mpegurl')) {
          videoEl.src = playUrl;
        } else {
          loadError = appStore.t('player.hlsDecodeFail');
          isBufferingLoad = false;
          stopBufferTicker();
          if (myGen === playGeneration) initInFlight = false;
          return;
        }
      } else {
        pendingDirectSeekSec = startSec > 0 ? startSec : 0;
        videoEl.src = playUrl;
        if (startSec > 0 && videoEl.readyState >= 1) {
          videoEl.currentTime = startSec;
          pendingDirectSeekSec = 0;
        }
      }

      if (subEnabled && activeSubSource.kind !== 'none') {
        void applyActiveSubtitle();
      }

      if (myGen === playGeneration) initInFlight = false;
      const p = videoEl.play();
      if (p && typeof p.catch === 'function') {
        p.catch((err: any) => {
          if (myGen !== playGeneration || isDestroyed) return;
          if (err?.name === 'NotAllowedError') {
            autoplayBlocked = true;
            isBufferingLoad = false;
            stopBufferTicker();
          }
        });
      }
    } catch (err: unknown) {
      if (myGen !== playGeneration) return;
      initInFlight = false;
      loadError = (err instanceof Error ? err.message : '') || appStore.t('player.loadFailed');
      isBufferingLoad = false;
      stopBufferTicker();
    }
  }

  // Video 元素事件
  function onVideoTimeUpdate() {
    if (!videoEl || isDraggingBar || keySeekPreviewSec !== null || touchSwipePreviewSec !== null) return;
    const rawTime = Number.isFinite(videoEl.currentTime) ? videoEl.currentTime : 0;
    if (isBufferingLoad && !hasPlayedOnce && currentSec > 0 && rawTime === 0) return;
    const nextAbs = (usingHls ? hlsBaseSec : 0) + rawTime;
    if (controlsVisible || showStats) {
      currentSec = nextAbs;
    }
    if (videoEl.buffered.length > 0 && (controlsVisible || showStats || isBufferingLoad)) {
      const end = (usingHls ? hlsBaseSec : 0) + videoEl.buffered.end(videoEl.buffered.length - 1);
      if (Math.abs(end - bufferedSec) >= 0.25) bufferedSec = end;
    }
    const now = Date.now();
    if (now - lastResumeSaveTs >= 10000) {
      lastResumeSaveTs = now;
      persistResumeProgress(false);
    }
  }

  function updateProgressBarRect() {
    if (!progressBarEl) {
      progressBarRect = null;
      return;
    }
    const rect = progressBarEl.getBoundingClientRect();
    if (rect.width > 0) {
      progressBarRect = { left: rect.left, width: rect.width };
    }
  }

  function syncVideoGeometry(forceUnlock = false) {
    if (!forceUnlock) {
      if (geometryRaf !== null) return;
      geometryRaf = requestAnimationFrame(() => {
        geometryRaf = null;
        if (!isDestroyed) syncVideoGeometryNow(false);
      });
      return;
    }
    if (geometryRaf !== null) {
      cancelAnimationFrame(geometryRaf);
      geometryRaf = null;
    }
    syncVideoGeometryNow(true);
  }

  function syncVideoGeometryNow(forceUnlock = false) {
    if (videoEl && videoEl.videoWidth > 0 && videoEl.videoHeight > 0) {
      videoNaturalW = videoEl.videoWidth;
      videoNaturalH = videoEl.videoHeight;
    }
    if (playerRoot) {
      const w = playerRoot.clientWidth;
      const h = playerRoot.clientHeight;
      const kbOpenAttr = typeof document !== 'undefined' && document.documentElement.hasAttribute('data-kb-open');
      const activeEditable = typeof document !== 'undefined' && isEditableTarget(document.activeElement);
      const sameWidth = stageWidth > 0 && Math.abs(w - stageWidth) < 8;
      const heightDropped = lockedStageH > 0 && lockedStageH - h >= 120;
      const isImeShrink = !forceUnlock && sameWidth && heightDropped && (kbOpenAttr || activeEditable);

      if (isImeShrink) {
        if (imeLockedHeight === 0 && lockedStageH > 0) {
          imeLockedHeight = lockedStageH;
        }
      } else {
        if (imeLockedHeight !== 0) {
          imeLockedHeight = 0;
        }
        stageWidth = w;
        stageHeight = h;
        lockedStageH = h;
      }
    }
    if (footerEl) {
      footerHeight = footerEl.offsetHeight;
    }
    if (progressBarEl) {
      updateProgressBarRect();
    }
  }

  function onStageFocusIn(e: FocusEvent) {
    if (!isEditableTarget(e.target)) return;
    const isCoarse = typeof window !== 'undefined' && Boolean(window.matchMedia?.('(pointer: coarse)').matches);
    if (!isCoarse) return;
    const h = lockedStageH || stageHeight || playerRoot?.clientHeight || window.innerHeight;
    if (h > 0) {
      lockedStageH = h;
      imeLockedHeight = h;
    }
  }

  function onStageFocusOut(e: FocusEvent) {
    if (!isEditableTarget(e.target)) return;
    setTimeout(() => {
      if (isDestroyed) return;
      if (!isEditableTarget(document.activeElement)) {
        imeLockedHeight = 0;
        syncVideoGeometry(true);
      }
    }, 180);
  }

  function onVideoLoadedMetadata() {
    if (!videoEl) return;
    videoEl.volume = volume;
    videoEl.muted = muted;
    if (Number.isFinite(videoEl.duration) && videoEl.duration > 0) {
      durationSec = usingHls ? Math.max(knownDurationSec, hlsBaseSec + videoEl.duration) : videoEl.duration;
    }
    if (pendingDirectSeekSec > 0 && !usingHls) {
      const target = clampAbsSec(pendingDirectSeekSec);
      pendingDirectSeekSec = 0;
      if (target > 0 && (durationSec <= 0 || target < durationSec - 1)) {
        try {
          videoEl.currentTime = target;
          currentSec = target;
        } catch {}
      }
    }
    syncVideoGeometry();
    sampleLivePlaybackStats();
  }

  function onVideoCanPlay() {
    if (!videoEl) return;
    if (!forceTranscode && !isAudioOnlyFile && videoEl.readyState >= 2 && videoEl.videoWidth === 0 && videoEl.videoHeight === 0) {
      directPlayUnsupported = true;
      skipFastDirectPlay = true;
      fallbackDisableHevc = true;
      fallbackDisableMkv = true;
      forceTranscode = true;
      void initPlayback(getCurrentAbsSec());
      return;
    }
    if (hasPlayedOnce) {
      isBufferingLoad = false;
      stopBufferTicker();
    }
  }

  function onVideoPlaying() {
    const wasPlayedOnce = hasPlayedOnce;
    clearAutoNext();
    isPlaying = true;
    hasPlayedOnce = true;
    autoplayBlocked = false;
    isBufferingLoad = false;
    loadPercent = 100;
    stopBufferTicker();
    if (videoNaturalW === 0 || videoNaturalH === 0) {
      syncVideoGeometry();
    }
    if (!wasPlayedOnce || controlsVisible) {
      revealControls(true);
    }
  }

  function onVideoPause() {
    isPlaying = false;
    if (!isDraggingBar && keySeekPreviewSec === null && touchSwipePreviewSec === null && videoEl && !initInFlight) {
      currentSec = getCurrentAbsSec();
    }
    persistResumeProgress(false);
    if (hasPlayedOnce) {
      controlsVisible = true;
      if (hideControlsTimer) clearTimeout(hideControlsTimer);
    }
  }

  function onVideoWaiting() {
    if (!loadError) {
      isBufferingLoad = true;
      startBufferTicker();
    }
  }

  function onVideoError() {
    if (isDestroyed || !videoEl) return;
    // 兼容直播与 Safari 原生 HLS Remux 失败：只要尚未使用 hls.js 且未切至强制转码，即自动降级转码续播
    if (!forceTranscode && (!usingHls || !hls)) {
      directPlayUnsupported = true;
      skipFastDirectPlay = true;
      fallbackDisableHevc = true;
      fallbackDisableMkv = true;
      forceTranscode = true;
      void initPlayback(getCurrentAbsSec());
      return;
    }
    loadError = appStore.t('player.loadFailed');
    isBufferingLoad = false;
    stopBufferTicker();
  }

  // 进度条精准悬停、拖拽与视频帧缩略图预览
  function cancelPreviewThumb() {
    if (previewDebounceTimer) {
      clearTimeout(previewDebounceTimer);
      previewDebounceTimer = null;
    }
    if (previewAbortCtrl) {
      previewAbortCtrl.abort();
      previewAbortCtrl = null;
    }
  }

  function requestPreviewThumb(sec: number) {
    if (isAudioOnlyFile || totalDuration <= 0) return;
    const m = effectiveMount || mount;
    const fPath = effectivePath || path;
    if (!m || !fPath) return;

    const step = totalDuration > 3600 ? 10 : totalDuration > 900 ? 5 : 2;
    const bucket = Math.max(0, Math.min(Math.floor(totalDuration), Math.round(sec / step) * step));
    const cached = previewThumbCache.get(bucket);
    if (cached) {
      previewLastBucket = bucket;
      previewThumbUrl = cached;
      return;
    }
    if (bucket === previewLastBucket && previewAbortCtrl) return;
    previewLastBucket = bucket;

    if (previewDebounceTimer) clearTimeout(previewDebounceTimer);
    const delayMs = isDraggingBar || keySeekIsHolding ? 260 : 180;
    previewDebounceTimer = setTimeout(async () => {
      previewDebounceTimer = null;
      if (isDestroyed) return;
      if (previewAbortCtrl) previewAbortCtrl.abort();
      const ctrl = new AbortController();
      previewAbortCtrl = ctrl;
      try {
        const url = `/api/v1/media/preview?mount=${encodeURIComponent(m)}&path=${encodeURIComponent(fPath)}&sec=${bucket}`;
        const res = await fetch(url, {
          credentials: 'include',
          signal: ctrl.signal,
          ...({ priority: 'low' } as Record<string, unknown>),
        });
        if (res.status === 401) {
          notifyUnauthorized();
          return;
        }
        if (!res.ok || ctrl.signal.aborted || isDestroyed) return;
        const blob = await res.blob();
        if (ctrl.signal.aborted || isDestroyed || blob.size === 0) return;
        const objUrl = URL.createObjectURL(blob);
        if (previewThumbCache.size >= 80) {
          const oldestKey = previewThumbCache.keys().next().value;
          if (oldestKey !== undefined) {
            const oldUrl = previewThumbCache.get(oldestKey);
            if (oldUrl) URL.revokeObjectURL(oldUrl);
            previewThumbCache.delete(oldestKey);
          }
        }
        previewThumbCache.set(bucket, objUrl);
        previewThumbUrl = objUrl;
      } catch {
        // 忽略主动取消的预览请求
      } finally {
        if (previewAbortCtrl === ctrl) previewAbortCtrl = null;
      }
    }, delayMs);
  }

  function calcBarSecFromClientX(clientX: number): { pct: number; sec: number } {
    if (totalDuration <= 0) return { pct: 0, sec: 0 };
    if (!progressBarRect) updateProgressBarRect();
    if (!progressBarRect || progressBarRect.width <= 0) return { pct: 0, sec: 0 };
    const pct = Math.max(0, Math.min(1, (clientX - progressBarRect.left) / progressBarRect.width));
    return { pct: pct * 100, sec: pct * totalDuration };
  }

  function flushBarPointerMove() {
    barMoveRaf = null;
    const { pct, sec } = calcBarSecFromClientX(barMovePendingX);
    hoverBarPct = pct;
    hoverBarSec = sec;
    if (isDraggingBar) {
      dragBarSec = sec;
    }
    requestPreviewThumb(sec);
  }

  function onBarPointerMove(e: PointerEvent) {
    barMovePendingX = e.clientX;
    if (barMoveRaf === null) {
      barMoveRaf = requestAnimationFrame(flushBarPointerMove);
    }
  }

  function onBarPointerDown(e: PointerEvent) {
    if (e.button !== 0 && e.pointerType === 'mouse') return;
    e.stopPropagation();
    updateProgressBarRect();
    const { pct, sec } = calcBarSecFromClientX(e.clientX);
    isDraggingBar = true;
    isHoveringBar = true;
    hoverBarPct = pct;
    hoverBarSec = sec;
    dragBarSec = sec;
    requestPreviewThumb(sec);
    progressBarEl?.setPointerCapture?.(e.pointerId);
    if (hideControlsTimer) clearTimeout(hideControlsTimer);
  }

  function onBarPointerUp(e: PointerEvent) {
    if (!isDraggingBar) return;
    e.stopPropagation();
    if (barMoveRaf !== null) {
      cancelAnimationFrame(barMoveRaf);
      barMoveRaf = null;
    }
    const { sec } = calcBarSecFromClientX(e.clientX);
    isDraggingBar = false;
    if (e.pointerType !== 'mouse') {
      isHoveringBar = false;
    }
    try { progressBarEl?.releasePointerCapture?.(e.pointerId); } catch {}
    cancelPreviewThumb();
    seekAbsoluteSec(sec);
    revealControls(true);
  }

  function onBarPointerCancel(e: PointerEvent) {
    if (!isDraggingBar) return;
    if (barMoveRaf !== null) {
      cancelAnimationFrame(barMoveRaf);
      barMoveRaf = null;
    }
    isDraggingBar = false;
    isHoveringBar = false;
    cancelPreviewThumb();
    try { progressBarEl?.releasePointerCapture?.(e.pointerId); } catch {}
    revealControls(true);
  }

  // 移动端/桌面长按倍速 + 下滑锁定倍速 + 横向滑动快进 + 左中右三区双击
  function clearTouchBoostTimer() {
    if (touchBoostTimer) {
      clearTimeout(touchBoostTimer);
      touchBoostTimer = null;
    }
  }

  function updateBoostGesture(clientX: number, clientY: number) {
    const dy = clientY - touchBoostAnchorY;
    const clampedY = Math.max(0, Math.min(BOOST_LOCK_THRESHOLD_PX * 1.45, dy));
    touchBoostDragY = clampedY;

    if (!touchBoostWillLock && dy >= BOOST_LOCK_THRESHOLD_PX) {
      touchBoostWillLock = true;
      try { navigator.vibrate?.([14, 24, 18]); } catch {}
    } else if (touchBoostWillLock && dy < BOOST_LOCK_HYSTERESIS_PX) {
      touchBoostWillLock = false;
      try { navigator.vibrate?.(8); } catch {}
    }

    // 未进入下滑锁定确认区时允许左右滑无级切换倍速，避免下滑锁定时误触偏速
    if (!touchBoostWillLock && dy < BOOST_LOCK_THRESHOLD_PX * 0.65) {
      const dx = clientX - touchBoostAnchorX;
      const stepPx = 42;
      const baseIdx = TOUCH_BOOST_RATES.indexOf(touchBoostBaseRate);
      const stepDelta = Math.trunc(dx / stepPx);
      const nextIdx = Math.max(0, Math.min(TOUCH_BOOST_RATES.length - 1, (baseIdx >= 0 ? baseIdx : 5) + stepDelta));
      const nextRate = TOUCH_BOOST_RATES[nextIdx];
      if (nextRate !== touchBoostRate) {
        touchBoostRate = nextRate;
        if (videoEl) videoEl.playbackRate = nextRate;
        if (dy < 16) touchBoostAnchorY = clientY;
        try { navigator.vibrate?.(6); } catch {}
      }
    }
  }

  function endTouchBoost(silent = false) {
    clearTouchBoostTimer();
    touchBoostPointerId = null;
    mouseBoostPending = false;
    if (!touchBoostActive) {
      touchBoostDragY = 0;
      touchBoostWillLock = false;
      return;
    }
    const shouldLock = !silent && touchBoostWillLock;
    const finalRate = touchBoostRate;
    const prevRate = touchBoostPreRate;
    touchBoostActive = false;
    touchBoostIsMouse = false;
    touchBoostDragY = 0;
    touchBoostWillLock = false;

    if (shouldLock) {
      if (finalRate === 1) {
        speedBoostLocked = false;
        playbackRate = 1;
        if (videoEl) videoEl.playbackRate = 1;
        showBoostUnlockFeedback(1);
      } else {
        clearToastNotice();
        clearBoostUnlockFeedback();
        if (!speedBoostLocked) lockedBoostReturnRate = prevRate;
        speedBoostLocked = true;
        playbackRate = finalRate;
        triggerLockConfirmBurst();
        if (controlsVisible) revealControls(true);
        if (videoEl) {
          const vAny = videoEl as any;
          if ('preservesPitch' in vAny) vAny.preservesPitch = true;
          else if ('webkitPreservesPitch' in vAny) vAny.webkitPreservesPitch = true;
          videoEl.playbackRate = finalRate;
        }
        try { navigator.vibrate?.(12); } catch {}
      }
      suppressNextTapUntil = Date.now() + 450;
      return;
    }

    if (videoEl) videoEl.playbackRate = prevRate;
    if (!silent) {
      suppressNextTapUntil = Date.now() + 450;
    }
  }

  function onStageWheel(e: WheelEvent) {
    if (isLocked || openMenu !== 'none' || showStats || showShortcuts) return;
    if (Math.abs(e.deltaY) < 4) return;
    e.preventDefault();
    const delta = e.deltaY < 0 ? 0.05 : -0.05;
    setVolumeVal((muted ? 0 : volume) + delta);
    showSeekHud(
      'center',
      muted || volume === 0
        ? appStore.t('player.mutedHud')
        : appStore.t('player.volumeHud', { pct: Math.round(volume * 100) }),
      750,
    );
  }

  let stagePointerBound = false;
  function onWindowStagePointerEnd(e: PointerEvent) {
    if (touchBoostPointerId !== null && e.pointerId !== touchBoostPointerId) return;
    if (e.type === 'pointercancel') {
      detachStagePointerSafety();
      cancelStageMoveRaf();
      stageTouchStarted = false;
      endTouchBoost(true);
      touchSwipeMode = 'none';
      touchSwipeScrubbing = false;
      touchSwipePreviewSec = null;
      return;
    }
    onStagePointerUp(e);
  }
  function attachStagePointerSafety() {
    if (stagePointerBound || typeof window === 'undefined') return;
    stagePointerBound = true;
    window.addEventListener('pointerup', onWindowStagePointerEnd, true);
    window.addEventListener('pointercancel', onWindowStagePointerEnd, true);
  }
  function detachStagePointerSafety() {
    if (!stagePointerBound || typeof window === 'undefined') return;
    stagePointerBound = false;
    window.removeEventListener('pointerup', onWindowStagePointerEnd, true);
    window.removeEventListener('pointercancel', onWindowStagePointerEnd, true);
  }

  function onStagePointerDown(e: PointerEvent) {
    if (showShortcuts) {
      showShortcuts = false;
      suppressNextTapUntil = Date.now() + 300;
      return;
    }
    if (openMenu !== 'none') {
      closeMenus();
      suppressNextTapUntil = Date.now() + 300;
      return;
    }
    if (isLocked) {
      revealControls(true);
      return;
    }
    if (loadError) return;
    try { (e.currentTarget as HTMLElement | null)?.setPointerCapture?.(e.pointerId); } catch {}
    attachStagePointerSafety();

    // 桌面鼠标左键长按（>=380ms）：已锁定时再次长按取消固定倍速，未锁定时临时倍速（支持左右调速与下滑锁定）
    if (e.pointerType === 'mouse') {
      if (e.button !== 0 || !videoEl || videoEl.paused || (!hasPlayedOnce && isBufferingLoad)) {
        detachStagePointerSafety();
        return;
      }
      clearTouchBoostTimer();
      boostUnlockHoldConsumed = false;
      mouseBoostPending = true;
      touchBoostPointerId = e.pointerId;
      mouseStartX = e.clientX;
      mouseStartY = e.clientY;
      mouseCurrentX = e.clientX;
      mouseCurrentY = e.clientY;
      touchBoostTimer = setTimeout(() => {
        touchBoostTimer = null;
        if (isDestroyed || !mouseBoostPending || !videoEl || videoEl.paused || touchBoostPointerId !== e.pointerId) return;
        if (speedBoostLocked) {
          mouseBoostPending = false;
          touchBoostPointerId = null;
          cancelLockedBoostSpeed();
          return;
        }
        touchBoostPreRate = videoEl.playbackRate || playbackRate || 1;
        touchBoostBaseRate = touchBoostPreRate >= 2 ? 3 : 2;
        touchBoostRate = touchBoostBaseRate;
        touchBoostAnchorX = mouseCurrentX;
        touchBoostAnchorY = mouseCurrentY;
        touchBoostDragY = 0;
        touchBoostWillLock = false;
        const vAny = videoEl as any;
        if ('preservesPitch' in vAny) vAny.preservesPitch = true;
        else if ('webkitPreservesPitch' in vAny) vAny.webkitPreservesPitch = true;
        clearToastNotice();
        clearBoostUnlockFeedback();
        touchBoostIsMouse = true;
        touchBoostActive = true;
        videoEl.playbackRate = touchBoostRate;
      }, 380);
      return;
    }

    if (e.pointerType !== 'touch' || !e.isPrimary) return;
    lastTouchTs = Date.now();

    clearTouchBoostTimer();
    boostUnlockHoldConsumed = false;
    stageTouchStarted = true;
    touchBoostPointerId = e.pointerId;
    touchStartX = e.clientX;
    touchStartY = e.clientY;
    touchCurrentX = e.clientX;
    touchCurrentY = e.clientY;
    touchSwipeScrubbing = false;
    touchSwipeMode = 'none';

    if (videoEl && !videoEl.paused && (hasPlayedOnce || !isBufferingLoad)) {
      touchBoostTimer = setTimeout(() => {
        touchBoostTimer = null;
        if (isDestroyed || !videoEl || videoEl.paused || touchSwipeScrubbing || touchSwipeMode !== 'none' || touchBoostPointerId !== e.pointerId) return;
        if (speedBoostLocked) {
          touchBoostPointerId = null;
          cancelLockedBoostSpeed();
          return;
        }
        touchBoostPreRate = videoEl.playbackRate || playbackRate || 1;
        touchBoostBaseRate = touchBoostPreRate >= 2 ? 3 : 2;
        touchBoostRate = touchBoostBaseRate;
        touchBoostAnchorX = touchCurrentX;
        touchBoostAnchorY = touchCurrentY;
        touchBoostDragY = 0;
        touchBoostWillLock = false;
        const vAny = videoEl as any;
        if ('preservesPitch' in vAny) vAny.preservesPitch = true;
        else if ('webkitPreservesPitch' in vAny) vAny.webkitPreservesPitch = true;
        clearToastNotice();
        clearBoostUnlockFeedback();
        touchBoostIsMouse = false;
        touchBoostActive = true;
        videoEl.playbackRate = touchBoostRate;
        try { navigator.vibrate?.(10); } catch {}
      }, 300);
    }
  }

  function processStagePointerMove(pt: { x: number; y: number; pointerId: number; pointerType: string }) {
    if (pt.pointerType === 'mouse') {
      if (touchBoostActive && touchBoostIsMouse && touchBoostPointerId === pt.pointerId) {
        updateBoostGesture(pt.x, pt.y);
        return;
      }
      if (mouseBoostPending && !touchBoostActive) {
        mouseCurrentX = pt.x;
        mouseCurrentY = pt.y;
        if (Math.hypot(pt.x - mouseStartX, pt.y - mouseStartY) > 12) {
          clearTouchBoostTimer();
          mouseBoostPending = false;
          touchBoostPointerId = null;
        }
      }
      return;
    }
    if (pt.pointerType !== 'touch' || touchBoostPointerId !== pt.pointerId) return;
    touchCurrentX = pt.x;
    touchCurrentY = pt.y;
    if (touchBoostActive) {
      updateBoostGesture(pt.x, pt.y);
      return;
    }
    const dx = pt.x - touchStartX;
    const dy = pt.y - touchStartY;
    const dist = Math.hypot(dx, dy);
    if (touchSwipeMode === 'none' && dist > 12) {
      clearTouchBoostTimer();
      // 横向主导滑动进入进度拖动；纵向主导滑动左半屏调亮度、右半屏调音量
      if (Math.abs(dx) > Math.abs(dy) * 1.3 && totalDuration > 0) {
        touchSwipeMode = 'seek';
        touchSwipeScrubbing = true;
        touchSwipeStartSec = getCurrentAbsSec();
        touchSwipeTargetSec = touchSwipeStartSec;
        touchSwipePreviewSec = touchSwipeStartSec;
      } else if (Math.abs(dy) > Math.abs(dx) * 1.3) {
        const w = playerRoot?.clientWidth || window.innerWidth;
        if (touchStartX < w * 0.5) {
          touchSwipeMode = 'brightness';
          touchSwipeStartVal = stageBrightness;
        } else {
          touchSwipeMode = 'volume';
          touchSwipeStartVal = muted ? 0 : volume;
        }
      } else {
        touchBoostPointerId = null;
      }
    }
    if (touchSwipeMode === 'seek') {
      const width = Math.max(300, playerRoot?.clientWidth || window.innerWidth);
      const deltaSec = Math.round((dx / width) * Math.min(180, Math.max(60, totalDuration * 0.25)));
      touchSwipeTargetSec = clampAbsSec(touchSwipeStartSec + deltaSec);
      touchSwipePreviewSec = touchSwipeTargetSec;
      const eff = Math.round(touchSwipeTargetSec - touchSwipeStartSec);
      const sign = eff >= 0 ? '+' : '';
      showSeekHud('center', `${fmtClock(touchSwipeTargetSec)} (${sign}${eff}s)`, 0);
    } else if (touchSwipeMode === 'brightness') {
      const h = Math.max(240, playerRoot?.clientHeight || window.innerHeight);
      const next = Math.max(0.3, Math.min(1, touchSwipeStartVal - (dy / (h * 0.55)) * 0.7));
      stageBrightness = Math.round(next * 100) / 100;
      showSeekHud('center', appStore.t('player.brightnessHud', { pct: Math.round(stageBrightness * 100) }), 0);
    } else if (touchSwipeMode === 'volume') {
      const h = Math.max(240, playerRoot?.clientHeight || window.innerHeight);
      const next = Math.max(0, Math.min(1, touchSwipeStartVal - dy / (h * 0.55)));
      setVolumeVal(next, false);
      showSeekHud(
        'center',
        muted || volume === 0
          ? appStore.t('player.mutedHud')
          : appStore.t('player.volumeHud', { pct: Math.round(volume * 100) }),
        0,
      );
    }
  }

  function onStagePointerMove(e: PointerEvent) {
    stageMovePending = {
      x: e.clientX,
      y: e.clientY,
      pointerId: e.pointerId,
      pointerType: e.pointerType,
    };
    if (stageMoveRaf === null) {
      stageMoveRaf = requestAnimationFrame(() => {
        stageMoveRaf = null;
        const pt = stageMovePending;
        stageMovePending = null;
        if (pt && !isDestroyed) processStagePointerMove(pt);
      });
    }
  }

  function cancelStageMoveRaf() {
    if (stageMoveRaf !== null) {
      cancelAnimationFrame(stageMoveRaf);
      stageMoveRaf = null;
    }
    stageMovePending = null;
  }

  function onStagePointerUp(e: PointerEvent) {
    detachStagePointerSafety();
    cancelStageMoveRaf();
    if (e.pointerType === 'mouse') {
      if (boostUnlockHoldConsumed) {
        boostUnlockHoldConsumed = false;
        return;
      }
      if (touchBoostActive && touchBoostIsMouse) {
        endTouchBoost(false);
      } else if (mouseBoostPending) {
        clearTouchBoostTimer();
        mouseBoostPending = false;
        touchBoostPointerId = null;
      }
      return;
    }
    if (e.pointerType !== 'touch') return;
    lastTouchTs = Date.now();
    if (boostUnlockHoldConsumed) {
      boostUnlockHoldConsumed = false;
      stageTouchStarted = false;
      return;
    }
    if (!stageTouchStarted) return;
    if (touchBoostPointerId !== null && e.pointerId !== touchBoostPointerId) return;
    stageTouchStarted = false;

    if (touchBoostActive) {
      endTouchBoost(false);
      return;
    }
    clearTouchBoostTimer();
    touchBoostPointerId = null;

    if (touchSwipeMode !== 'none') {
      const mode = touchSwipeMode;
      touchSwipeMode = 'none';
      touchSwipeScrubbing = false;
      touchSwipePreviewSec = null;
      suppressNextTapUntil = Date.now() + 350;
      if (mode === 'seek') {
        seekAbsoluteSec(touchSwipeTargetSec);
      } else if (mode === 'volume') {
        flushPlayerPrefs();
      }
      if (seekFeedbackTimer) clearTimeout(seekFeedbackTimer);
      seekFeedbackTimer = setTimeout(() => (seekFeedback = null), 450);
      return;
    }

    if (Date.now() < suppressNextTapUntil || isLocked || openMenu !== 'none') return;

    // 移动端轻触：左/右边缘双击 ±skipInterval，中央区域双击暂停/播放，单击切显隐控制栏
    const w = playerRoot?.clientWidth || window.innerWidth;
    const zone: 'left' | 'center' | 'right' = e.clientX < w * 0.28 ? 'left' : e.clientX > w * 0.72 ? 'right' : 'center';
    const now = Date.now();
    if (lastTapInfo && now - lastTapInfo.ts < 280 && lastTapInfo.zone === zone) {
      if (singleTapTimer) {
        clearTimeout(singleTapTimer);
        singleTapTimer = null;
      }
      lastTapInfo = null;
      if (zone === 'center') {
        const wasPaused = videoEl?.paused ?? true;
        togglePlay();
        triggerCenterTapFeedback(wasPaused ? 'play' : 'pause');
        try { navigator.vibrate?.(8); } catch {}
      } else {
        stepSeek(zone === 'left' ? -skipIntervalSec : skipIntervalSec, zone);
      }
      return;
    }
    lastTapInfo = { ts: now, zone };
    if (singleTapTimer) clearTimeout(singleTapTimer);
    singleTapTimer = setTimeout(() => {
      singleTapTimer = null;
      if (openMenu !== 'none') return;
      if (controlsVisible) {
        hideControlsNow();
      } else {
        revealControls(true);
      }
    }, 240);
  }

  function onStageMouseClick(e: MouseEvent) {
    if (Date.now() < suppressNextTapUntil) return;
    if (openMenu !== 'none') {
      closeMenus();
      return;
    }
    if (isLocked) {
      revealControls(true);
      return;
    }
    // 仅桌面鼠标单击暂停/播放（触屏由 onStagePointerUp 处理，屏蔽触屏后的合成 click）
    if ((e as any).pointerType === 'touch' || Date.now() - lastTouchTs < 700) return;
    togglePlay();
  }

  function onStageDoubleClick(e: MouseEvent) {
    if (e.target !== e.currentTarget) return;
    if (isLocked || openMenu !== 'none' || Date.now() - lastTouchTs < 700) return;
    void toggleFullscreen();
  }

  // PC 端键盘控制（捕获阶段统一接管左右键，连按累加防抖 + 长按平滑步进）
  function commitKeyboardSeek() {
    if (keySeekCommitTimer) {
      clearTimeout(keySeekCommitTimer);
      keySeekCommitTimer = null;
    }
    if (!keySeekActive) return;
    const target = clampAbsSec(keySeekBaseSec + keySeekDeltaSec);
    const dir = keySeekDir;
    const effDelta = Math.round(target - keySeekBaseSec);
    keySeekActive = false;
    keySeekDeltaSec = 0;
    keySeekIsHolding = false;
    keySeekHoldStartTs = 0;
    keySeekLastStepTs = 0;
    seekAbsoluteSec(target);
    requestPreviewThumb(target);
    revealControls(true);
    const sign = effDelta >= 0 ? '+' : '';
    keySeekDeltaLabel = `${sign}${effDelta}s`;
    showSeekHud(dir, `${sign}${effDelta}s · ${fmtClock(target)}`, 600);
    if (keySeekPreviewHoldTimer) clearTimeout(keySeekPreviewHoldTimer);
    keySeekPreviewHoldTimer = setTimeout(() => {
      keySeekPreviewHoldTimer = null;
      if (!keySeekActive) {
        keySeekPreviewSec = null;
        keySeekDeltaLabel = '';
      }
    }, 650);
  }

  function cancelKeyboardSeek() {
    if (keySeekCommitTimer) {
      clearTimeout(keySeekCommitTimer);
      keySeekCommitTimer = null;
    }
    if (keySeekPreviewHoldTimer) {
      clearTimeout(keySeekPreviewHoldTimer);
      keySeekPreviewHoldTimer = null;
    }
    keySeekActive = false;
    keySeekDeltaSec = 0;
    keySeekIsHolding = false;
    keySeekHoldStartTs = 0;
    keySeekLastStepTs = 0;
    keySeekPreviewSec = null;
    keySeekDeltaLabel = '';
  }

  function onCaptureKeyDown(e: KeyboardEvent) {
    if (e.defaultPrevented || uploadStore.conflictJob || appStore.taskSheetOpen || appStore.welcomeNoticeOpen) return;
    if (isEditableTarget(e.target)) {
      if (e.key === 'Escape') {
        e.preventDefault();
        e.stopPropagation();
        (e.target as HTMLElement | null)?.blur?.();
        if (openMenu !== 'none') {
          if (subMenu !== 'root') subMenu = 'root';
          else closeMenus();
        }
      }
      return;
    }
    if (e.key === 'Escape') {
      e.preventDefault();
      e.stopPropagation();
      if (showShortcuts) {
        showShortcuts = false;
      } else if (openMenu !== 'none') {
        if (subMenu !== 'root') subMenu = 'root';
        else closeMenus();
      } else {
        handleClose();
      }
      return;
    }
    if (isLocked) return;

    if ((e.key === 'ArrowLeft' || e.key === 'ArrowRight') && !e.ctrlKey && !e.metaKey && !e.altKey) {
      e.preventDefault();
      e.stopPropagation();
      const dir: 'left' | 'right' = e.key === 'ArrowLeft' ? 'left' : 'right';
      const now = performance.now();

      if (e.repeat) {
        if (now - keySeekLastStepTs < 110) return;
        keySeekLastStepTs = now;
        keySeekIsHolding = true;
        if (keySeekCommitTimer) {
          clearTimeout(keySeekCommitTimer);
          keySeekCommitTimer = null;
        }
        if (!keySeekActive) {
          keySeekActive = true;
          keySeekBaseSec = getCurrentAbsSec();
          keySeekDeltaSec = 0;
          keySeekHoldStartTs = now;
        }
        const heldMs = now - (keySeekHoldStartTs || now);
        const step = e.shiftKey ? 30 : heldMs > 2000 ? 20 : heldMs > 800 ? 10 : 5;
        keySeekDir = dir;
        const nextTarget = clampAbsSec(keySeekBaseSec + keySeekDeltaSec + (dir === 'left' ? -step : step));
        keySeekDeltaSec = nextTarget - keySeekBaseSec;
        if (keySeekPreviewHoldTimer) {
          clearTimeout(keySeekPreviewHoldTimer);
          keySeekPreviewHoldTimer = null;
        }
        keySeekPreviewSec = nextTarget;
        requestPreviewThumb(nextTarget);
        revealControls(true);
        const effDelta = Math.round(keySeekDeltaSec);
        const sign = effDelta >= 0 ? '+' : '';
        keySeekDeltaLabel = `${sign}${effDelta}s`;
        showSeekHud(dir, `${sign}${effDelta}s · ${fmtClock(nextTarget)}`, 0);
        return;
      }

      if (!keySeekActive) {
        keySeekActive = true;
        keySeekBaseSec = getCurrentAbsSec();
        keySeekDeltaSec = 0;
        keySeekHoldStartTs = now;
      }
      if (keySeekPreviewHoldTimer) {
        clearTimeout(keySeekPreviewHoldTimer);
        keySeekPreviewHoldTimer = null;
      }
      keySeekLastStepTs = now;
      keySeekDir = dir;
      const step = e.shiftKey ? 30 : 5;
      const nextTarget = clampAbsSec(keySeekBaseSec + keySeekDeltaSec + (dir === 'left' ? -step : step));
      keySeekDeltaSec = nextTarget - keySeekBaseSec;
      keySeekPreviewSec = nextTarget;
      requestPreviewThumb(nextTarget);
      revealControls(true);
      const effDelta = Math.round(keySeekDeltaSec);
      const sign = effDelta >= 0 ? '+' : '';
      keySeekDeltaLabel = `${sign}${effDelta}s`;
      showSeekHud(dir, `${sign}${effDelta}s · ${fmtClock(nextTarget)}`, 800);

      if (keySeekCommitTimer) clearTimeout(keySeekCommitTimer);
      keySeekCommitTimer = setTimeout(() => {
        if (!keySeekIsHolding) commitKeyboardSeek();
      }, usingHls ? 180 : 60);
      return;
    }

    if (e.key === ' ' || e.key === 'k' || e.key === 'K') {
      e.preventDefault();
      e.stopPropagation();
      togglePlay();
    } else if (e.ctrlKey || e.metaKey || e.altKey) {
      return;
    } else if (/^[0-9]$/.test(e.key) && totalDuration > 0) {
      e.preventDefault();
      const target = (Number(e.key) / 10) * totalDuration;
      seekAbsoluteSec(target);
      revealControls(true);
      showSeekHud('center', `${Number(e.key) * 10}% · ${fmtClock(target)}`, 650);
    } else if (e.key === 'j' || e.key === 'J') {
      e.preventDefault();
      stepSeek(-skipIntervalSec, 'left');
    } else if (e.key === 'l' || e.key === 'L') {
      e.preventDefault();
      stepSeek(skipIntervalSec, 'right');
    } else if (e.key === 'f' || e.key === 'F') {
      e.preventDefault();
      void toggleFullscreen();
    } else if (e.key === 'm' || e.key === 'M') {
      e.preventDefault();
      toggleMute();
    } else if (e.key === 'c' || e.key === 'C') {
      e.preventDefault();
      if (subEnabled && activeSubSource.kind !== 'none') {
        userDisabledSub = true;
        subEnabled = false;
        lastSubSource = activeSubSource;
      } else {
        userDisabledSub = false;
        if (activeSubSource.kind === 'none' && lastSubSource.kind !== 'none') {
          activeSubSource = lastSubSource;
        }
        subEnabled = activeSubSource.kind !== 'none';
      }
      void applyActiveSubtitle();
      showToast(subEnabled ? appStore.t('player.subOnNotice') : appStore.t('player.subOffNotice'));
    } else if (e.key === 'ArrowUp') {
      e.preventDefault();
      setVolumeVal(volume + 0.05);
      showToast(`${Math.round(volume * 100)}%`, 900);
    } else if (e.key === 'ArrowDown') {
      e.preventDefault();
      setVolumeVal(volume - 0.05);
      showToast(`${Math.round(volume * 100)}%`, 900);
    } else if (e.key === '>' || e.key === ']') {
      e.preventDefault();
      const next = SPEED_OPTIONS.find((r) => r > playbackRate) || SPEED_OPTIONS[SPEED_OPTIONS.length - 1];
      setSpeed(next);
    } else if (e.key === '<' || e.key === '[') {
      e.preventDefault();
      const next = [...SPEED_OPTIONS].reverse().find((r) => r < playbackRate) || SPEED_OPTIONS[0];
      setSpeed(next);
    } else if (e.key === '\\' || e.key === 'z' || e.key === 'Z') {
      e.preventDefault();
      setSpeed(1);
    } else if (e.key === ',' && !e.shiftKey) {
      e.preventDefault();
      stepFrame(-1);
    } else if (e.key === '.' && !e.shiftKey) {
      e.preventDefault();
      stepFrame(1);
    } else if (e.key === 'p' || e.key === 'P') {
      e.preventDefault();
      if (e.shiftKey && prevMediaItem) switchEpisode(prevMediaItem);
      else if (!e.shiftKey && pipSupported) void togglePip();
    } else if (((e.key === 'N' && e.shiftKey) || e.key === 'PageDown') && nextMediaItem) {
      e.preventDefault();
      switchEpisode(nextMediaItem);
    } else if (e.key === 'PageUp' && prevMediaItem) {
      e.preventDefault();
      switchEpisode(prevMediaItem);
    } else if (e.key === 'i' || e.key === 'I') {
      e.preventDefault();
      showStats = !showStats;
      if (showStats) sampleLivePlaybackStats();
    } else if (e.key === 'a' || e.key === 'A') {
      e.preventDefault();
      videoFit = videoFit === 'contain' ? 'cover' : 'contain';
      savePlayerPrefs();
      showToast(videoFit === 'cover' ? appStore.t('player.fitCover') : appStore.t('player.fitContain'));
    } else if (e.key === '?' || e.key === 'h' || e.key === 'H') {
      e.preventDefault();
      showShortcuts = !showShortcuts;
    }
  }

  function onCaptureKeyUp(e: KeyboardEvent) {
    if ((e.key === 'ArrowLeft' || e.key === 'ArrowRight') && keySeekActive && keySeekIsHolding) {
      e.preventDefault();
      commitKeyboardSeek();
    }
  }

  function onFullscreenChange() {
    const doc = document as any;
    const v = videoEl as any;
    const nativeFs = Boolean(v?.webkitDisplayingFullscreen);
    isFullscreen = Boolean(doc.fullscreenElement || doc.webkitFullscreenElement || nativeFs);
    if (videoEl) {
      videoEl.querySelectorAll('track[data-korafs-track]').forEach((el) => {
        const tt = (el as HTMLTrackElement).track;
        if (tt) tt.mode = nativeFs && subEnabled ? 'showing' : 'hidden';
      });
    }
    imeLockedHeight = 0;
    requestAnimationFrame(() => syncVideoGeometry(true));
  }

  function onWebkitBeginFs() {
    onFullscreenChange();
  }

  function onWebkitEndFs() {
    onFullscreenChange();
  }

  function onWindowBlur() {
    endTouchBoost(true);
    commitKeyboardSeek();
  }

  function onVisibilityChange() {
    if (document.hidden) endTouchBoost(true);
  }

  let unloadSent = false;
  function onPageHideSave(e?: Event) {
    flushPlayerPrefs();
    persistResumeProgress(false);
    if (e instanceof PageTransitionEvent && e.persisted) return;
    if (unloadSent) return;
    unloadSent = true;
    if (hlsSessionId) sendStopHlsSession(hlsSessionId);
  }

  onMount(() => {
    loadPlayerPrefs();
    window.addEventListener('keydown', onCaptureKeyDown, true);
    window.addEventListener('keyup', onCaptureKeyUp, true);
    window.addEventListener('blur', onWindowBlur);
    document.addEventListener('visibilitychange', onVisibilityChange);
    document.addEventListener('fullscreenchange', onFullscreenChange);
    document.addEventListener('webkitfullscreenchange', onFullscreenChange);
    window.addEventListener('pagehide', onPageHideSave);
    window.addEventListener('beforeunload', onPageHideSave);

    syncVideoGeometry(true);
    if (typeof ResizeObserver !== 'undefined' && playerRoot) {
      stageResizeObserver = new ResizeObserver(() => syncVideoGeometry());
      stageResizeObserver.observe(playerRoot);
    }
    window.addEventListener('resize', onWindowResize);
    window.visualViewport?.addEventListener('resize', onWindowResize, { passive: true });
    window.addEventListener('orientationchange', onOrientationReset);

    suspendThumbs();
    void initPlayback(0);
  });

  function onWindowResize() {
    syncVideoGeometry();
  }

  function onOrientationReset() {
    imeLockedHeight = 0;
    setTimeout(() => {
      if (!isDestroyed) syncVideoGeometry(true);
    }, 150);
  }

  $effect(() => {
    const v = videoEl;
    if (!v) return;
    v.addEventListener('webkitbeginfullscreen', onWebkitBeginFs);
    v.addEventListener('webkitendfullscreen', onWebkitEndFs);
    return () => {
      v.removeEventListener('webkitbeginfullscreen', onWebkitBeginFs);
      v.removeEventListener('webkitendfullscreen', onWebkitEndFs);
    };
  });

  $effect(() => {
    const key = `${mount}\0${path}`;
    if (activeMediaKey && key !== activeMediaKey) {
      untrack(() => {
        void initPlayback(0);
      });
    }
  });

  $effect(() => {
    if (!showStats && !isBufferingLoad) return;
    const timer = setInterval(() => {
      if (!document.hidden && (showStats || isBufferingLoad)) {
        sampleLivePlaybackStats();
        if (isBufferingLoad && performance.now() - lastProgressTs > 2200) loadSpeedBps = 0;
      }
    }, 1000);
    return () => clearInterval(timer);
  });

  onDestroy(() => {
    clearAutoNext();
    persistResumeProgress(false);
    window.removeEventListener('keydown', onCaptureKeyDown, true);
    window.removeEventListener('keyup', onCaptureKeyUp, true);
    window.removeEventListener('blur', onWindowBlur);
    document.removeEventListener('visibilitychange', onVisibilityChange);
    document.removeEventListener('fullscreenchange', onFullscreenChange);
    document.removeEventListener('webkitfullscreenchange', onFullscreenChange);
    window.removeEventListener('pagehide', onPageHideSave);
    window.removeEventListener('beforeunload', onPageHideSave);
    if (hideControlsTimer) clearTimeout(hideControlsTimer);
    if (seekFeedbackTimer) clearTimeout(seekFeedbackTimer);
    if (noticeTimer) clearTimeout(noticeTimer);
    if (lockHintTimer) clearTimeout(lockHintTimer);
    if (lockConfirmTimer) clearTimeout(lockConfirmTimer);
    if (boostUnlockTimer) clearTimeout(boostUnlockTimer);
    if (centerTapTimer) clearTimeout(centerTapTimer);
    if (singleTapTimer) clearTimeout(singleTapTimer);
    if (previewDebounceTimer) clearTimeout(previewDebounceTimer);
    if (keySeekPreviewHoldTimer) clearTimeout(keySeekPreviewHoldTimer);
    if (resumeBannerTimer) clearTimeout(resumeBannerTimer);
    if (prefsSaveTimer) clearTimeout(prefsSaveTimer);
    flushPlayerPrefs();
    if (barMoveRaf !== null) {
      cancelAnimationFrame(barMoveRaf);
      barMoveRaf = null;
    }
    if (geometryRaf !== null) {
      cancelAnimationFrame(geometryRaf);
      geometryRaf = null;
    }
    detachStagePointerSafety();
    detachBoundTrackListener();
    cancelStageMoveRaf();
    if (previewAbortCtrl) previewAbortCtrl.abort();
    if (stageResizeObserver) {
      stageResizeObserver.disconnect();
      stageResizeObserver = null;
    }
    window.removeEventListener('resize', onWindowResize);
    window.visualViewport?.removeEventListener('resize', onWindowResize);
    window.removeEventListener('orientationchange', onOrientationReset);
    try {
      if (typeof navigator !== 'undefined' && 'mediaSession' in navigator) {
        for (const act of ['play', 'pause', 'seekbackward', 'seekforward', 'previoustrack', 'nexttrack', 'seekto'] as const) {
          navigator.mediaSession.setActionHandler(act, null);
        }
      }
    } catch {}
    forceStopAllMedia();
    for (const u of blobUrls) URL.revokeObjectURL(u);
    for (const u of previewThumbCache.values()) URL.revokeObjectURL(u);
    previewThumbCache.clear();
    resumeThumbs();
  });
</script>

<!-- 固定暗黑影院色调播放器（不随全局亮/暗主题或主题强调色变化，PC & 移动端全适配） -->
<!-- svelte-ignore a11y_no_static_element_interactions -->
<div
  use:portal
  bind:this={playerRoot}
  data-android={useUnderlaySafeCompositor ? 'true' : undefined}
  role="application"
  oncontextmenu={(e) => { e.preventDefault(); e.stopPropagation(); }}
  onwheel={onStageWheel}
  onpointermove={(e) => {
    if (e.pointerType === 'mouse' && !isLocked && !touchBoostActive) {
      const nowTs = performance.now();
      if (!controlsVisible || nowTs - lastMouseRevealTs >= 200) {
        lastMouseRevealTs = nowTs;
        revealControls(true);
      }
    }
    onStagePointerMove(e);
  }}
  onpointerup={onStagePointerUp}
  onpointercancel={() => {
    cancelStageMoveRaf();
    stageTouchStarted = false;
    endTouchBoost(true);
    touchSwipeMode = 'none';
    touchSwipeScrubbing = false;
    touchSwipePreviewSec = null;
  }}
  onfocusin={onStageFocusIn}
  onfocusout={onStageFocusOut}
  class="cinema-root {useUnderlaySafeCompositor ? 'cinema-android-in' : 'k-overlay-in'} fixed inset-x-0 top-0 z-[75] overflow-hidden bg-[#0F0F10] text-white select-none {imeLockedHeight > 0 ? '' : 'bottom-0'}"
  style="{imeLockedHeight > 0 ? `height: ${imeLockedHeight}px;` : ''} -webkit-touch-callout: none; -webkit-user-select: none; user-select: none;"
>
  <!-- 视频主画面 -->
  <!-- svelte-ignore a11y_media_has_caption -->
  <video
    bind:this={videoEl}
    crossOrigin="use-credentials"
    preload="auto"
    playsInline
    {...({ 'webkit-playsinline': 'true' } as Record<string, string>)}
    ontimeupdate={onVideoTimeUpdate}
    onloadedmetadata={onVideoLoadedMetadata}
    onresize={() => syncVideoGeometry()}
    oncanplay={onVideoCanPlay}
    onplaying={onVideoPlaying}
    onpause={onVideoPause}
    onended={() => {
      isPlaying = false;
      controlsVisible = true;
      persistResumeProgress(true);
      startAutoNextCountdown();
    }}
    onwaiting={onVideoWaiting}
    onerror={onVideoError}
    onratechange={() => { if (videoEl && !touchBoostActive) playbackRate = videoEl.playbackRate; }}
    style={stageBrightness < 0.995 ? `filter: brightness(${stageBrightness});` : undefined}
    class="h-full w-full bg-[#0F0F10] {videoFit === 'cover' ? 'object-cover' : 'object-contain'}"
  ></video>

  <!-- 隐藏本地字幕选择器 -->
  <input bind:this={localSubInput} type="file" accept=".srt,.ass,.ssa,.vtt" class="hidden" onchange={onLocalSubUpload} />

  <!-- 中央交互捕获层（单击暂停/呼出控制栏、双击全屏/快进、移动端长按2x/滑动快进） -->
  <!-- svelte-ignore a11y_click_events_have_key_events -->
  <div
    class="absolute inset-0 z-10 touch-none {controlsVisible || isLocked ? 'cursor-default' : 'cursor-none'}"
    onpointerdown={onStagePointerDown}
    onclick={onStageMouseClick}
    ondblclick={onStageDoubleClick}
  ></div>

  <!-- 自研无框影院字幕渲染层（以 top 绝对像素严格锚定真实视频画面底部安全基线，完全免疫输入法与控制栏抖动） -->
  {#if subEnabled && activeCueLines.length > 0}
    <div
      data-cinema-subtitles="true"
      class="pointer-events-none absolute z-20 flex flex-col items-center gap-0.5 text-center"
      style="top: {subtitleLayout.baselineY}px; left: {subtitleLayout.sideInsetPx}px; right: {subtitleLayout.sideInsetPx}px; transform: translateY(-100%);"
    >
      {#each activeCueLines as line}
        <div
          class="cinema-sub-line max-w-[94%] leading-snug font-semibold text-white"
          style="font-size: {subtitleLayout.fontSizePx}px;"
        >
          {line}
        </div>
      {/each}
    </div>
  {/if}

  <!-- 锁屏状态下的极简解锁按钮 -->
  {#if isLocked && lockHintVisible}
    <button
      type="button"
      onclick={(e) => {
        e.stopPropagation();
        isLocked = false;
        lockHintVisible = false;
        revealControls(true);
      }}
      class="cinema-glass absolute top-1/2 z-40 flex h-10 -translate-y-1/2 items-center gap-1.5 rounded-full px-3.5 text-xs font-medium whitespace-nowrap text-white shadow-xl transition active:scale-95"
      style="left: calc(1.25rem + env(safe-area-inset-left, 0px));"
    >
      <svg viewBox="0 0 24 24" class="h-4 w-4 shrink-0" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">
        <rect x="3" y="11" width="18" height="11" rx="2" /><path d="M7 11V7a5 5 0 0 1 10 0v4" />
      </svg>
      <span class="leading-none">{appStore.t('player.unlockScreen')}</span>
    </button>
  {/if}

  <!-- 顶部影院控制栏（返回 + 标题/元信息 + 右上双毛玻璃菜单入口） -->
  {#if !isLocked}
    <header
      aria-hidden={!controlsVisible}
      inert={!controlsVisible}
      onpointerdown={(e) => e.stopPropagation()}
      onpointerup={(e) => e.stopPropagation()}
      class="cinema-top-grad cinema-safe-header pointer-events-none absolute inset-x-0 top-0 z-30 flex items-center justify-between gap-2 pb-8 transition-opacity duration-200 sm:pb-10 {controlsVisible ? 'visible opacity-100' : 'invisible opacity-0'}"
    >
      <div class="{controlsVisible ? 'pointer-events-auto' : 'pointer-events-none'} flex min-w-0 flex-1 items-center gap-1.5 sm:gap-3">
        <button
          type="button"
          onclick={(e) => { e.stopPropagation(); handleClose(); }}
          title={appStore.t('player.backEsc')}
          class="cinema-icon-btn shrink-0 text-white/90"
        >
          <svg viewBox="0 0 24 24" class="cinema-svg" fill="none" stroke="currentColor" stroke-width="2.1" stroke-linecap="round" stroke-linejoin="round">
            <path d="M19 12H5" /><path d="m12 19-7-7 7-7" />
          </svg>
        </button>
        <div class="min-w-0 flex-1">
          <div class="cinema-title truncate font-semibold tracking-tight text-white">{displayName}</div>
          <div class="h-[16.5px] truncate text-[11px] font-medium leading-[16.5px] text-white/55 transition-opacity duration-150 {subtitleBadgeText ? 'opacity-100' : 'opacity-0'}">{subtitleBadgeText || '\u00A0'}</div>
        </div>
      </div>

      <!-- 右上角双入口：音频与字幕 + 播放与设置（移动端自动收缩为圆形图标按钮） -->
      <div class="{controlsVisible ? 'pointer-events-auto' : 'pointer-events-none'} flex shrink-0 items-center gap-1.5 sm:gap-2">
        <button
          type="button"
          onclick={(e) => { e.stopPropagation(); toggleMenu('audio_sub'); }}
          title={appStore.t('player.audioSub')}
          class="cinema-pill-btn {openMenu === 'audio_sub' ? 'cinema-pill-active' : ''}"
        >
          <svg viewBox="0 0 24 24" class="cinema-pill-svg shrink-0" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round">
            <rect x="2" y="4" width="20" height="16" rx="2" /><path d="M7 15h4M15 15h2M7 11h2M13 11h4" />
          </svg>
          <span class="hidden leading-none sm:inline">{appStore.t('player.audioSub')}</span>
        </button>

        <button
          type="button"
          onclick={(e) => { e.stopPropagation(); toggleMenu('quality'); }}
          title={appStore.t('player.qualityPlay')}
          class="cinema-pill-btn {openMenu === 'quality' ? 'cinema-pill-active' : ''}"
        >
          <svg viewBox="0 0 24 24" class="cinema-pill-svg shrink-0" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round">
            <circle cx="12" cy="12" r="3" />
            <path d="M19.4 15a1.65 1.65 0 0 0 .33 1.82l.06.06a2 2 0 0 1-2.83 2.83l-.06-.06a1.65 1.65 0 0 0-1.82-.33 1.65 1.65 0 0 0-1 1.51V21a2 2 0 0 1-4 0v-.09A1.65 1.65 0 0 0 9 19.4a1.65 1.65 0 0 0-1.82.33l-.06.06a2 2 0 0 1-2.83-2.83l-.06-.06a1.65 1.65 0 0 0 .33-1.82 1.65 1.65 0 0 0-1.51-1H3a2 2 0 0 1 0-4h.09A1.65 1.65 0 0 0 4.6 9a1.65 1.65 0 0 0-.33-1.82l-.06-.06a2 2 0 0 1 2.83-2.83l.06.06a1.65 1.65 0 0 0 1.82.33H9a1.65 1.65 0 0 0 1-1.51V3a2 2 0 0 1 4 0v.09a1.65 1.65 0 0 0 1 1.51 1.65 1.65 0 0 0 1.82-.33l.06-.06a2 2 0 0 1 2.83 2.83l-.06.06a1.65 1.65 0 0 0-.33 1.82V9a1.65 1.65 0 0 0 1.51 1H21a2 2 0 0 1 0 4h-.09a1.65 1.65 0 0 0-1.51 1z" />
          </svg>
          <span class="hidden leading-none sm:inline">{appStore.t('player.qualityPlay')}</span>
        </button>
      </div>
    </header>
  {/if}

  <!-- 右上角毛玻璃双栏下钻面板（原生影院风格，PC 与移动端按内容自适应收窄避免空旷） -->
  {#if openMenu !== 'none' && !isLocked}
    <!-- svelte-ignore a11y_click_events_have_key_events -->
    <div
      onpointerdown={(e) => e.stopPropagation()}
      onpointerup={(e) => e.stopPropagation()}
      onclick={(e) => e.stopPropagation()}
      class="cinema-glass cinema-scroll cinema-menu-panel absolute z-40 max-h-[calc(100dvh-4.75rem)] overflow-y-auto rounded-2xl p-3 text-[13px] text-white shadow-xl sm:max-h-[68dvh] {openMenu === 'quality' ? 'w-[min(256px,calc(100vw-1.5rem))] sm:w-[264px]' : 'w-[min(284px,calc(100vw-1.5rem))] sm:w-[292px]'}"
      style="right: calc(0.75rem + env(safe-area-inset-right, 0px));"
    >
      {#if openMenu === 'quality'}
        {#if subMenu === 'root'}
          <!-- 两栏并列：转码模式 + 画面比例 -->
          <div class="grid grid-cols-2 gap-2.5 pb-2.5">
            <div class="space-y-0.5">
              <div class="px-2 pb-1 text-xs font-medium text-white/50">{appStore.t('player.transcodeMode')}</div>
              <button
                type="button"
                disabled={directPlayUnsupported}
                onclick={() => {
                  if (directPlayUnsupported || !isServerTranscodeSelected) return;
                  forceTranscode = false;
                  closeMenus();
                  void initPlayback(getCurrentAbsSec());
                }}
                class="flex w-full items-center justify-between gap-1 rounded-lg px-2 py-1.5 text-left transition {directPlayUnsupported ? 'cursor-not-allowed text-white/30' : !isServerTranscodeSelected ? 'font-semibold text-white hover:bg-white/10' : 'text-white/75 hover:bg-white/10'}"
              >
                <span class="truncate">{appStore.t('player.modeDirect')}</span>
                {#if !directPlayUnsupported && !isServerTranscodeSelected}<span class="shrink-0 text-white">✓</span>{/if}
              </button>
              <button
                type="button"
                onclick={() => {
                  if (isServerTranscodeSelected) return;
                  forceTranscode = true;
                  closeMenus();
                  void initPlayback(getCurrentAbsSec());
                }}
                class="flex w-full items-center justify-between gap-1 rounded-lg px-2 py-1.5 text-left transition hover:bg-white/10 {isServerTranscodeSelected ? 'font-semibold text-white' : 'text-white/75'}"
              >
                <span class="truncate">{appStore.t('player.modeTranscode')}</span>
                {#if isServerTranscodeSelected}<span class="shrink-0 text-white">✓</span>{/if}
              </button>
            </div>

            <div class="space-y-0.5 border-l border-white/10 pl-2.5">
              <div class="px-2 pb-1 text-xs font-medium text-white/50">{appStore.t('player.videoFit')}</div>
              <button
                type="button"
                onclick={() => { videoFit = 'contain'; savePlayerPrefs(); }}
                class="flex w-full items-center justify-between gap-1 rounded-lg px-2 py-1.5 text-left transition hover:bg-white/10 {videoFit === 'contain' ? 'font-semibold text-white' : 'text-white/75'}"
              >
                <span class="truncate">{appStore.t('player.fitContain')}</span>
                {#if videoFit === 'contain'}<span class="shrink-0 text-white">✓</span>{/if}
              </button>
              <button
                type="button"
                onclick={() => { videoFit = 'cover'; savePlayerPrefs(); }}
                class="flex w-full items-center justify-between gap-1 rounded-lg px-2 py-1.5 text-left transition hover:bg-white/10 {videoFit === 'cover' ? 'font-semibold text-white' : 'text-white/75'}"
              >
                <span class="truncate">{appStore.t('player.fitCover')}</span>
                {#if videoFit === 'cover'}<span class="shrink-0 text-white">✓</span>{/if}
              </button>
            </div>
          </div>

          <!-- 底部操作行：倍速 / 快进 / 截图 / 播放信息 / 快捷键 -->
          <div class="space-y-0.5 border-t border-white/10 pt-2">
            <button
              type="button"
              onclick={() => (subMenu = 'speed')}
              class="flex w-full items-center justify-between rounded-lg px-2 py-1.5 transition hover:bg-white/10"
            >
              <span class="text-white/90">{appStore.t('player.speedTitle')}</span>
              <span class="flex items-center gap-1 text-xs text-white/60">
                <span>{playbackRate === 1 ? appStore.t('player.speedNormal') : `${playbackRate}×`}</span>
                <svg viewBox="0 0 24 24" class="h-3.5 w-3.5 shrink-0 opacity-70" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round"><path d="m9 18 6-6-6-6" /></svg>
              </span>
            </button>
            <button
              type="button"
              onclick={() => (subMenu = 'skip')}
              class="flex w-full items-center justify-between rounded-lg px-2 py-1.5 transition hover:bg-white/10"
            >
              <span class="text-white/90">{appStore.t('player.skipInterval')}</span>
              <span class="flex items-center gap-1 text-xs text-white/60">
                <span>{skipIntervalSec}s</span>
                <svg viewBox="0 0 24 24" class="h-3.5 w-3.5 shrink-0 opacity-70" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round"><path d="m9 18 6-6-6-6" /></svg>
              </span>
            </button>
            <button
              type="button"
              onclick={() => {
                showStats = !showStats;
                if (showStats) sampleLivePlaybackStats();
                closeMenus();
              }}
              class="flex w-full items-center justify-between rounded-lg px-2 py-1.5 transition hover:bg-white/10"
            >
              <span class="text-white/90">{appStore.t('player.playbackInfo')}</span>
              <span class="text-xs text-white/60">{liveHeight || probedHeight ? `${liveHeight || probedHeight}p` : probedContainer || '—'}</span>
            </button>
            <button
              type="button"
              onclick={() => {
                closeMenus();
                showShortcuts = true;
              }}
              class="hidden w-full items-center justify-between rounded-lg px-2 py-1.5 transition hover:bg-white/10 sm:flex"
            >
              <span class="text-white/90">{appStore.t('player.shortcutsBtn')}</span>
              <span class="font-mono text-[11px] text-white/50">?</span>
            </button>
          </div>
        {:else if subMenu === 'speed'}
          <button
            type="button"
            onclick={() => (subMenu = 'root')}
            class="mb-2 flex w-full items-center gap-1.5 border-b border-white/10 pb-2 text-left font-semibold text-white"
          >
            <svg viewBox="0 0 24 24" class="h-3.5 w-3.5 shrink-0" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round"><path d="m15 18-6-6 6-6" /></svg>
            <span>{appStore.t('player.speedTitle')}</span>
          </button>
          <div class="flex flex-col gap-0.5">
            {#each SPEED_OPTIONS as r}
              <button
                type="button"
                onclick={() => { setSpeed(r); subMenu = 'root'; }}
                class="flex h-8 w-full items-center justify-between rounded-lg px-2.5 transition hover:bg-white/10 {playbackRate === r ? 'bg-white/12 font-semibold text-white' : 'text-white/75'}"
              >
                <span class="flex items-center gap-2">
                  <span class="w-[3.4rem] text-left font-mono text-[13px] tracking-tight tabular-nums">{r.toFixed(2)}×</span>
                  {#if r === 1}
                    <span class="rounded bg-white/10 px-1.5 py-0.5 text-[10px] leading-none font-normal text-white/60">{appStore.t('player.speedNormal')}</span>
                  {/if}
                </span>
                <span class="flex w-4 shrink-0 items-center justify-center text-white">
                  {#if playbackRate === r}
                    <svg viewBox="0 0 24 24" class="h-3.5 w-3.5" fill="none" stroke="currentColor" stroke-width="2.6" stroke-linecap="round" stroke-linejoin="round"><path d="M5 13l4 4L19 7" /></svg>
                  {/if}
                </span>
              </button>
            {/each}
          </div>
        {:else if subMenu === 'skip'}
          <button
            type="button"
            onclick={() => (subMenu = 'root')}
            class="mb-2 flex w-full items-center gap-1.5 border-b border-white/10 pb-2 text-left font-semibold text-white"
          >
            <svg viewBox="0 0 24 24" class="h-3.5 w-3.5 shrink-0" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round"><path d="m15 18-6-6 6-6" /></svg>
            <span>{appStore.t('player.skipInterval')}</span>
          </button>
          <div class="flex flex-col gap-0.5">
            {#each SKIP_OPTIONS as s}
              <button
                type="button"
                onclick={() => { skipIntervalSec = s; savePlayerPrefs(); subMenu = 'root'; }}
                class="flex h-8 w-full items-center justify-between rounded-lg px-2.5 transition hover:bg-white/10 {skipIntervalSec === s ? 'bg-white/12 font-semibold text-white' : 'text-white/75'}"
              >
                <span class="font-mono text-[13px] tabular-nums">{s}s</span>
                <span class="flex w-4 shrink-0 items-center justify-center text-white">
                  {#if skipIntervalSec === s}
                    <svg viewBox="0 0 24 24" class="h-3.5 w-3.5" fill="none" stroke="currentColor" stroke-width="2.6" stroke-linecap="round" stroke-linejoin="round"><path d="M5 13l4 4L19 7" /></svg>
                  {/if}
                </span>
              </button>
            {/each}
          </div>
        {/if}
      {:else if openMenu === 'audio_sub'}
        {#if subMenu === 'root'}
          <!-- 双栏轨道选择（仅放音轨与字幕，消除左栏下方大面积留白） -->
          <div class="grid grid-cols-2 gap-2.5 pb-2.5">
            <!-- 左栏：音轨 -->
            <div class="cinema-scroll max-h-40 space-y-0.5 overflow-y-auto pr-0.5">
              <div class="px-2 pb-1 text-xs font-medium text-white/50">{appStore.t('player.audio')}</div>
              {#if audioTracks.length === 0}
                <div class="px-2 py-1.5 text-white/45">—</div>
              {:else}
                {#each audioTracks as t, idx}
                  {@const isCur = selectedAudio === t.index || (selectedAudio === null && idx === 0)}
                  <button
                    type="button"
                    onclick={() => {
                      if (isCur) return;
                      selectedAudio = idx === 0 ? null : t.index;
                      if (idx === 0) {
                        directPlayUnsupported = false;
                        skipFastDirectPlay = false;
                      }
                      closeMenus();
                      void initPlayback(getCurrentAbsSec());
                    }}
                    class="flex w-full items-center justify-between gap-1 rounded-lg px-2 py-1.5 text-left transition hover:bg-white/10 {isCur ? 'font-semibold text-white' : 'text-white/75'}"
                  >
                    <span class="truncate">{t.title || t.language || `#${idx + 1}`} <span class="text-[11px] opacity-55">{t.codec.toUpperCase()}</span></span>
                    {#if isCur}<span class="shrink-0 text-white">✓</span>{/if}
                  </button>
                {/each}
              {/if}
            </div>

            <!-- 右栏：字幕列表 -->
            <div class="cinema-scroll max-h-40 space-y-0.5 overflow-y-auto border-l border-white/10 pl-2.5">
              <div class="px-2 pb-1 text-xs font-medium text-white/50">{appStore.t('player.subtitle')}</div>
              <button
                type="button"
                onclick={() => void disableSub()}
                class="flex w-full items-center justify-between rounded-lg px-2 py-1.5 text-left transition hover:bg-white/10 {!subEnabled || activeSubSource.kind === 'none' ? 'font-semibold text-white' : 'text-white/75'}"
              >
                <span>{appStore.t('player.offShort')}</span>
                {#if !subEnabled || activeSubSource.kind === 'none'}<span>✓</span>{/if}
              </button>
              {#if activeSubSource.kind === 'vtt_text'}
                <button
                  type="button"
                  onclick={() => {
                    userDisabledSub = false;
                    subEnabled = true;
                    void applyActiveSubtitle();
                  }}
                  class="flex w-full items-center justify-between gap-1 rounded-lg px-2 py-1.5 text-left transition hover:bg-white/10 {subEnabled ? 'font-semibold text-white' : 'text-white/75'}"
                >
                  <span class="truncate">{activeSubSource.label}</span>
                  {#if subEnabled}<span class="shrink-0">✓</span>{/if}
                </button>
              {/if}
              {#each externalSubs as s}
                {@const isCur = subEnabled && activeSubSource.kind === 'external' && activeSubSource.path === s.path}
                <button
                  type="button"
                  onclick={() => void selectExternalSub(s)}
                  class="flex w-full items-center justify-between gap-1 rounded-lg px-2 py-1.5 text-left transition hover:bg-white/10 {isCur ? 'font-semibold text-white' : 'text-white/75'}"
                >
                  <span class="truncate">{s.name}</span>
                  {#if isCur}<span class="shrink-0">✓</span>{/if}
                </button>
              {/each}
              {#each subtitleTracks as t}
                {@const isCur = subEnabled && activeSubSource.kind === 'embedded' && activeSubSource.index === t.index}
                <button
                  type="button"
                  onclick={() => void selectEmbeddedSub(t)}
                  class="flex w-full items-center justify-between gap-1 rounded-lg px-2 py-1.5 text-left transition hover:bg-white/10 {isCur ? 'font-semibold text-white' : 'text-white/75'}"
                >
                  <span class="truncate">{t.title || t.language || appStore.t('player.embeddedTag')}</span>
                  {#if isCur}<span class="shrink-0">✓</span>{/if}
                </button>
              {/each}
            </div>
          </div>

          <!-- 字幕来源操作：并排两列 -->
          <div class="grid grid-cols-2 gap-1 border-t border-white/10 py-1.5">
            <button
              type="button"
              onclick={() => localSubInput?.click()}
              class="flex items-center justify-center gap-1.5 rounded-lg px-2 py-1.5 text-xs text-white/85 transition hover:bg-white/10 hover:text-white"
            >
              <svg viewBox="0 0 24 24" class="h-3.5 w-3.5 shrink-0 text-white/75" fill="none" stroke="currentColor" stroke-width="2.1" stroke-linecap="round" stroke-linejoin="round">
                <path d="M12 5v14M5 12h14" />
              </svg>
              <span class="truncate leading-none">{appStore.t('player.uploadSub')}</span>
            </button>
            <button
              type="button"
              onclick={() => {
                subMenu = 'online_sub';
                if (onlineResults.length === 0 && !onlineSearching) void searchOnlineSubtitles();
              }}
              class="flex items-center justify-center gap-1.5 rounded-lg px-2 py-1.5 text-xs text-white/85 transition hover:bg-white/10 hover:text-white"
            >
              <svg viewBox="0 0 24 24" class="h-3.5 w-3.5 shrink-0 text-white/75" fill="none" stroke="currentColor" stroke-width="2.1" stroke-linecap="round" stroke-linejoin="round">
                <circle cx="11" cy="11" r="7" /><path d="m20 20-3.5-3.5" />
              </svg>
              <span class="truncate leading-none">{appStore.t('player.searchOnlineSub')}</span>
            </button>
          </div>

          <!-- 字幕外观与同步 -->
          <div class="space-y-0.5 border-t border-white/10 pt-1.5">
            <button
              type="button"
              onclick={() => (subMenu = 'sub_style')}
              class="flex w-full items-center justify-between rounded-lg px-2 py-1.5 transition hover:bg-white/10"
            >
              <span class="text-white/90">{appStore.t('player.customizeSub')}</span>
              <span class="flex items-center gap-1 text-xs text-white/60">
                <span>{Math.round(subScale * 100)}%</span>
                <svg viewBox="0 0 24 24" class="h-3.5 w-3.5 shrink-0 opacity-70" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round"><path d="m9 18 6-6-6-6" /></svg>
              </span>
            </button>
            <button
              type="button"
              onclick={() => (subMenu = 'sub_sync')}
              class="flex w-full items-center justify-between rounded-lg px-2 py-1.5 transition hover:bg-white/10"
            >
              <span class="text-white/90">{appStore.t('player.syncSub')}</span>
              <span class="flex items-center gap-1 text-xs text-white/60">
                <span class="tabular-nums">{subOffsetSec > 0 ? `+${subOffsetSec.toFixed(1)}s` : `${subOffsetSec.toFixed(1)}s`}</span>
                <svg viewBox="0 0 24 24" class="h-3.5 w-3.5 shrink-0 opacity-70" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round"><path d="m9 18 6-6-6-6" /></svg>
              </span>
            </button>
          </div>
        {:else if subMenu === 'sub_style'}
          <button
            type="button"
            onclick={() => (subMenu = 'root')}
            class="mb-2 flex w-full items-center gap-1.5 border-b border-white/10 pb-2 text-left font-semibold text-white"
          >
            <svg viewBox="0 0 24 24" class="h-3.5 w-3.5 shrink-0" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round"><path d="m15 18-6-6 6-6" /></svg>
            <span>{appStore.t('player.customizeSub')}</span>
          </button>
          <div class="grid grid-cols-2 gap-1">
            {#each [
              { v: 0.8, label: appStore.t('player.subSizeS') },
              { v: 1.0, label: appStore.t('player.subSizeM') },
              { v: 1.2, label: appStore.t('player.subSizeL') },
              { v: 1.4, label: appStore.t('player.subSizeXL') },
            ] as sz}
              <button
                type="button"
                onclick={() => { subScale = sz.v; savePlayerPrefs(); }}
                class="flex w-full items-center justify-between rounded-lg px-2.5 py-1.5 transition hover:bg-white/10 {subScale === sz.v ? 'font-semibold text-white' : 'text-white/75'}"
              >
                <span>{sz.label}</span>
                {#if subScale === sz.v}<span>✓</span>{/if}
              </button>
            {/each}
          </div>
        {:else if subMenu === 'sub_sync'}
          <button
            type="button"
            onclick={() => (subMenu = 'root')}
            class="mb-2 flex w-full items-center gap-1.5 border-b border-white/10 pb-2 text-left font-semibold text-white"
          >
            <svg viewBox="0 0 24 24" class="h-3.5 w-3.5 shrink-0" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round"><path d="m15 18-6-6 6-6" /></svg>
            <span>{appStore.t('player.syncSub')}</span>
          </button>
          <div class="flex items-center justify-between gap-2 py-1.5">
            <button
              type="button"
              onclick={() => { subOffsetSec = Math.round((subOffsetSec - 0.5) * 10) / 10; void applyActiveSubtitle(); }}
              class="flex-1 rounded-lg bg-white/10 py-1.5 font-medium hover:bg-white/18"
            >-0.5s</button>
            <button
              type="button"
              onclick={() => { subOffsetSec = 0; void applyActiveSubtitle(); }}
              class="rounded-lg bg-white/10 px-3 py-1.5 font-mono tabular-nums hover:bg-white/18"
            >{subOffsetSec > 0 ? `+${subOffsetSec.toFixed(1)}s` : `${subOffsetSec.toFixed(1)}s`}</button>
            <button
              type="button"
              onclick={() => { subOffsetSec = Math.round((subOffsetSec + 0.5) * 10) / 10; void applyActiveSubtitle(); }}
              class="flex-1 rounded-lg bg-white/10 py-1.5 font-medium hover:bg-white/18"
            >+0.5s</button>
          </div>
        {:else if subMenu === 'online_sub'}
          <button
            type="button"
            onclick={() => (subMenu = 'root')}
            class="mb-2 flex w-full items-center gap-2 border-b border-white/10 pb-2 text-left text-[13px] font-semibold text-white"
          >
            <svg viewBox="0 0 24 24" class="h-3.5 w-3.5 shrink-0" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round"><path d="m15 18-6-6 6-6" /></svg>
            <span class="leading-none">{appStore.t('player.searchOnlineSub')}</span>
          </button>

          <div class="space-y-2">
            <div class="flex items-center gap-1.5">
              <input
                type="text"
                bind:value={onlineQuery}
                placeholder={displayName}
                onkeydown={(e) => { if (e.key === 'Enter') void searchOnlineSubtitles(); }}
                class="h-8 min-h-9 min-w-0 flex-1 rounded-lg border border-white/15 bg-white/8 px-2.5 text-xs text-white placeholder-white/40 outline-none focus:border-white/35 sm:min-h-0"
              />
              <button
                type="button"
                disabled={onlineSearching}
                onclick={() => void searchOnlineSubtitles()}
                class="flex h-9 shrink-0 items-center justify-center rounded-lg bg-[#E50914] px-3 text-xs font-medium text-white transition hover:brightness-110 disabled:opacity-50 sm:h-8"
              >
                {onlineSearching ? '…' : appStore.t('common.search')}
              </button>
            </div>

            <div class="flex flex-wrap items-center justify-between gap-2">
              <select
                bind:value={onlineLang}
                style="color-scheme: dark;"
                class="h-7 min-h-9 min-w-0 rounded-lg border border-white/15 bg-[#18181d] px-2 text-xs text-white outline-none sm:min-h-0"
              >
                {#each SUB_LANG_OPTIONS as opt}
                  <option value={opt.value} class="bg-[#18181d] text-white">{opt.label}</option>
                {/each}
              </select>
              <label class="flex shrink-0 items-center gap-1.5 text-xs whitespace-nowrap text-white/75 {isReadonly ? 'cursor-not-allowed opacity-40' : 'cursor-pointer'}">
                <input type="checkbox" bind:checked={saveBesideVideo} disabled={isReadonly} class="h-3.5 w-3.5 accent-[#E50914]" />
                <span class="leading-none">{appStore.t('player.saveBesideVideo')}</span>
              </label>
            </div>

            {#if matchedMeta}
              <div class="truncate text-xs text-white/55">
                {matchedMeta.englishTitle || ''} {matchedMeta.imdbId ? `(${matchedMeta.imdbId})` : ''}
              </div>
            {/if}

            {#if onlineError}
              <div class="rounded-lg bg-red-500/15 px-2.5 py-1.5 text-xs text-red-300">{onlineError}</div>
            {/if}

            <div class="cinema-scroll max-h-[38dvh] space-y-1.5 overflow-y-auto pr-0.5">
              {#each onlineResults as item (item.id)}
                <button
                  type="button"
                  disabled={applyingSubId === item.id}
                  onclick={() => void applyOnlineSubtitle(item)}
                  class="flex w-full items-center justify-between gap-2 rounded-xl border border-white/10 bg-white/[0.04] px-2.5 py-2 text-left transition hover:bg-white/12 disabled:opacity-50"
                >
                  <div class="min-w-0 flex-1">
                    <div class="truncate text-xs font-medium text-white">{item.title}</div>
                    <div class="mt-0.5 text-[11px] text-white/55">{item.provider} · {item.lang} · {item.format.toUpperCase()}</div>
                  </div>
                  <span class="shrink-0 rounded-md bg-white/12 px-2 py-1 text-[11px] leading-none font-medium text-white">
                    {applyingSubId === item.id ? '…' : appStore.t('player.applySub')}
                  </span>
                </button>
              {/each}
            </div>
          </div>
        {/if}
      {/if}
    </div>
  {/if}

  <!-- 底部影院控制栏（全宽极细进度条 + 高度严格对齐的单行核心控制栏） -->
  {#if !isLocked}
    <!-- svelte-ignore a11y_click_events_have_key_events, a11y_no_noninteractive_element_interactions -->
    <footer
      bind:this={footerEl}
      aria-hidden={!controlsVisible}
      inert={!controlsVisible}
      onpointerdown={(e) => e.stopPropagation()}
      onpointerup={(e) => e.stopPropagation()}
      onclick={(e) => e.stopPropagation()}
      class="cinema-bottom-grad cinema-safe-footer pointer-events-none absolute inset-x-0 bottom-0 z-30 flex flex-col gap-1 pt-8 transition-opacity duration-200 sm:gap-1.5 sm:pt-10 {controlsVisible ? 'visible opacity-100' : 'invisible opacity-0'}"
    >
      <!-- 全宽极细进度条行（100% 满宽，更精准拖拽与预览） -->
      <div class="{controlsVisible ? 'pointer-events-auto' : 'pointer-events-none'} flex w-full items-center">
        <div
          bind:this={progressBarEl}
          onpointerenter={(e) => {
            if (e.pointerType === 'mouse') {
              isHoveringBar = true;
              updateProgressBarRect();
              const { pct, sec } = calcBarSecFromClientX(e.clientX);
              hoverBarPct = pct;
              hoverBarSec = sec;
              requestPreviewThumb(sec);
            }
          }}
          onpointerleave={() => { if (!isDraggingBar) isHoveringBar = false; }}
          onpointermove={onBarPointerMove}
          onpointerdown={onBarPointerDown}
          onpointerup={onBarPointerUp}
          onpointercancel={onBarPointerCancel}
          class="cinema-bar-hit group relative flex flex-1 cursor-pointer items-center touch-none"
        >
          <!-- 进度条上方画面缩略图 + 时间预览浮窗（支持鼠标悬停、拖拽及 PC 键盘左右键快进） -->
          {#if previewVisible}
            {#if !isAudioOnlyFile && previewThumbUrl}
              <div
                class="pointer-events-none absolute bottom-[calc(100%+10px)] z-40 -translate-x-1/2 overflow-hidden rounded-xl border border-white/20 bg-[#0d0d10] shadow-[0_10px_28px_rgba(0,0,0,0.72)]"
                style="left: clamp(88px, {previewTargetPct}%, calc(100% - 88px)); width: 168px;"
              >
                <div class="relative w-full overflow-hidden bg-black" style="aspect-ratio: {previewAspectRatio};">
                  <img
                    src={previewThumbUrl}
                    alt=""
                    class="h-full w-full object-cover"
                    draggable="false"
                  />
                  <div class="absolute inset-x-0 bottom-0 bg-gradient-to-t from-black/85 via-black/45 to-transparent px-2 pt-3 pb-1 text-center text-[11px] font-semibold tracking-tight text-white tabular-nums">
                    {#if keySeekPreviewSec !== null && keySeekDeltaLabel}
                      <span class="mr-1 text-[#ff4d57]">{keySeekDeltaLabel}</span>
                    {/if}
                    <span>{fmtClock(previewTargetSec)}</span>
                  </div>
                </div>
              </div>
            {:else}
              <div
                class="pointer-events-none absolute bottom-[calc(100%+8px)] z-40 -translate-x-1/2 rounded-md border border-white/15 bg-[#141418]/95 px-2.5 py-1 text-xs font-medium text-white tabular-nums shadow-lg"
                style="left: clamp(32px, {previewTargetPct}%, calc(100% - 32px));"
              >
                {#if keySeekPreviewSec !== null && keySeekDeltaLabel}
                  <span class="mr-1 text-[#ff4d57]">{keySeekDeltaLabel}</span>
                {/if}
                <span>{fmtClock(previewTargetSec)}</span>
              </div>
            {/if}
          {/if}

          <!-- 进度轨道（纯 GPU scaleX 合成，零回流零滞后） -->
          <div class="relative w-full overflow-visible rounded-full bg-white/25 transition-[height] duration-150 {isHoveringBar || isDraggingBar ? 'h-1.5' : 'h-[3px]'}">
            <!-- 缓冲轨道 -->
            <div class="absolute inset-0 origin-left rounded-full bg-white/35" style="transform: scaleX({bufferedPct / 100}); will-change: transform;"></div>
            <!-- 悬停预览段（纯白微透明） -->
            {#if isHoveringBar && !isDraggingBar}
              <div class="absolute inset-0 origin-left rounded-full bg-white/75" style="transform: scaleX({hoverBarPct / 100}); will-change: transform;"></div>
            {/if}
            <!-- 已播放轨道（默认鲜红 #E50914，悬停/拖拽时高亮白） -->
            <div
              class="absolute inset-0 origin-left rounded-full transition-colors duration-150 {isHoveringBar || isDraggingBar ? 'bg-white' : 'bg-[#E50914]'}"
              style="transform: scaleX({playedPct / 100}); will-change: transform;"
            ></div>
            <!-- 进度滑块圆点（纯 GPU translate3d 合成，无布局回流） -->
            <div
              class="pointer-events-none absolute inset-0"
              style="transform: translate3d({playedPct}%, 0, 0); will-change: transform;"
            >
              <div
                class="absolute top-1/2 left-0 h-2.5 w-2.5 -translate-x-1/2 -translate-y-1/2 rounded-full shadow transition-[transform,background-color] duration-150 {isHoveringBar || isDraggingBar ? 'scale-[1.4] bg-white' : 'scale-100 bg-[#E50914]'}"
              ></div>
            </div>
          </div>
        </div>
      </div>

      <!-- 移动端专属时间行（贴合进度条左右两端，彻底杜绝窄屏与控制按钮重叠） -->
      <div class="pointer-events-none -mt-1 flex items-center justify-between px-0.5 font-mono text-[11px] leading-none font-medium tabular-nums sm:hidden">
        <span class="text-white/90">{fmtClock(displayCurrentSec)}</span>
        <span class="text-white/60">{fmtClock(totalDuration)}</span>
      </div>

      <!-- 底部单行控制栏（所有图标、音量容器、时间读数与倍速胶囊严格等高对齐 --cinema-btn） -->
      <div class="{controlsVisible ? 'pointer-events-auto' : 'pointer-events-none'} cinema-controls-row flex items-center justify-between gap-2">
        <!-- 左下角：播放暂停 + 音量 + 内联时间读数 -->
        <div class="flex h-full min-w-0 items-center gap-0.5 sm:gap-1">
          <button
            type="button"
            onclick={togglePlay}
            class="cinema-icon-btn relative shrink-0 text-white"
            aria-label={appStore.lang === 'en' ? 'Play or Pause' : appStore.lang === 'zh-tw' ? '播放或暫停' : '播放或暂停'}
          >
            <span class="cinema-play-svg relative block">
              <svg
                viewBox="0 0 24 24"
                class="absolute inset-0 h-full w-full transition-[transform,opacity] duration-200 ease-out {isPlaying ? 'scale-100 opacity-100' : 'scale-75 opacity-0'}"
                fill="currentColor"
              >
                <rect x="6.5" y="4.8" width="3.6" height="14.4" rx="1.1" />
                <rect x="13.9" y="4.8" width="3.6" height="14.4" rx="1.1" />
              </svg>
              <svg
                viewBox="0 0 24 24"
                class="absolute inset-0 h-full w-full transition-[transform,opacity] duration-200 ease-out {isPlaying ? 'scale-75 opacity-0' : 'scale-100 opacity-100'}"
                fill="currentColor"
              >
                <path d="M7.5 5.65c0-.89.98-1.43 1.74-.96l10.32 6.35a1.12 1.12 0 0 1 0 1.92L9.24 19.31c-.76.47-1.74-.07-1.74-.96V5.65Z" />
              </svg>
            </span>
          </button>

          <!-- 音量按钮 + 桌面悬停横向展开白色音量条 -->
          <div
            onpointerenter={() => (volumeHover = true)}
            onpointerleave={() => (volumeHover = false)}
            class="flex h-full shrink-0 items-center gap-1 rounded-full transition sm:gap-1.5 {volumeHover ? 'sm:bg-white/10 sm:pr-3' : ''}"
          >
            <button
              type="button"
              onclick={toggleMute}
              class="cinema-icon-btn text-white/90"
              aria-label={appStore.lang === 'en' ? 'Mute' : appStore.lang === 'zh-tw' ? '靜音' : '静音'}
            >
              {#if muted || volume === 0}
                <svg viewBox="0 0 24 24" class="cinema-svg" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round">
                  <polygon points="11 5 6 9 2 9 2 15 6 15 11 19 11 5" /><line x1="23" y1="9" x2="17" y2="15" /><line x1="17" y1="9" x2="23" y2="15" />
                </svg>
              {:else}
                <svg viewBox="0 0 24 24" class="cinema-svg" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round">
                  <polygon points="11 5 6 9 2 9 2 15 6 15 11 19 11 5" /><path d="M15.54 8.46a5 5 0 0 1 0 7.07" /><path d="M19.07 4.93a10 10 0 0 1 0 14.14" />
                </svg>
              {/if}
            </button>
            <div class="hidden h-full overflow-hidden transition-[width,opacity] duration-200 sm:flex sm:items-center {volumeHover ? 'w-20 opacity-100' : 'w-0 opacity-0'}">
              <input
                type="range"
                min="0"
                max="1"
                step="0.02"
                value={muted ? 0 : volume}
                oninput={(e) => setVolumeVal(Number((e.currentTarget as HTMLInputElement).value))}
                style="background: linear-gradient(to right, #ffffff {(muted ? 0 : volume) * 100}%, rgba(255, 255, 255, 0.28) {(muted ? 0 : volume) * 100}%);"
                class="cinema-vol-range w-20 cursor-pointer"
                aria-label={appStore.lang === 'en' ? 'Volume' : appStore.lang === 'zh-tw' ? '音量' : '音量'}
              />
            </div>
          </div>

          <!-- 桌面 / 横屏居中对齐内联时间读数（移动端已独立展示于进度条下方，零重叠） -->
          <div class="cinema-time hidden h-full shrink-0 items-center pl-2 font-mono leading-none font-medium text-white/90 tabular-nums sm:flex">
            <span>{fmtClock(displayCurrentSec)}</span>
            <span class="mx-1 text-white/40">/</span>
            <span class="text-white/60">{fmtClock(totalDuration)}</span>
          </div>
        </div>

        <!-- 右下角：非 1× 倍速指示 + 锁屏 + 画中画 + 全屏 -->
        <div class="flex h-full shrink-0 items-center gap-0.5 sm:gap-1">
          {#if playbackRate !== 1}
            <button
              type="button"
              onclick={() => { openMenu = 'quality'; subMenu = 'speed'; }}
              title={appStore.t('player.speedTitle')}
              class="inline-flex h-7 items-center justify-center rounded-full border border-white/15 bg-white/12 px-2.5 text-[11px] leading-none font-semibold text-white tabular-nums transition hover:bg-white/22"
            >{playbackRate}×</button>
          {/if}

          <button
            type="button"
            onclick={() => {
              isLocked = true;
              openMenu = 'none';
              controlsVisible = false;
              lockHintVisible = true;
              if (lockHintTimer) clearTimeout(lockHintTimer);
              lockHintTimer = setTimeout(() => (lockHintVisible = false), 1800);
            }}
            title={appStore.t('player.lockScreen')}
            class="cinema-icon-btn text-white/85"
          >
            <svg viewBox="0 0 24 24" class="cinema-svg" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round">
              <rect x="3" y="11" width="18" height="11" rx="2" /><path d="M7 11V7a5 5 0 0 1 9.9-1" />
            </svg>
          </button>

          {#if pipSupported}
            <button
              type="button"
              onclick={togglePip}
              title={appStore.t('player.pip')}
              class="cinema-icon-btn text-white/85"
            >
              <svg viewBox="0 0 24 24" class="cinema-svg" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round">
                <rect x="3" y="5" width="18" height="14" rx="2" /><rect x="12" y="11" width="7" height="5" rx="1" fill="currentColor" />
              </svg>
            </button>
          {/if}

          <button
            type="button"
            onclick={toggleFullscreen}
            title={appStore.lang === 'en' ? 'Fullscreen' : appStore.lang === 'zh-tw' ? '全螢幕' : '全屏'}
            class="cinema-icon-btn text-white/90"
          >
            {#if isFullscreen}
              <svg viewBox="0 0 24 24" class="cinema-svg" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">
                <path d="M8 3v3a2 2 0 0 1-2 2H3m18 0h-3a2 2 0 0 1-2-2V3m0 18v-3a2 2 0 0 1 2-2h3M3 16h3a2 2 0 0 1 2 2v3" />
              </svg>
            {:else}
              <svg viewBox="0 0 24 24" class="cinema-svg" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">
                <path d="M8 3H5a2 2 0 0 0-2 2v3m18 0V5a2 2 0 0 0-2-2h-3m0 18h3a2 2 0 0 0 2-2v-3M3 16v3a2 2 0 0 0 2 2h3" />
              </svg>
            {/if}
          </button>
        </div>
      </div>
    </footer>
  {/if}

  <!-- 暂停或自动播放被拦截时的居中原生毛玻璃播放按钮（单元素平滑入场与绽放退场，零重影闪现） -->
  <button
    type="button"
    tabindex={showCenterPlayBtn ? 0 : -1}
    aria-hidden={!showCenterPlayBtn}
    onpointerdown={(e) => e.stopPropagation()}
    onpointerup={(e) => e.stopPropagation()}
    onclick={(e) => { e.stopPropagation(); togglePlay(); }}
    class="cinema-center-btn absolute top-1/2 left-1/2 z-30 flex items-center justify-center rounded-full text-white {showCenterPlayBtn ? 'is-visible' : ''}"
    aria-label={appStore.t('player.tapToPlay')}
  >
    <svg viewBox="0 0 24 24" class="cinema-center-svg drop-shadow-[0_2px_8px_rgba(0,0,0,0.35)]" fill="currentColor">
      <path d="M8.1 6.2c0-.92 1-1.48 1.8-1.02l9.2 5.78c.76.48.76 1.6 0 2.08l-9.2 5.78c-.8.46-1.8-.1-1.8-1.02V6.2Z" />
    </svg>
  </button>

  <!-- 中央双击播放/暂停动效反馈（恢复播放时柔和弹出播放徽章，暂停时扩散波纹环呼应中央播放钮） -->
  {#if centerTapFeedback}
    {#key centerTapFeedback.seq}
      {#if centerTapFeedback.kind === 'play'}
        <div class="cinema-tap-pop pointer-events-none absolute top-1/2 left-1/2 z-35 flex items-center justify-center rounded-full text-white">
          <svg viewBox="0 0 24 24" class="cinema-center-svg drop-shadow-[0_2px_8px_rgba(0,0,0,0.4)]" fill="currentColor">
            <path d="M8.1 6.2c0-.92 1-1.48 1.8-1.02l9.2 5.78c.76.48.76 1.6 0 2.08l-9.2 5.78c-.8.46-1.8-.1-1.8-1.02V6.2Z" />
          </svg>
        </div>
      {:else}
        <div class="cinema-tap-ring pointer-events-none absolute top-1/2 left-1/2 z-29 rounded-full"></div>
      {/if}
    {/key}
  {/if}

  <!-- 暗黑影院红色加载指示器 + 缓冲速率 -->
  {#if isBufferingLoad && !loadError}
    <div class="cinema-buffering-overlay pointer-events-none absolute inset-0 z-25 flex flex-col items-center justify-center gap-2">
      <div class="cinema-spinner-box relative flex items-center justify-center">
        <ActivitySpinner class="h-full w-full text-[#E50914] drop-shadow-[0_0_6px_rgba(229,9,20,0.4)]" />
      </div>
      <div
        class="flex items-center gap-1.5 text-[11px] font-medium tracking-wide text-white/95 tabular-nums sm:text-xs"
        style="text-shadow: 0 1px 6px rgba(0, 0, 0, 0.9), 0 0 2px rgba(0, 0, 0, 0.85);"
      >
        <span>{loadPercent}%</span>
        {#if loadSpeedBps > 0}
          <span class="text-white/55">·</span>
          <span class="text-white/85">{fmtTransferSpeed(loadSpeedBps)}</span>
        {/if}
      </div>
    </div>
  {/if}

  <!-- 快进/快退与滑动时间 HUD -->
  {#if seekFeedback}
    <div
      class="cinema-glass pointer-events-none absolute top-1/2 z-35 flex h-8 -translate-y-1/2 items-center rounded-full px-3.5 text-xs font-semibold whitespace-nowrap text-white tabular-nums shadow-xl {seekFeedback.side === 'left' ? 'left-5 sm:left-10' : seekFeedback.side === 'right' ? 'right-5 sm:right-10' : 'left-1/2 -translate-x-1/2'}"
    >
      {seekFeedback.text}
    </div>
  {/if}

  <!-- 长按倍速与下滑锁定胶囊（与已锁定、已解锁态共用同一单行 rounded-full 胶囊结构与固定锚点） -->
  {#if touchBoostActive}
    <div
      data-speed-hud="boost"
      class="cinema-top-hud-anchor pointer-events-none absolute left-1/2 z-35 -translate-x-1/2"
    >
      <div class="cinema-boost-enter">
        <div
          class="cinema-boost-drag"
          style="transform: translate3d(0, {boostCapsuleOffsetY}px, 0);"
        >
          <div
            class="cinema-speed-pill cinema-speed-surface relative overflow-hidden transition-[transform,border-color,background-color,box-shadow] duration-200 {touchBoostWillLock ? 'scale-[1.03] border-[#ff4d57]/70 bg-[#1b1114]/92 shadow-[0_10px_28px_rgba(229,9,20,0.34)]' : 'scale-100 border-white/14 bg-[#141418]/90'}"
          >
            <div
              class="pointer-events-none absolute inset-0 origin-left transition-colors duration-150 {touchBoostWillLock ? 'bg-[#E50914]/82' : 'bg-[#E50914]/28'}"
              style="transform: scaleX({touchBoostWillLock ? 1 : boostLockProgress});"
            ></div>
            <span class="relative z-10 flex items-center gap-1.5 text-white">
              {#if !touchBoostWillLock && touchBoostDragY < 16}
                <span class="text-white/40 transition-opacity duration-150" style="opacity: {Math.max(0.15, 0.75 - boostLockProgress * 0.7)};">‹</span>
              {/if}
              <svg viewBox="0 0 24 24" class="h-3.5 w-3.5 shrink-0 transition-colors duration-150 {touchBoostWillLock ? 'text-white' : 'text-[#ff3b45]'}" fill="currentColor">
                <path class="cinema-ff-tri-1" d="M4 17.5L12 12L4 6.5v11z" />
                <path class="cinema-ff-tri-2" d="M12.5 17.5L20.5 12L12.5 6.5v11z" />
              </svg>
              <span class="tracking-tight tabular-nums">{fmtBoostRate(touchBoostRate)}×</span>
              {#if !touchBoostWillLock && touchBoostDragY < 16}
                <span class="text-white/40 transition-opacity duration-150" style="opacity: {Math.max(0.15, 0.75 - boostLockProgress * 0.7)};">›</span>
              {/if}
            </span>
            <span class="relative z-10 h-3 w-px {touchBoostWillLock ? 'bg-white/30' : 'bg-white/16'}"></span>
            <span class="relative z-10 flex items-center gap-1 text-[11.5px] font-medium whitespace-nowrap transition-colors duration-150 {touchBoostWillLock ? 'text-white' : 'text-white/80'}">
              {#if touchBoostWillLock}
                <svg viewBox="0 0 24 24" class="cinema-lock-icon-pop h-3 w-3 shrink-0 text-white" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round">
                  <rect x="5" y="11" width="14" height="10" rx="2" /><path d="M8 11V7a4 4 0 0 1 8 0v4" />
                </svg>
                <span>{appStore.t('player.releaseToLock')}</span>
              {:else}
                <svg viewBox="0 0 24 24" class="h-3 w-3 shrink-0 text-white/75" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round">
                  <rect x="5" y="11" width="14" height="10" rx="2" /><path d="M8 11V7a4 4 0 0 1 7.6-1.6" />
                </svg>
                <span>{appStore.t('player.slideDownToLock')}</span>
                <svg viewBox="0 0 14 14" class="cinema-down-nudge h-2.5 w-2.5 shrink-0 text-white/55" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">
                  <path d="M3.5 5.25L7 8.75L10.5 5.25" />
                </svg>
              {/if}
            </span>
          </div>
        </div>
      </div>
    </div>
  {/if}

  <!-- 已锁定倍速胶囊（锁定确认自动隐藏后随进度条显隐，点击或再次长按均可解锁） -->
  {#if speedBoostLocked && !touchBoostActive && !isLocked && playbackRate !== 1}
    <button
      type="button"
      data-speed-hud="locked"
      tabindex={showLockedSpeedPill ? 0 : -1}
      aria-hidden={!showLockedSpeedPill}
      onpointerdown={(e) => e.stopPropagation()}
      onpointerup={(e) => e.stopPropagation()}
      onclick={(e) => {
        e.stopPropagation();
        cancelLockedBoostSpeed();
      }}
      class="cinema-top-hud-anchor absolute left-1/2 z-35 -translate-x-1/2 transition-[opacity,visibility] duration-200 {showLockedSpeedPill ? 'pointer-events-auto visible opacity-100' : 'pointer-events-none invisible opacity-0'}"
    >
      <span
        class="cinema-speed-pill cinema-speed-surface relative border-[#ff4d57]/45 bg-[#141418]/90 text-white transition-colors duration-150 hover:border-[#ff4d57]/68 hover:bg-[#1b1416]/94 active:scale-95 {lockConfirmBurstSeq > 0 ? 'cinema-locked-speed-pill' : ''}"
      >
        {#if lockConfirmBurstSeq > 0}
          {#key lockConfirmBurstSeq}
            <span class="cinema-lock-ring pointer-events-none absolute inset-0 rounded-full"></span>
          {/key}
        {/if}
        <span class="flex items-center gap-1.5">
          <svg viewBox="0 0 24 24" class="h-3.5 w-3.5 shrink-0 text-[#ff3b45]" fill="currentColor">
            <path d="M4 17.5L12 12L4 6.5v11z" />
            <path d="M12.5 17.5L20.5 12L12.5 6.5v11z" />
          </svg>
          <span class="tracking-tight tabular-nums">{fmtBoostRate(playbackRate)}×</span>
        </span>
        <span class="h-3 w-px bg-white/16"></span>
        <span class="flex items-center gap-1 text-[11.5px] font-medium whitespace-nowrap text-white/90">
          <svg viewBox="0 0 24 24" class="{lockConfirmBurstSeq > 0 ? 'cinema-lock-icon-pop' : ''} h-3 w-3 shrink-0 text-[#ff4d57]" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round">
            <rect x="5" y="11" width="14" height="10" rx="2" /><path d="M8 11V7a4 4 0 0 1 8 0v4" />
          </svg>
          <span>{appStore.t('player.speedLocked')}</span>
        </span>
      </span>
    </button>
  {/if}

  <!-- 解锁恢复倍速反馈胶囊（与长按态、已锁定态同构，锁扣弹开后自动渐隐） -->
  {#if boostUnlockFeedback && !touchBoostActive && !isLocked}
    {#key boostUnlockFeedback.seq}
      <div
        data-speed-hud="unlock"
        class="cinema-top-hud-anchor pointer-events-none absolute left-1/2 z-35 -translate-x-1/2"
      >
        <div class="cinema-unlock-speed-pill cinema-speed-pill cinema-speed-surface border-white/14 bg-[#141418]/90 text-white">
          <span class="flex items-center gap-1.5">
            <svg
              viewBox="0 0 24 24"
              class="h-3.5 w-3.5 shrink-0 {boostUnlockFeedback.rate === 1 ? 'text-white/55' : 'text-[#ff3b45]'}"
              fill="currentColor"
            >
              <path d="M4 17.5L12 12L4 6.5v11z" />
              <path d="M12.5 17.5L20.5 12L12.5 6.5v11z" />
            </svg>
            <span class="tracking-tight tabular-nums">{fmtBoostRate(boostUnlockFeedback.rate)}×</span>
          </span>
          <span class="h-3 w-px bg-white/16"></span>
          <span class="flex items-center gap-1 text-[11.5px] font-medium whitespace-nowrap text-white/85">
            <svg viewBox="0 0 24 24" class="cinema-unlock-icon-pop h-3 w-3 shrink-0 text-white/85" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round">
              <rect x="5" y="11" width="14" height="10" rx="2" /><path d="M8 11V7a4 4 0 0 1 7.6-1.6" />
            </svg>
            <span>{appStore.t('player.speedUnlocked')}</span>
          </span>
        </div>
      </div>
    {/key}
  {/if}

  <!-- 断点续播恢复胶囊（左下角完整提示 + 从头播放，窄屏自适应不溢出） -->
  {#if resumeBanner && !isLocked}
    <!-- svelte-ignore a11y_click_events_have_key_events, a11y_no_static_element_interactions -->
    <div
      onpointerdown={(e) => e.stopPropagation()}
      onpointerup={(e) => e.stopPropagation()}
      onclick={(e) => e.stopPropagation()}
      class="cinema-glass absolute z-35 flex max-w-[calc(100vw-2rem)] items-center gap-2 rounded-full px-3.5 py-1.5 text-xs whitespace-nowrap text-white shadow-xl"
      style="left: calc(1rem + env(safe-area-inset-left, 0px)); bottom: {Math.max(84, footerHeight + 16)}px;"
    >
      <span class="min-w-0 truncate tabular-nums text-white/85">{appStore.t('player.resumedFrom', { time: fmtClock(resumeBanner.sec) })}</span>
      <button
        type="button"
        onclick={restartFromBeginning}
        class="shrink-0 rounded-full bg-white/15 px-2.5 py-0.5 font-medium text-white transition hover:bg-white/25"
      >{appStore.t('player.restartFromZero')}</button>
      <button
        type="button"
        onclick={() => (resumeBanner = null)}
        class="shrink-0 text-white/55 hover:text-white"
        aria-label={appStore.t('common.close')}
      >✕</button>
    </div>
  {/if}

  <!-- 剧集自动连播倒计时浮层 -->
  {#if autoNextCountdown !== null && nextMediaItem}
    <!-- svelte-ignore a11y_click_events_have_key_events, a11y_no_static_element_interactions -->
    <div
      onpointerdown={(e) => e.stopPropagation()}
      onpointerup={(e) => e.stopPropagation()}
      onclick={(e) => e.stopPropagation()}
      class="cinema-glass absolute z-35 flex max-w-[min(360px,calc(100vw-2rem))] items-center gap-2.5 rounded-2xl px-4 py-2.5 text-xs text-white shadow-xl"
      style="right: calc(1rem + env(safe-area-inset-right, 0px)); bottom: {Math.max(84, footerHeight + 16)}px;"
    >
      <span class="min-w-0 flex-1 truncate text-white/90">
        {appStore.t('player.upNextCountdown', { sec: autoNextCountdown, name: nextMediaItem.name })}
      </span>
      <button
        type="button"
        onclick={() => switchEpisode(nextMediaItem)}
        class="shrink-0 rounded-full bg-[#E50914] px-3 py-1 font-medium text-white transition hover:brightness-110"
      >{appStore.t('player.playNow')}</button>
      <button
        type="button"
        onclick={clearAutoNext}
        class="shrink-0 rounded-full bg-white/12 px-2.5 py-1 text-white/80 transition hover:bg-white/20"
      >{appStore.t('common.cancel')}</button>
    </div>
  {/if}

  <!-- 播放器快捷键速查浮层 (? / H) -->
  {#if showShortcuts}
    <!-- svelte-ignore a11y_click_events_have_key_events, a11y_no_static_element_interactions -->
    <div
      onpointerdown={(e) => e.stopPropagation()}
      onpointerup={(e) => e.stopPropagation()}
      onclick={(e) => { e.stopPropagation(); showShortcuts = false; }}
      class="absolute inset-0 z-45 flex items-center justify-center bg-black/55 p-4"
    >
      <div
        onclick={(e) => e.stopPropagation()}
        class="cinema-glass w-full max-w-md rounded-2xl p-4 text-xs text-white shadow-2xl"
      >
        <div class="mb-2.5 flex items-center justify-between border-b border-white/10 pb-2">
          <span class="text-sm font-semibold">{appStore.t('player.shortcutsTitle')}</span>
          <button
            type="button"
            onclick={() => (showShortcuts = false)}
            class="flex h-6 w-6 items-center justify-center rounded-full text-white/65 hover:bg-white/10 hover:text-white"
            aria-label={appStore.t('common.close')}
          >✕</button>
        </div>
        <div class="divide-y divide-white/[0.06]">
          <div class="flex items-center justify-between py-1.5"><span class="text-white/75">{appStore.t('player.scPlayPause')}</span><kbd class="rounded bg-white/12 px-1.5 py-0.5 font-mono text-[11px]">Space / K</kbd></div>
          <div class="flex items-center justify-between py-1.5"><span class="text-white/75">{appStore.t('player.scSeek')}</span><kbd class="rounded bg-white/12 px-1.5 py-0.5 font-mono text-[11px]">← / → · J / L · 0-9</kbd></div>
          <div class="flex items-center justify-between py-1.5"><span class="text-white/75">{appStore.t('player.scBoost')}</span><kbd class="rounded bg-white/12 px-1.5 py-0.5 font-mono text-[11px]">Hold Click / Touch</kbd></div>
          <div class="flex items-center justify-between py-1.5"><span class="text-white/75">{appStore.t('player.scSpeed')}</span><kbd class="rounded bg-white/12 px-1.5 py-0.5 font-mono text-[11px]">[ / ] · \ / Z</kbd></div>
          <div class="flex items-center justify-between py-1.5"><span class="text-white/75">{appStore.t('player.scFrame')}</span><kbd class="rounded bg-white/12 px-1.5 py-0.5 font-mono text-[11px]">, / .</kbd></div>
          <div class="flex items-center justify-between py-1.5"><span class="text-white/75">{appStore.t('player.scVolume')}</span><kbd class="rounded bg-white/12 px-1.5 py-0.5 font-mono text-[11px]">↑ / ↓ · Wheel · M</kbd></div>
          <div class="flex items-center justify-between py-1.5"><span class="text-white/75">{appStore.t('player.scScreen')}</span><kbd class="rounded bg-white/12 px-1.5 py-0.5 font-mono text-[11px]">F / P / A</kbd></div>
          <div class="flex items-center justify-between py-1.5"><span class="text-white/75">{appStore.t('player.scTools')}</span><kbd class="rounded bg-white/12 px-1.5 py-0.5 font-mono text-[11px]">C / I</kbd></div>
          {#if playlist.length > 1}
            <div class="flex items-center justify-between py-1.5"><span class="text-white/75">{appStore.t('player.scPlaylist')}</span><kbd class="rounded bg-white/12 px-1.5 py-0.5 font-mono text-[11px]">Shift+P / Shift+N</kbd></div>
          {/if}
        </div>
      </div>
    </div>
  {/if}

  <!-- 轻量 Toast 提示（严格单行不折行，与倍速 HUD 共享同一顶中固定锚点） -->
  {#if toastNotice}
    <div
      class="cinema-glass cinema-top-hud-anchor pointer-events-none absolute left-1/2 z-35 flex h-9 max-w-[calc(100vw-2rem)] -translate-x-1/2 items-center rounded-full px-4 text-xs leading-none font-medium whitespace-nowrap text-white shadow-[0_10px_28px_rgba(0,0,0,0.52)]"
    >
      <span class="truncate">{toastNotice}</span>
    </div>
  {/if}

  <!-- 悬浮播放信息卡片（从设置「播放信息」中可一键固定/关闭） -->
  {#if showStats}
    <!-- svelte-ignore a11y_click_events_have_key_events, a11y_no_static_element_interactions -->
    <div
      onpointerdown={(e) => e.stopPropagation()}
      onpointerup={(e) => e.stopPropagation()}
      onclick={(e) => e.stopPropagation()}
      class="cinema-glass absolute z-35 w-[min(300px,calc(100vw-1.75rem))] rounded-xl p-3 text-[11.5px] text-white shadow-lg"
      style="left: calc(0.875rem + env(safe-area-inset-left, 0px)); top: calc(max(0.75rem, env(safe-area-inset-top)) + 3.25rem);"
    >
      <div class="mb-2 flex items-center justify-between border-b border-white/10 pb-2">
        <span class="text-[13px] font-semibold tracking-tight text-white">{appStore.t('player.playbackInfo')}</span>
        <button
          type="button"
          onclick={() => (showStats = false)}
          class="flex h-6 w-6 items-center justify-center rounded-full text-white/65 transition hover:bg-white/10 hover:text-white"
          aria-label={appStore.t('common.close')}
        >✕</button>
      </div>
      <div class="divide-y divide-white/[0.06]">
        <div class="flex items-center justify-between gap-3 py-1.5">
          <span class="shrink-0 text-white/70">{appStore.t('player.infoTranscode')}</span>
          <span class="rounded-md border px-2 py-0.5 text-[11px] font-medium {statsDecodeInfo.badgeClass}">{statsDecodeInfo.modeText}</span>
        </div>
        <div class="flex items-start justify-between gap-3 py-1.5">
          <span class="shrink-0 text-white/70">{appStore.t('player.statsDecode')}</span>
          <span class="text-right font-medium text-white/95">{statsDecodeInfo.decodeText}</span>
        </div>
        <div class="flex items-center justify-between gap-3 py-1.5">
          <span class="shrink-0 text-white/70">{appStore.t('player.infoResolution')}</span>
          <span class="font-medium text-white tabular-nums">{playbackResolutionText}</span>
        </div>
        <div class="flex items-center justify-between gap-3 py-1.5">
          <span class="shrink-0 text-white/70">{appStore.t('player.infoFormat')}</span>
          <span class="truncate text-right font-medium text-white">{playbackFormatText}</span>
        </div>
        <div class="flex items-center justify-between gap-3 py-1.5">
          <span class="shrink-0 text-white/70">{appStore.t('player.infoBitrate')}</span>
          <span class="font-medium text-white tabular-nums">{fmtBitrate(liveBitrateBps || probedBitrateBps)}{loadSpeedBps > 0 ? ` · ${fmtTransferSpeed(loadSpeedBps)}` : ''}</span>
        </div>
        <div class="flex items-center justify-between gap-3 py-1.5">
          <span class="shrink-0 text-white/70">{appStore.t('player.infoFps')} / {appStore.t('player.infoPlaybackSpeed')}</span>
          <span class="font-medium text-white tabular-nums">{liveFps ? `${liveFps} fps` : probedFps ? `${probedFps} fps` : '—'} · {playbackRate === 1 ? '1.0×' : `${playbackRate}×`}</span>
        </div>
        <div class="flex items-center justify-between gap-3 py-1.5">
          <span class="shrink-0 text-white/70">{appStore.t('player.statsFrames')}</span>
          <span class="font-medium text-white tabular-nums">{totalFrames} / <span class={droppedFrames > 0 ? 'text-amber-300' : 'text-emerald-300'}>{droppedFrames}</span></span>
        </div>
        <div class="flex items-center justify-between gap-3 py-1.5">
          <span class="shrink-0 text-white/70">{appStore.t('player.statsBuffer')}</span>
          <span class="font-medium text-white tabular-nums">{bufferAheadSec.toFixed(1)} s</span>
        </div>
      </div>
    </div>
  {/if}

  <!-- 加载错误兜底画面 -->
  {#if loadError}
    <div class="absolute inset-0 z-40 flex flex-col items-center justify-center gap-3 bg-[#0F0F10]/92 p-6 text-center">
      <div class="text-base font-semibold text-red-400">{appStore.t('player.loadFailed')}</div>
      <div class="max-w-md text-xs text-white/65">{loadError}</div>
      <div class="flex gap-2.5 pt-1 text-xs">
        <button type="button" onclick={() => void initPlayback(0)} class="rounded-full bg-[#E50914] px-5 py-2 font-medium text-white transition hover:brightness-110">{appStore.t('player.retry')}</button>
        <button type="button" onclick={handleClose} class="rounded-full bg-white/12 px-5 py-2 font-medium text-white transition hover:bg-white/20">{appStore.t('player.back')}</button>
      </div>
    </div>
  {/if}

</div>

<style>
  /* 自适应按键与图标尺寸系统（顶栏与底栏严格等高对齐，PC/平板/手机竖横屏全场景平滑缩放） */
  .cinema-root {
    isolation: isolate;
    --cinema-btn: clamp(36px, 4vmin, 40px);
    --cinema-svg: clamp(18px, 2.05vmin, 21px);
    --cinema-play-svg: clamp(20px, 2.4vmin, 24px);
    --cinema-pill-h: var(--cinema-btn);
    --cinema-pill-svg: clamp(15px, 1.8vmin, 17px);
    --cinema-title-size: clamp(13px, 1.65vmin, 16px);
    --cinema-time-size: clamp(11.5px, 1.3vmin, 13px);
    --cinema-bar-hit: 20px;
    --cinema-center-btn: clamp(54px, 7vmin, 66px);
    --cinema-center-svg: clamp(20px, 2.6vmin, 25px);
    --cinema-spinner: clamp(28px, 3.6vmin, 34px);
  }

  /* 窄屏手机竖屏：保持舒适触摸热区同时防止底栏拥挤 */
  @media (max-width: 639px) {
    .cinema-root {
      --cinema-btn: 36px;
      --cinema-svg: 19px;
      --cinema-play-svg: 21px;
      --cinema-pill-h: 36px;
      --cinema-pill-svg: 17px;
      --cinema-title-size: 14px;
      --cinema-time-size: 11.5px;
      --cinema-bar-hit: 26px;
      --cinema-center-btn: 54px;
      --cinema-center-svg: 20px;
      --cinema-spinner: 28px;
    }
  }

  /* 手机横屏短视口：紧凑控制栏，最大化画面可视区域 */
  @media (max-height: 500px) and (pointer: coarse) {
    .cinema-root {
      --cinema-btn: 34px;
      --cinema-svg: 18px;
      --cinema-play-svg: 20px;
      --cinema-pill-h: 34px;
      --cinema-pill-svg: 15px;
      --cinema-title-size: 13px;
      --cinema-time-size: 11px;
      --cinema-bar-hit: 24px;
      --cinema-center-btn: 48px;
      --cinema-center-svg: 19px;
      --cinema-spinner: 26px;
    }
  }

  /* 大屏 PC / 2K / 4K：按键与图标随影院视口优雅放大 */
  @media (min-width: 1440px) and (min-height: 820px) {
    .cinema-root {
      --cinema-btn: 42px;
      --cinema-svg: 22px;
      --cinema-play-svg: 25px;
      --cinema-pill-h: 42px;
      --cinema-pill-svg: 18px;
      --cinema-title-size: 17px;
      --cinema-time-size: 13px;
      --cinema-center-btn: 68px;
      --cinema-center-svg: 26px;
      --cinema-spinner: 36px;
    }
  }

  .cinema-controls-row {
    height: var(--cinema-btn);
  }
  .cinema-safe-header {
    padding-top: max(0.75rem, env(safe-area-inset-top));
    padding-left: max(0.75rem, env(safe-area-inset-left));
    padding-right: max(0.75rem, env(safe-area-inset-right));
  }
  .cinema-safe-footer {
    padding-bottom: max(0.75rem, env(safe-area-inset-bottom));
    padding-left: max(0.75rem, env(safe-area-inset-left));
    padding-right: max(0.75rem, env(safe-area-inset-right));
  }
  .cinema-menu-panel {
    top: max(3.4rem, calc(env(safe-area-inset-top) + 2.75rem));
  }
  /* 顶部倍速 HUD（长按倍速 / 固定倍速 / 再长按解除）与顶部轻量提示统一固定锚点：
     始终锚定在顶栏安全区下方固定像素，绝不随控制栏或进度条显隐上下跳动 */
  .cinema-top-hud-anchor {
    top: calc(max(0.75rem, env(safe-area-inset-top)) + var(--cinema-btn) + 0.5rem);
  }
  @media (min-width: 640px) {
    .cinema-safe-header {
      padding-top: max(1.25rem, env(safe-area-inset-top));
      padding-left: max(1.5rem, env(safe-area-inset-left));
      padding-right: max(1.5rem, env(safe-area-inset-right));
    }
    .cinema-safe-footer {
      padding-bottom: max(1rem, env(safe-area-inset-bottom));
      padding-left: max(1.5rem, env(safe-area-inset-left));
      padding-right: max(1.5rem, env(safe-area-inset-right));
    }
    .cinema-menu-panel {
      top: max(3.75rem, calc(env(safe-area-inset-top) + 3.25rem));
    }
    .cinema-top-hud-anchor {
      top: calc(max(1.25rem, env(safe-area-inset-top)) + var(--cinema-btn) + 0.5rem);
    }
  }

  .cinema-sub-line {
    paint-order: stroke fill;
    -webkit-text-stroke: 0.75px rgba(0, 0, 0, 0.88);
    text-shadow:
      0 1px 2px rgba(0, 0, 0, 0.96),
      0 0 6px rgba(0, 0, 0, 0.82),
      0 2px 10px rgba(0, 0, 0, 0.72);
  }

  .cinema-icon-btn {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    width: var(--cinema-btn);
    height: var(--cinema-btn);
    border-radius: 9999px;
    transition: background-color 150ms ease, color 150ms ease, transform 120ms ease;
    -webkit-tap-highlight-color: transparent;
  }
  .cinema-icon-btn:active {
    transform: scale(0.92);
    background-color: rgba(255, 255, 255, 0.14);
  }
  @media (hover: hover) {
    .cinema-icon-btn:hover {
      background-color: rgba(255, 255, 255, 0.12);
      color: #ffffff;
    }
  }

  .cinema-svg {
    width: var(--cinema-svg);
    height: var(--cinema-svg);
  }
  .cinema-play-svg {
    width: var(--cinema-play-svg);
    height: var(--cinema-play-svg);
  }
  .cinema-title {
    font-size: var(--cinema-title-size);
    line-height: 1.3;
  }
  .cinema-time {
    font-size: var(--cinema-time-size);
  }
  .cinema-bar-hit {
    height: var(--cinema-bar-hit);
  }
  .cinema-center-btn {
    width: var(--cinema-center-btn);
    height: var(--cinema-center-btn);
    background: radial-gradient(circle at 35% 30%, rgba(34, 34, 40, 0.58), rgba(14, 14, 18, 0.72));
    border: 1px solid rgba(255, 255, 255, 0.16);
    -webkit-backdrop-filter: none;
    backdrop-filter: none;
    box-shadow:
      0 12px 32px rgba(0, 0, 0, 0.48),
      0 0 0 1px rgba(0, 0, 0, 0.24),
      inset 0 1px 0 rgba(255, 255, 255, 0.22),
      inset 0 -1px 0 rgba(0, 0, 0, 0.35);
    visibility: hidden;
    opacity: 0;
    transform: translate(-50%, -50%) scale(1.16);
    pointer-events: none;
    transition:
      opacity 180ms cubic-bezier(0.22, 1, 0.36, 1),
      transform 220ms cubic-bezier(0.22, 1, 0.36, 1),
      visibility 0ms linear 180ms;
    -webkit-tap-highlight-color: transparent;
  }
  .cinema-center-btn.is-visible {
    visibility: visible;
    opacity: 1;
    transform: translate(-50%, -50%) scale(1);
    pointer-events: auto;
    -webkit-backdrop-filter: blur(24px) saturate(180%);
    backdrop-filter: blur(24px) saturate(180%);
    transition:
      opacity 180ms cubic-bezier(0.22, 1, 0.36, 1),
      transform 220ms cubic-bezier(0.22, 1, 0.36, 1),
      visibility 0ms;
    animation: cinema-center-in 240ms cubic-bezier(0.22, 1, 0.36, 1);
  }
  @keyframes cinema-center-in {
    from {
      opacity: 0;
      transform: translate(-50%, -50%) scale(0.82);
    }
    to {
      opacity: 1;
      transform: translate(-50%, -50%) scale(1);
    }
  }
  @media (hover: hover) {
    .cinema-center-btn.is-visible:hover {
      background: radial-gradient(circle at 35% 30%, rgba(44, 44, 52, 0.68), rgba(18, 18, 24, 0.8));
      border-color: rgba(255, 255, 255, 0.28);
      transform: translate(-50%, -50%) scale(1.06);
    }
  }
  .cinema-center-btn.is-visible:active {
    transform: translate(-50%, -50%) scale(0.92);
  }

  .cinema-center-svg {
    width: var(--cinema-center-svg);
    height: var(--cinema-center-svg);
  }
  .cinema-spinner-box {
    width: var(--cinema-spinner);
    height: var(--cinema-spinner);
  }
  .cinema-android-in {
    animation: cinema-fade-in 180ms ease-out both;
  }
  .cinema-buffering-overlay {
    animation: cinema-fade-in 180ms ease-out both;
  }
  @keyframes cinema-fade-in {
    from {
      opacity: 0;
    }
    to {
      opacity: 1;
    }
  }

  /* 长按倍速与下滑锁定统一胶囊动效系统 */
  .cinema-speed-surface {
    -webkit-backdrop-filter: blur(22px);
    backdrop-filter: blur(22px);
  }
  .cinema-speed-pill {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    gap: 0.5rem;
    height: 2.25rem;
    padding: 0 0.875rem;
    border-radius: 9999px;
    border-width: 1px;
    border-style: solid;
    font-size: 12px;
    line-height: 1;
    font-weight: 600;
    white-space: nowrap;
    box-shadow:
      0 10px 28px rgba(0, 0, 0, 0.52),
      inset 0 1px 0 rgba(255, 255, 255, 0.08);
  }
  .cinema-boost-enter {
    animation: cinema-boost-enter 200ms cubic-bezier(0.22, 1, 0.36, 1);
  }
  @keyframes cinema-boost-enter {
    from {
      opacity: 0;
      transform: translateY(-6px) scale(0.92);
    }
    to {
      opacity: 1;
      transform: translateY(0) scale(1);
    }
  }
  .cinema-boost-drag {
    will-change: transform;
  }
  .cinema-ff-tri-1 {
    animation: cinema-ff-wave 960ms ease-in-out infinite;
  }
  .cinema-ff-tri-2 {
    animation: cinema-ff-wave 960ms ease-in-out 180ms infinite;
  }
  @keyframes cinema-ff-wave {
    0%, 100% {
      opacity: 0.4;
    }
    45% {
      opacity: 1;
    }
  }
  .cinema-down-nudge {
    animation: cinema-down-nudge 1.4s ease-in-out infinite;
  }
  @keyframes cinema-down-nudge {
    0%, 100% {
      opacity: 0.45;
      transform: translateY(-1px);
    }
    50% {
      opacity: 0.9;
      transform: translateY(1.5px);
    }
  }
  .cinema-lock-icon-pop {
    animation: cinema-lock-icon-pop 260ms cubic-bezier(0.34, 1.56, 0.64, 1);
  }
  @keyframes cinema-lock-icon-pop {
    0% {
      transform: scale(0.72) rotate(-10deg);
    }
    60% {
      transform: scale(1.16) rotate(3deg);
    }
    100% {
      transform: scale(1) rotate(0deg);
    }
  }
  .cinema-locked-speed-pill {
    animation: cinema-lock-settle 280ms cubic-bezier(0.22, 1, 0.36, 1) both;
  }
  @keyframes cinema-lock-settle {
    from {
      opacity: 0.85;
      transform: translateY(12px) scale(1.03);
    }
    to {
      opacity: 1;
      transform: translateY(0) scale(1);
    }
  }
  .cinema-lock-ring {
    border: 1.5px solid rgba(255, 77, 87, 0.68);
    animation: cinema-lock-ring 520ms cubic-bezier(0.16, 1, 0.3, 1) forwards;
  }
  @keyframes cinema-lock-ring {
    0% {
      opacity: 0.85;
      transform: scale(0.96);
    }
    100% {
      opacity: 0;
      transform: scale(1.16, 1.38);
    }
  }
  .cinema-unlock-speed-pill {
    animation: cinema-unlock-lifecycle 1050ms cubic-bezier(0.22, 1, 0.36, 1) forwards;
  }
  @keyframes cinema-unlock-lifecycle {
    0% {
      opacity: 0.92;
      transform: scale(0.96);
    }
    14% {
      opacity: 1;
      transform: scale(1.02);
    }
    24% {
      opacity: 1;
      transform: scale(1);
    }
    76% {
      opacity: 1;
      transform: scale(1);
    }
    100% {
      opacity: 0;
      transform: translateY(-3px) scale(0.96);
    }
  }
  .cinema-unlock-icon-pop {
    animation: cinema-unlock-icon-pop 300ms cubic-bezier(0.34, 1.56, 0.64, 1);
  }
  @keyframes cinema-unlock-icon-pop {
    0% {
      transform: scale(0.76) rotate(12deg);
    }
    55% {
      transform: scale(1.18) rotate(-8deg);
    }
    100% {
      transform: scale(1) rotate(0deg);
    }
  }

  /* 中央双击播放/暂停瞬态回弹动效 */
  .cinema-tap-pop {
    width: var(--cinema-center-btn);
    height: var(--cinema-center-btn);
    background: radial-gradient(circle at 35% 30%, rgba(34, 34, 40, 0.52), rgba(14, 14, 18, 0.66));
    border: 1px solid rgba(255, 255, 255, 0.18);
    -webkit-backdrop-filter: blur(18px);
    backdrop-filter: blur(18px);
    animation: cinema-tap-pop 460ms cubic-bezier(0.22, 1, 0.36, 1) forwards;
  }
  @keyframes cinema-tap-pop {
    0% {
      opacity: 0;
      transform: translate(-50%, -50%) scale(0.76);
    }
    28% {
      opacity: 0.96;
      transform: translate(-50%, -50%) scale(1.02);
    }
    100% {
      opacity: 0;
      transform: translate(-50%, -50%) scale(1.22);
    }
  }
  .cinema-tap-ring {
    width: var(--cinema-center-btn);
    height: var(--cinema-center-btn);
    border: 2px solid rgba(255, 255, 255, 0.45);
    animation: cinema-tap-ring 420ms cubic-bezier(0.16, 1, 0.3, 1) forwards;
  }
  @keyframes cinema-tap-ring {
    0% {
      opacity: 0.72;
      transform: translate(-50%, -50%) scale(0.9);
    }
    100% {
      opacity: 0;
      transform: translate(-50%, -50%) scale(1.44);
    }
  }

  .cinema-pill-btn {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    gap: 0.375rem;
    height: var(--cinema-pill-h);
    width: var(--cinema-pill-h);
    padding: 0;
    border-radius: 9999px;
    border: 1px solid rgba(255, 255, 255, 0.14);
    background: rgba(15, 15, 16, 0.42);
    color: rgba(255, 255, 255, 0.92);
    font-size: 12px;
    font-weight: 500;
    -webkit-backdrop-filter: blur(12px);
    backdrop-filter: blur(12px);
    transition: background-color 150ms ease, border-color 150ms ease, transform 120ms ease;
    -webkit-tap-highlight-color: transparent;
  }
  @media (min-width: 640px) {
    .cinema-pill-btn {
      width: auto;
      padding: 0 0.85rem;
    }
  }
  .cinema-pill-btn:active {
    transform: scale(0.95);
  }
  @media (hover: hover) {
    .cinema-pill-btn:hover {
      border-color: rgba(255, 255, 255, 0.28);
      background: rgba(255, 255, 255, 0.14);
      color: #ffffff;
    }
  }
  .cinema-pill-active {
    border-color: rgba(255, 255, 255, 0.38);
    background: rgba(255, 255, 255, 0.2);
    color: #ffffff;
  }
  .cinema-pill-svg {
    width: var(--cinema-pill-svg);
    height: var(--cinema-pill-svg);
  }

  .cinema-glass {
    background: rgba(18, 18, 22, 0.88);
    border: 1px solid rgba(255, 255, 255, 0.12);
    -webkit-backdrop-filter: blur(22px);
    backdrop-filter: blur(22px);
  }
  .cinema-root[data-android="true"] .cinema-glass,
  .cinema-root[data-android="true"] .cinema-speed-surface,
  .cinema-root[data-android="true"] .cinema-pill-btn,
  .cinema-root[data-android="true"] .cinema-center-btn,
  .cinema-root[data-android="true"] .cinema-center-btn.is-visible,
  .cinema-root[data-android="true"] .cinema-tap-pop {
    -webkit-backdrop-filter: none !important;
    backdrop-filter: none !important;
  }
  .cinema-root[data-android="true"] .cinema-glass,
  .cinema-root[data-android="true"] .cinema-speed-surface {
    background: rgba(18, 18, 23, 0.92);
  }
  .cinema-root[data-android="true"] .cinema-pill-btn {
    background: rgba(18, 18, 22, 0.76);
  }
  .cinema-root[data-android="true"] .cinema-center-btn.is-visible,
  .cinema-root[data-android="true"] .cinema-tap-pop {
    background: radial-gradient(circle at 35% 30%, rgba(36, 36, 44, 0.88), rgba(14, 14, 18, 0.94));
  }
  .cinema-scroll {
    scrollbar-width: thin;
    scrollbar-color: rgba(255, 255, 255, 0.22) transparent;
  }
  .cinema-scroll::-webkit-scrollbar {
    width: 5px;
    height: 5px;
  }
  .cinema-scroll::-webkit-scrollbar-track {
    background: transparent;
  }
  .cinema-scroll::-webkit-scrollbar-thumb {
    background: rgba(255, 255, 255, 0.22);
    border-radius: 9999px;
  }
  .cinema-top-grad {
    background: linear-gradient(180deg, rgba(15, 15, 16, 0.88) 0%, rgba(15, 15, 16, 0.4) 55%, transparent 100%);
  }
  .cinema-bottom-grad {
    background: linear-gradient(0deg, rgba(15, 15, 16, 0.92) 0%, rgba(15, 15, 16, 0.45) 55%, transparent 100%);
  }
  .cinema-vol-range {
    -webkit-appearance: none;
    appearance: none;
    display: block;
    margin: 0;
    height: 4px;
    border-radius: 9999px;
    outline: none;
  }
  .cinema-vol-range::-webkit-slider-runnable-track {
    height: 4px;
    border-radius: 9999px;
    background: transparent;
  }
  .cinema-vol-range::-webkit-slider-thumb {
    -webkit-appearance: none;
    appearance: none;
    width: 12px;
    height: 12px;
    margin-top: -4px;
    border-radius: 9999px;
    background: #ffffff;
    box-shadow: 0 1px 4px rgba(0, 0, 0, 0.45);
    transition: transform 120ms ease;
  }
  .cinema-vol-range::-webkit-slider-thumb:hover {
    transform: scale(1.15);
  }
  .cinema-vol-range::-moz-range-track {
    height: 4px;
    border-radius: 9999px;
    background: transparent;
  }
  .cinema-vol-range::-moz-range-thumb {
    width: 12px;
    height: 12px;
    border: none;
    border-radius: 9999px;
    background: #ffffff;
    box-shadow: 0 1px 4px rgba(0, 0, 0, 0.45);
  }
  @media (prefers-reduced-motion: reduce) {
    .cinema-vol-range::-webkit-slider-thumb,
    [class*="cinema-"] {
      animation-duration: 0.01ms !important;
      animation-iteration-count: 1 !important;
      transition-duration: 0.01ms !important;
    }
  }
</style>
