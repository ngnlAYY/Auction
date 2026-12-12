// 触控布局判定：与 consignment.css 的手机块使用同一媒体条件，供需要改变 DOM 位置的组件使用。
// 只读媒体查询，不持有业务状态；无 matchMedia 的环境一律视为桌面。

import { type Cell, createCell } from "@auction/web-shared/reactive/cell";
import { onSettled } from "solid-js";

/** 与 mobile.css、consignment.css 一致的触控断点（手机与粗指针平板）。 */
export const CONSIGNMENT_TOUCH_QUERY =
  "screen and (max-width: 48rem), screen and (max-width: 64rem) and (pointer: coarse)";

function currentMatch(): boolean {
  if (typeof window === "undefined" || typeof window.matchMedia !== "function") return false;
  return window.matchMedia(CONSIGNMENT_TOUCH_QUERY).matches;
}

/** 当前是否处于触控（手机）布局；随视口变化更新，须在组件函数体内调用。 */
export function createTouchLayoutCell(): Cell<boolean> {
  const matches = createCell(currentMatch());
  onSettled(() => {
    if (typeof window === "undefined" || typeof window.matchMedia !== "function") return;
    const list = window.matchMedia(CONSIGNMENT_TOUCH_QUERY);
    const sync = (): void => matches.set(list.matches);
    sync();
    list.addEventListener("change", sync);
    return () => list.removeEventListener("change", sync);
  });
  return matches;
}
