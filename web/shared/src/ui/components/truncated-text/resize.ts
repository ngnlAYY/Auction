// 截断文本的共享尺寸监听：全页只注册一个 window `resize` 监听和一个 `ResizeObserver`，
// 测量严格按“先批量只读几何属性、再批量写回信号”两阶段执行，避免大表内读写交错触发强制重排。

/** 单个可截断节点的读写分相测量回调。 */
export interface MeasureTarget {
  /** 只读阶段：读取 `scrollWidth > clientWidth` 等只读几何信息，不得写 DOM 或信号。 */
  measure(): boolean;
  /** 写回阶段：按只读阶段结果更新截断信号与浮层状态。 */
  apply(truncated: boolean): void;
}

interface SharedListeners {
  readonly window: Window;
  readonly observer: ResizeObserver;
  readonly resizeCallback: () => void;
  /** 元素到登记号的弱映射；不阻止已移除的 DOM 节点被回收。 */
  readonly ids: WeakMap<Element, number>;
}

interface Registry {
  nextId: number;
  readonly targets: Map<number, MeasureTarget>;
  readonly observerMeasuredInFrame: Set<number>;
  resizeFrame: number | null;
  listeners: SharedListeners | null;
}

const MAX_U32 = 0xffff_ffff;

const REGISTRY: Registry = {
  nextId: 0,
  targets: new Map(),
  observerMeasuredInFrame: new Set(),
  resizeFrame: null,
  listeners: null,
};

/** 登记守卫：销毁时停止观察元素并注销重测回调。 */
export interface MeasureSubscription {
  dispose(): void;
}

function scheduleWindowResize(): void {
  const listeners = REGISTRY.listeners;
  if (listeners === null) {
    return;
  }
  if (typeof listeners.window.requestAnimationFrame !== "function") {
    dispatchAll();
    return;
  }
  if (REGISTRY.resizeFrame !== null) {
    return;
  }
  REGISTRY.resizeFrame = listeners.window.requestAnimationFrame(() => {
    REGISTRY.resizeFrame = null;
    dispatchAll();
  });
}

function install(): SharedListeners | null {
  if (typeof window === "undefined" || typeof ResizeObserver === "undefined") {
    return null;
  }
  let observer: ResizeObserver;
  try {
    observer = new ResizeObserver((entries) => dispatchEntries(entries));
  } catch {
    // 浏览器拒绝创建观察器时返回空守卫，实例保留挂载时的测量结果。
    return null;
  }
  const resizeCallback = scheduleWindowResize;
  // 窗口监听注册失败时仍保留元素尺寸观察。
  try {
    window.addEventListener("resize", resizeCallback, { passive: true });
  } catch {
    // 仅保留观察器；元素尺寸变化仍会触发重测。
  }
  return {
    window,
    observer,
    resizeCallback,
    ids: new WeakMap(),
  };
}

function disposeListeners(listeners: SharedListeners): void {
  if (
    REGISTRY.resizeFrame !== null &&
    typeof listeners.window.cancelAnimationFrame === "function"
  ) {
    listeners.window.cancelAnimationFrame(REGISTRY.resizeFrame);
  }
  REGISTRY.resizeFrame = null;
  REGISTRY.observerMeasuredInFrame.clear();
  listeners.observer.disconnect();
  try {
    listeners.window.removeEventListener("resize", listeners.resizeCallback);
  } catch {
    // 窗口已不可用时没有可释放的监听。
  }
}

/** 观察元素尺寸并在窗口尺寸变化时重测；浏览器不支持时返回空，实例保留挂载时的测量结果。 */
export function observe(element: Element, target: MeasureTarget): MeasureSubscription | null {
  if (REGISTRY.listeners === null) {
    REGISTRY.listeners = install();
    if (REGISTRY.listeners === null) {
      return null;
    }
  }
  if (REGISTRY.nextId >= MAX_U32) {
    return null;
  }
  const id = REGISTRY.nextId;
  REGISTRY.nextId = id + 1;
  const listeners = REGISTRY.listeners;
  listeners.ids.set(element, id);
  listeners.observer.observe(element);
  REGISTRY.targets.set(id, target);
  let active = true;
  return {
    dispose() {
      if (!active) {
        return;
      }
      active = false;
      REGISTRY.targets.delete(id);
      REGISTRY.observerMeasuredInFrame.delete(id);
      const current = REGISTRY.listeners;
      if (current !== null) {
        // 同一元素重新挂载后已换成新登记号；旧守卫不能停止观察新登记。
        if (current.ids.get(element) === id) {
          current.ids.delete(element);
          current.observer.unobserve(element);
        }
      }
      if (REGISTRY.targets.size === 0 && REGISTRY.listeners !== null) {
        const released = REGISTRY.listeners;
        REGISTRY.listeners = null;
        disposeListeners(released);
      }
    },
  };
}

/** 先只读收集所有目标的最新截断状态，再统一写回，避免 200+ 行表内读写交错重排。 */
function dispatchAll(): void {
  const skip = REGISTRY.observerMeasuredInFrame;
  const batch: [MeasureTarget, boolean][] = [];
  for (const [id, target] of REGISTRY.targets) {
    if (skip.has(id)) {
      continue;
    }
    batch.push([target, target.measure()]);
  }
  skip.clear();
  for (const [target, truncated] of batch) {
    target.apply(truncated);
  }
}

function dispatchEntries(entries: readonly ResizeObserverEntry[]): void {
  const listeners = REGISTRY.listeners;
  if (listeners === null) {
    return;
  }
  const batch: [MeasureTarget, boolean][] = [];
  const markFrame = REGISTRY.resizeFrame !== null;
  for (const entry of entries) {
    const id = listeners.ids.get(entry.target);
    if (id === undefined) {
      continue;
    }
    const target = REGISTRY.targets.get(id);
    if (target === undefined) {
      continue;
    }
    if (markFrame) {
      REGISTRY.observerMeasuredInFrame.add(id);
    }
    batch.push([target, target.measure()]);
  }
  for (const [target, truncated] of batch) {
    target.apply(truncated);
  }
}
