// 清除筛选后的焦点交接：触发清除的按钮（空态动作或标签条的全部清除）随结果刷新被卸载，
// 焦点会掉回 body；这里把焦点交给该页第一个可见的筛选控件，做法与 Admin 的筛选空态一致。

import { focusElementById } from "@auction/web-shared/platform/a11y";
import { sleep } from "@auction/web-shared/platform/timer";
import { createTaskScope } from "@auction/web-shared/reactive/tasks";

import { DESKTOP_CATEGORY_FIRST_ID } from "./presentation/desktop";
import { CATEGORY_TOGGLE_ID } from "./presentation/mobile";

/** 分类筛选的候选控件：桌面“全部”按钮与手机分类开关，两者靠 CSS 二选一可见。 */
export const CATEGORY_FILTER_FOCUS_IDS: readonly string[] = [
  DESKTOP_CATEGORY_FIRST_ID,
  CATEGORY_TOGGLE_ID,
];

/** 在候选里取第一个可见的控件；全部不可见（或不存在）时返回 null，焦点保持原状。 */
export function firstVisibleFilterId(
  ids: readonly string[],
  visible: (elementId: string) => boolean,
): string | null {
  return ids.find(visible) ?? null;
}

function elementVisible(elementId: string): boolean {
  if (typeof document === "undefined") {
    return false;
  }
  const element = document.getElementById(elementId);
  return element !== null && element.getClientRects().length > 0;
}

/** 轮询间隔与次数：结果重读完成（目录表、列表整体重新挂载）通常在一秒内，之后不再争夺焦点。 */
const FOCUS_POLL_MILLIS = 100;
const FOCUS_POLL_ATTEMPTS = 12;

/** 焦点仍在触发按钮上、已脱离文档或落在 body 时视为“无人接手”，可以交给筛选控件。 */
function focusUnclaimed(trigger: Element | null): boolean {
  const active = document.activeElement;
  return active === null || active === document.body || active === trigger || !active.isConnected;
}

/**
 * 包装“清除全部用户筛选”：先执行清除，再在结果重新渲染的短时间内把焦点交给第一个可见的筛选控件。
 * 结果重读会让承载筛选控件的区域整体重新挂载，因此轮询而不是只聚焦一次：每轮只在焦点无人接手
 * （仍在触发按钮、已脱离文档或在 body）时才聚焦，用户已经移到别处就放弃，不抢焦点。
 * 必须在页面级组件体内调用（任务随该组件卸载而取消）；返回的处理器引用稳定。
 */
export function useClearFiltersWithFocus(
  focusIds: readonly string[],
  clear: () => void,
): () => void {
  const tasks = createTaskScope();
  return () => {
    const trigger = typeof document === "undefined" ? null : document.activeElement;
    clear();
    tasks.spawn(async (context) => {
      // 已经接手过焦点的控件实例。
      let granted: Element | null = null;
      for (let attempt = 0; attempt < FOCUS_POLL_ATTEMPTS; attempt += 1) {
        if (!(await sleep(attempt === 0 ? 0 : FOCUS_POLL_MILLIS, context.signal))) {
          return;
        }
        if (!context.alive() || typeof document === "undefined") {
          return;
        }
        const active = document.activeElement;
        const target = firstVisibleFilterId(focusIds, elementVisible);
        if (target !== null && active?.id === target) {
          granted = active;
          continue;
        }
        // 接手过的控件仍在文档中而焦点落到 body，说明用户点了空白处而不是区域重新挂载，不再争抢。
        if (granted?.isConnected === true && active === document.body) {
          return;
        }
        if (!focusUnclaimed(trigger)) {
          return;
        }
        if (target !== null) {
          focusElementById(target);
        }
      }
    });
  };
}
