/**
 * 将浮层/弹窗节点挂载到 document.body，避免祖先元素的 transform/filter/backdrop-filter
 * 创建新的 containing block 导致移动端 position: fixed 弹窗偏移到页面顶部。
 */
export function portal(node: HTMLElement, target: HTMLElement = document.body) {
  let host = target;
  if (typeof document !== 'undefined' && host && node.parentNode !== host) {
    host.appendChild(node);
  }
  return {
    update(newTarget?: HTMLElement) {
      const next = newTarget || document.body;
      if (next !== host && next) {
        host = next;
        host.appendChild(node);
      }
    },
    destroy() {
      if (node.parentNode) {
        node.parentNode.removeChild(node);
      }
    },
  };
}
