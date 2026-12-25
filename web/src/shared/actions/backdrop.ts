export function backdropClose(node: HTMLElement, onClose: () => void) {
  let callback = onClose;
  let downOnBackdrop = false;
  let upOnBackdrop = false;

  const onPointerDown = (e: PointerEvent) => {
    downOnBackdrop = e.target === node;
    upOnBackdrop = false;
  };

  const onPointerUp = (e: PointerEvent) => {
    upOnBackdrop = downOnBackdrop && e.target === node;
  };

  const onClick = (e: MouseEvent) => {
    if (downOnBackdrop && upOnBackdrop && e.target === node) {
      callback();
    }
    downOnBackdrop = false;
    upOnBackdrop = false;
  };

  node.addEventListener('pointerdown', onPointerDown);
  node.addEventListener('pointerup', onPointerUp);
  node.addEventListener('click', onClick);

  return {
    update(next: () => void) {
      callback = next;
    },
    destroy() {
      node.removeEventListener('pointerdown', onPointerDown);
      node.removeEventListener('pointerup', onPointerUp);
      node.removeEventListener('click', onClick);
    },
  };
}
