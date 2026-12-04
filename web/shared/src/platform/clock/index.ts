// 秒级共享时钟。
// 外壳创建单一 interval 并经 context 下发，消费方订阅同一计数信号，避免同屏多个一秒循环叠加；
// 本模块不引入服务端时钟校准业务。

import { type Accessor, createContext, createEffect, onCleanup, useContext } from "solid-js";

import { createCell } from "../../reactive/cell";

const TICKER_INTERNALS = Symbol("second-ticker-internals");

interface TickerState {
  subscribers: number;
  interval: number | null;
  stopVisibility: (() => void) | null;
}

/** 供 `useSecondTick` 使用的隐藏订阅能力；消费方只读取 `tick`。 */
interface TickerInternals {
  subscribe(): () => void;
}

/** 外壳持有的秒级时钟句柄，由 `useSecondTicker` 创建并放入 `SecondTickerContext`。 */
export interface SecondTicker {
  /** 每秒递增一次的修订计数；不代表具体时间戳。 */
  readonly tick: Accessor<number>;
  readonly [TICKER_INTERNALS]: TickerInternals;
}

/** 外壳把 `useSecondTicker()` 的结果放入此上下文，供整棵子树订阅同一节拍。 */
export const SecondTickerContext = createContext<SecondTicker>();

function pageHidden(): boolean {
  return typeof document !== "undefined" && document.hidden === true;
}

function stopInterval(state: TickerState): void {
  if (state.interval !== null && typeof window !== "undefined") {
    window.clearInterval(state.interval);
    state.interval = null;
  }
}

/** 从 0 到 1 个订阅者时启动 interval，后台隐藏标签页时暂停并在恢复可见时立即同步。 */
function ensureRunning(state: TickerState, advanceTick: () => void): void {
  if (typeof window === "undefined") {
    return;
  }
  const syncTimer = (): void => {
    if (state.subscribers === 0 || pageHidden()) {
      stopInterval(state);
      return;
    }
    if (state.interval === null) {
      state.interval = window.setInterval(advanceTick, 1_000);
    }
  };
  if (state.stopVisibility === null && typeof document !== "undefined") {
    const onVisibilityChange = (): void => {
      if (state.subscribers === 0) {
        return;
      }
      if (pageHidden()) {
        stopInterval(state);
      } else {
        // 标签页恢复可见时立即补发一次节拍并重置秒级周期，避免最长 1 秒卡顿。
        advanceTick();
        syncTimer();
      }
    };
    try {
      document.addEventListener("visibilitychange", onVisibilityChange);
      state.stopVisibility = () =>
        document.removeEventListener("visibilitychange", onVisibilityChange);
    } catch {
      state.stopVisibility = null;
    }
  }
  syncTimer();
}

/** 在外壳根组件调用一次：创建秒级时钟；根组件须把返回值放入 `SecondTickerContext`。 */
export function useSecondTicker(): SecondTicker {
  const tickCell = createCell(0);
  const state: TickerState = { subscribers: 0, interval: null, stopVisibility: null };
  const tick: Accessor<number> = () => tickCell();
  const advanceTick = (): void => {
    // 修订号只用于通知；安全整数上限之后保持最大值并继续通知。
    tickCell.set(Math.min(tickCell.peek() + 1, Number.MAX_SAFE_INTEGER));
  };
  const internals: TickerInternals = {
    subscribe() {
      state.subscribers += 1;
      if (state.subscribers === 1) {
        ensureRunning(state, advanceTick);
      }
      let active = true;
      return () => {
        if (!active) {
          return;
        }
        active = false;
        state.subscribers = Math.max(0, state.subscribers - 1);
        if (state.subscribers === 0) {
          stopInterval(state);
          state.stopVisibility?.();
          state.stopVisibility = null;
        }
      };
    },
  };
  return {
    tick,
    [TICKER_INTERNALS]: internals,
  };
}

/** 订阅外壳提供的秒级时钟；消费方在派生计算里读取返回值即可每秒重跑。 */
export function useSecondTick(): Accessor<number> {
  const ticker = useContext(SecondTickerContext);
  // 沿源码的订阅守卫语义：订阅在组件创建时生效，卸载时退订；不要推迟到首次渲染完成。
  onCleanup(ticker[TICKER_INTERNALS].subscribe());
  return ticker.tick;
}

/**
 * 按条件订阅秒级时钟；当 `enabled()` 为 `false`（例如拍品已到点或非待开拍期）时不持有
 * 全局定时器订阅，避免无倒计时页面常驻 1000ms 空跑。
 */
export function useConditionalSecondTick(enabled: Accessor<boolean>): Accessor<number> {
  const ticker = useContext(SecondTickerContext);
  let unsubscribe: (() => void) | null = null;
  const stop = (): void => {
    unsubscribe?.();
    unsubscribe = null;
  };
  onCleanup(stop);
  createEffect(enabled, (active) => {
    if (active) {
      if (unsubscribe === null) {
        unsubscribe = ticker[TICKER_INTERNALS].subscribe();
      }
    } else {
      stop();
    }
  });
  return () => (enabled() ? ticker.tick() : 0);
}
