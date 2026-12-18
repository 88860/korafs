export interface DndScrollOptions {
  /** 触发边缘自动滚屏的顶部/底部热区高度（px） */
  edgeSize?: number;
  /** 60fps 基准下的单帧最大滚屏像素（自动按刷新率归一） */
  maxSpeed?: number;
  /** 每次自动滚屏后触发的回调（例如刷新框选矩形命中） */
  onScrollTick?: () => void;
}

export interface DndAutoScroller {
  updatePointer: (clientX: number, clientY: number) => void;
  stop: () => void;
  isActive: () => boolean;
}

/**
 * 拖拽与框选边缘自动滚屏控制器（60/120Hz 刷新率自适应 + 二次平滑加速，空闲时零 rAF 开销）
 */
export function createDndAutoScroller(
  getContainer: () => HTMLElement | null | undefined,
  opts: DndScrollOptions = {},
): DndAutoScroller {
  const edgeSize = opts.edgeSize ?? 72;
  const maxSpeed = opts.maxSpeed ?? 22;

  let rafId: number | null = null;
  let lastTs = 0;
  let pointerX = 0;
  let pointerY = 0;
  let hasPointer = false;

  function computeVelocity(el: HTMLElement): { vx: number; vy: number } {
    const rect = el.getBoundingClientRect();
    let vy = 0;
    let vx = 0;

    // 垂直边缘热区
    const distTop = pointerY - rect.top;
    const distBottom = rect.bottom - pointerY;
    if (distTop < edgeSize && pointerY >= rect.top - 48) {
      const ratio = Math.min(1, Math.max(0, (edgeSize - distTop) / edgeSize));
      vy = -Math.max(2, ratio * ratio * maxSpeed);
    } else if (distBottom < edgeSize && pointerY <= rect.bottom + 48) {
      const ratio = Math.min(1, Math.max(0, (edgeSize - distBottom) / edgeSize));
      vy = Math.max(2, ratio * ratio * maxSpeed);
    }

    // 水平边缘热区（仅当容器存在水平溢出时启用）
    if (el.scrollWidth > el.clientWidth + 2) {
      const distLeft = pointerX - rect.left;
      const distRight = rect.right - pointerX;
      if (distLeft < edgeSize && pointerX >= rect.left - 32) {
        const ratio = Math.min(1, Math.max(0, (edgeSize - distLeft) / edgeSize));
        vx = -Math.max(2, ratio * ratio * maxSpeed);
      } else if (distRight < edgeSize && pointerX <= rect.right + 32) {
        const ratio = Math.min(1, Math.max(0, (edgeSize - distRight) / edgeSize));
        vx = Math.max(2, ratio * ratio * maxSpeed);
      }
    }

    return { vx, vy };
  }

  function step(ts: number) {
    rafId = null;
    if (!hasPointer) return;
    const el = getContainer();
    if (!el) return;

    const { vx, vy } = computeVelocity(el);
    if (vx === 0 && vy === 0) {
      lastTs = 0;
      return;
    }

    const dt = lastTs > 0 ? Math.min(2.5, Math.max(0.25, (ts - lastTs) / 16.67)) : 1;
    lastTs = ts;

    const prevTop = el.scrollTop;
    const prevLeft = el.scrollLeft;
    if (vy !== 0) el.scrollTop = prevTop + vy * dt;
    if (vx !== 0) el.scrollLeft = prevLeft + vx * dt;

    const moved = el.scrollTop !== prevTop || el.scrollLeft !== prevLeft;
    if (moved) {
      opts.onScrollTick?.();
      rafId = requestAnimationFrame(step);
    } else {
      lastTs = 0;
    }
  }

  function updatePointer(clientX: number, clientY: number) {
    if (!Number.isFinite(clientX) || !Number.isFinite(clientY)) return;
    if (clientX === 0 && clientY === 0) return;
    pointerX = clientX;
    pointerY = clientY;
    hasPointer = true;

    const el = getContainer();
    if (!el) return;
    const { vx, vy } = computeVelocity(el);
    if (vx !== 0 || vy !== 0) {
      if (rafId === null) {
        lastTs = 0;
        rafId = requestAnimationFrame(step);
      }
    } else if (rafId !== null) {
      cancelAnimationFrame(rafId);
      rafId = null;
      lastTs = 0;
    }
  }

  function stop() {
    hasPointer = false;
    lastTs = 0;
    if (rafId !== null) {
      cancelAnimationFrame(rafId);
      rafId = null;
    }
  }

  return {
    updatePointer,
    stop,
    isActive: () => rafId !== null,
  };
}
