export interface CloseWatcherInstance {
  onclose: ((ev: Event) => void) | null;
  destroy(): void;
}
type CloseWatcherConstructor = new () => CloseWatcherInstance;

interface PlatformEnvSnapshot {
  userAgent: string;
  uaDataPlatform: string;
  maxTouchPoints: number;
  coarsePointer: boolean;
  anyCoarsePointer: boolean;
  hasCloseWatcher: boolean;
}

const NON_MOBILE_UNDERLAY_OS_RE = /Windows NT|Macintosh|CrOS|iPhone|iPad|iPod/i;
const EXPLICIT_ANDROID_OR_HARMONY_RE = /Android|HarmonyOS|OpenHarmony|ArkWeb/i;
const HARMONY_PC_RE = /\bPC;\s*OpenHarmony/i;

export function getCloseWatcherCtor(): CloseWatcherConstructor | null {
  if (typeof window === 'undefined') return null;
  const ctor = (window as unknown as { CloseWatcher?: unknown }).CloseWatcher;
  return typeof ctor === 'function' ? (ctor as CloseWatcherConstructor) : null;
}

let cachedStaticEnv: {
  userAgent: string;
  uaDataPlatform: string;
  maxTouchPoints: number;
  hasCloseWatcher: boolean;
  coarseQuery: MediaQueryList | null;
  anyCoarseQuery: MediaQueryList | null;
} | null = null;

function readPlatformEnv(): PlatformEnvSnapshot {
  if (typeof window === 'undefined') {
    return {
      userAgent: '',
      uaDataPlatform: '',
      maxTouchPoints: 0,
      coarsePointer: false,
      anyCoarsePointer: false,
      hasCloseWatcher: false,
    };
  }
  if (!cachedStaticEnv) {
    const nav = typeof navigator !== 'undefined'
      ? (navigator as Navigator & { userAgentData?: { platform?: string } })
      : undefined;
    const mm = typeof window.matchMedia === 'function' ? window.matchMedia.bind(window) : null;
    cachedStaticEnv = {
      userAgent: nav?.userAgent || '',
      uaDataPlatform: nav?.userAgentData?.platform || '',
      maxTouchPoints: typeof nav?.maxTouchPoints === 'number' ? nav.maxTouchPoints : 0,
      hasCloseWatcher: getCloseWatcherCtor() !== null,
      coarseQuery: mm?.('(pointer: coarse)') ?? null,
      anyCoarseQuery: mm?.('(any-pointer: coarse)') ?? null,
    };
  }
  return {
    userAgent: cachedStaticEnv.userAgent,
    uaDataPlatform: cachedStaticEnv.uaDataPlatform,
    maxTouchPoints: cachedStaticEnv.maxTouchPoints,
    coarsePointer: Boolean(cachedStaticEnv.coarseQuery?.matches),
    anyCoarsePointer: Boolean(cachedStaticEnv.anyCoarseQuery?.matches),
    hasCloseWatcher: cachedStaticEnv.hasCloseWatcher,
  };
}

export function isIosTouchEnv(env: PlatformEnvSnapshot = readPlatformEnv()): boolean {
  const ua = env.userAgent;
  return /iPhone|iPad|iPod/i.test(ua) || (/Macintosh/i.test(ua) && env.maxTouchPoints > 1);
}

export function isTouchMobileEnv(env: PlatformEnvSnapshot = readPlatformEnv()): boolean {
  const ua = env.userAgent;
  if (env.coarsePointer || isIosTouchEnv(env)) return true;
  if (HARMONY_PC_RE.test(ua)) return false;
  return (
    /Android|iPhone|iPad|iPod|Mobile|HarmonyOS|OpenHarmony|ArkWeb/i.test(ua) ||
    EXPLICIT_ANDROID_OR_HARMONY_RE.test(env.uaDataPlatform)
  );
}

export function isAndroidCloseWatcherEnv(env: PlatformEnvSnapshot = readPlatformEnv()): boolean {
  if (!env.hasCloseWatcher) return false;
  const ua = env.userAgent;
  if (isIosTouchEnv(env) || NON_MOBILE_UNDERLAY_OS_RE.test(ua)) return false;
  if (HARMONY_PC_RE.test(ua) && !env.coarsePointer) return false;
  if (
    EXPLICIT_ANDROID_OR_HARMONY_RE.test(ua) ||
    EXPLICIT_ANDROID_OR_HARMONY_RE.test(env.uaDataPlatform)
  ) {
    return true;
  }
  return /Linux/i.test(ua) && env.coarsePointer && env.maxTouchPoints > 0;
}

export function usesMobileUnderlayCompositorEnv(
  env: PlatformEnvSnapshot = readPlatformEnv(),
): boolean {
  const ua = env.userAgent;
  if (isIosTouchEnv(env) || NON_MOBILE_UNDERLAY_OS_RE.test(ua)) return false;
  if (
    EXPLICIT_ANDROID_OR_HARMONY_RE.test(ua) ||
    EXPLICIT_ANDROID_OR_HARMONY_RE.test(env.uaDataPlatform)
  ) {
    return true;
  }
  return /Linux/i.test(ua) && env.maxTouchPoints > 0 && (env.coarsePointer || env.anyCoarsePointer);
}

export function isIosTouchDevice(): boolean {
  return isIosTouchEnv();
}

export function isMobileDevice(): boolean {
  return isTouchMobileEnv();
}

export function isAndroidCloseWatcherSupported(): boolean {
  return isAndroidCloseWatcherEnv();
}

export function usesMobileUnderlayCompositor(): boolean {
  return usesMobileUnderlayCompositorEnv();
}
