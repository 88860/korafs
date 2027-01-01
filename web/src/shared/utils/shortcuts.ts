let cachedIsMac: boolean | null = null;

export function isMacPlatform(): boolean {
  if (cachedIsMac !== null) return cachedIsMac;
  if (typeof navigator === 'undefined') return false;
  const uaDataPlatform = (navigator as Navigator & { userAgentData?: { platform?: string } }).userAgentData?.platform || '';
  const platform = uaDataPlatform || navigator.platform || navigator.userAgent || '';
  cachedIsMac = /mac|iphone|ipad|ipod|darwin/i.test(platform);
  return cachedIsMac;
}

export function isEditableTarget(target: EventTarget | null): boolean {
  const el = target as HTMLElement | null;
  if (!el) return false;
  const tag = el.tagName;
  if (tag === 'INPUT' || tag === 'TEXTAREA' || tag === 'SELECT') return true;
  if (el.isContentEditable) return true;
  return Boolean(el.closest?.('[contenteditable="true"], [contenteditable=""]'));
}

export function hasPrimaryMod(e: KeyboardEvent): boolean {
  return (e.metaKey || e.ctrlKey) && !e.altKey;
}

export function formatShortcut(
  action:
    | 'copy'
    | 'cut'
    | 'paste'
    | 'selectAll'
    | 'search'
    | 'rename'
    | 'delete'
    | 'properties'
    | 'newFolder'
    | 'toggleHidden'
    | 'open'
    | 'parent'
    | 'save'
    | 'quickLook',
  mac = isMacPlatform(),
): string {
  switch (action) {
    case 'copy':
      return mac ? '⌘C' : 'Ctrl+C';
    case 'cut':
      return mac ? '⌘X' : 'Ctrl+X';
    case 'paste':
      return mac ? '⌘V' : 'Ctrl+V';
    case 'selectAll':
      return mac ? '⌘A' : 'Ctrl+A';
    case 'search':
      return mac ? '⌘K' : 'Ctrl+K';
    case 'rename':
      return mac ? '⏎ / F2' : 'F2';
    case 'delete':
      return mac ? '⌘⌫' : 'Del';
    case 'properties':
      return mac ? '⌘I' : 'Ctrl+I';
    case 'newFolder':
      return mac ? '⇧⌘N' : 'Ctrl+Shift+N';
    case 'toggleHidden':
      return mac ? '⇧⌘.' : 'Ctrl+Shift+.';
    case 'open':
      return mac ? '⌘O' : 'Enter';
    case 'parent':
      return mac ? '⌘↑' : 'Backspace';
    case 'save':
      return mac ? '⌘S' : 'Ctrl+S';
    case 'quickLook':
      return 'Space';
  }
}
