// 表格单元格文本溢出时按需补充原生 title 提示。

import { onSettled } from "solid-js";

import { rustTrim } from "../../text";

interface TableHintsGuard {
  cleanup(): void;
}

const EXCLUDED_TARGET =
  ".shared-truncated-text, .ui-truncated-text, .admin-users-history-trigger, [role=dialog]";
const EXCLUDED_CONTROL = "input, textarea, [role=dialog]";
const PREFERRED_CONTROL = "button, a, summary";

/** 在组件挂载后安装全局委托，在卸载时撤销监听并清理本模块添加的提示。 */
export function useTableHints(): void {
  onSettled(() => {
    const guard = installTableHints();
    if (guard === null) {
      return undefined;
    }
    return () => guard.cleanup();
  });
}

function installTableHints(): TableHintsGuard | null {
  if (typeof document === "undefined") {
    return null;
  }
  const body = document.body;
  if (body === null) {
    return null;
  }
  let active: Element | null = null;
  let observedCell: Element | null = null;
  let observer: MutationObserver | null = null;

  const stopObservingCell = (): void => {
    if (observedCell !== null) {
      observer?.disconnect();
      observedCell = null;
    }
  };

  const observeCell = (cell: Element): void => {
    if (observer === null || observedCell === cell) {
      return;
    }
    observer.disconnect();
    observedCell = null;
    try {
      // 仅观察当前悬停/聚焦的单元格，避免全表倒计时每秒引发全局子树 MutationRecord。
      observer.observe(cell, {
        childList: true,
        characterData: true,
        subtree: true,
      });
      observedCell = cell;
    } catch {
      observedCell = null;
    }
  };

  // 不观察属性：更新 title 不会触发自身，实时快照文字变化才刷新当前提示。
  try {
    observer = new MutationObserver((records) => {
      const current = active;
      if (current === null) {
        stopObservingCell();
        return;
      }
      if (!current.isConnected) {
        active = null;
        stopObservingCell();
        return;
      }
      if (records.some((record) => current.contains(record.target))) {
        const cell = closestOrNull(current, "th, td") ?? current;
        refreshHint(current, cell);
      }
    });
  } catch {
    return null;
  }

  const onTableEvent = (event: Event): void => {
    const target = event.target;
    if (!(target instanceof Element)) {
      return;
    }
    const cell = closestOrNull(target, "th, td");
    if (cell === null) {
      active = null;
      stopObservingCell();
      return;
    }
    // 同一单元格内指针在子元素间移动时直接短路，仅在命中排除目标或切换控件时复测。
    const excluded = closestOrNull(target, EXCLUDED_TARGET) !== null;
    if (
      !excluded &&
      cell === observedCell &&
      active !== null &&
      (active === cell || active.contains(target))
    ) {
      return;
    }
    // 避免与已有完整文本浮层竞争，也不把表单输入或一次性凭据复制进 title。
    if (excluded || querySelectorOrNull(cell, EXCLUDED_CONTROL) !== null) {
      clearOwnedHint(cell);
      if (active !== null) {
        clearOwnedHint(active);
      }
      active = null;
      stopObservingCell();
      return;
    }
    const control = closestOrNull(target, PREFERRED_CONTROL);
    const hintTarget = control !== null && cell.contains(control) ? control : cell;
    if (hintTarget === active && observedCell === cell) {
      return;
    }
    refreshHint(hintTarget, cell);
    active = hintTarget;
    observeCell(cell);
  };

  try {
    document.addEventListener("mouseover", onTableEvent, { passive: true });
    document.addEventListener("focusin", onTableEvent, { passive: true });
  } catch {
    observer.disconnect();
    document.removeEventListener("mouseover", onTableEvent);
    document.removeEventListener("focusin", onTableEvent);
    return null;
  }

  let cleaned = false;
  return {
    cleanup() {
      if (cleaned) {
        return;
      }
      cleaned = true;
      stopObservingCell();
      document.removeEventListener("mouseover", onTableEvent);
      document.removeEventListener("focusin", onTableEvent);
      try {
        for (const element of document.querySelectorAll("[data-table-hint]")) {
          clearOwnedHint(element);
        }
      } catch {
        // 源码忽略查询失败，仍保留已撤销的监听与观察器。
      }
    },
  };
}

function refreshHint(element: Element, cell: Element): void {
  if (
    closestOrNull(element, "[role=dialog]") !== null ||
    querySelectorOrNull(element, EXCLUDED_CONTROL) !== null
  ) {
    clearOwnedHint(element);
    return;
  }
  if (element.hasAttribute("title") && !element.hasAttribute("data-table-hint")) {
    return;
  }
  if (!(element instanceof HTMLElement)) {
    return;
  }
  // 先判断水平溢出再读取文本：避免每次鼠标滑过未截断单元格都触发同步文本提取与冗余原生提示。
  const overflowing =
    element.scrollWidth > element.clientWidth ||
    (cell !== element && cell.scrollWidth > cell.clientWidth);
  if (!overflowing) {
    clearOwnedHint(element);
    return;
  }
  const text = rustTrim(element.textContent ?? "");
  if (text.length === 0) {
    clearOwnedHint(element);
    return;
  }
  if (element.getAttribute("title") !== text) {
    element.setAttribute("title", text);
    element.setAttribute("data-table-hint", "true");
  }
}

function clearOwnedHint(element: Element): void {
  if (element.hasAttribute("data-table-hint")) {
    element.removeAttribute("title");
    element.removeAttribute("data-table-hint");
  }
}

function closestOrNull(element: Element, selector: string): Element | null {
  try {
    return element.closest(selector);
  } catch {
    return null;
  }
}

function querySelectorOrNull(element: Element, selector: string): Element | null {
  try {
    return element.querySelector(selector);
  } catch {
    return null;
  }
}
