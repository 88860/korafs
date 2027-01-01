/**
 * 全终端全浏览器通用剪贴板复制（支持 HTTP 非安全上下文、iOS Safari、Android 原生/国产自带浏览器、Windows 与 Linux）
 */
function execCommandFallbackCopy(text: string): boolean {
  if (typeof document === 'undefined' || !text) return false;
  const ta = document.createElement('textarea');
  ta.value = text;
  ta.setAttribute('readonly', '');
  // 16px 防止 iOS Safari 聚焦自动放大视口；fixed + 透明避免页面滚动闪烁
  ta.style.position = 'fixed';
  ta.style.top = '0';
  ta.style.left = '0';
  ta.style.width = '2em';
  ta.style.height = '2em';
  ta.style.padding = '0';
  ta.style.border = 'none';
  ta.style.outline = 'none';
  ta.style.boxShadow = 'none';
  ta.style.background = 'transparent';
  ta.style.fontSize = '16px';
  ta.style.opacity = '0';
  ta.style.pointerEvents = 'none';
  ta.style.zIndex = '-1';

  const activeEl = document.activeElement as HTMLElement | null;
  document.body.appendChild(ta);

  let ok = false;
  try {
    ta.focus({ preventScroll: true });
    ta.select();
    ta.setSelectionRange(0, ta.value.length);
    ok = document.execCommand('copy');
  } catch {
    ok = false;
  } finally {
    document.body.removeChild(ta);
    if (activeEl && typeof activeEl.focus === 'function') {
      try {
        activeEl.focus({ preventScroll: true });
      } catch {}
    }
  }
  return ok;
}

export async function copyText(text: string): Promise<boolean> {
  if (!text) return false;
  // 非 HTTPS 环境直接走同步用户手势 textarea 复制，绝不因异步 Promise 丢失移动端手势激活态
  if (typeof window !== 'undefined' && (!window.isSecureContext || !navigator.clipboard?.writeText)) {
    return execCommandFallbackCopy(text);
  }
  try {
    await navigator.clipboard.writeText(text);
    return true;
  } catch {
    return execCommandFallbackCopy(text);
  }
}
