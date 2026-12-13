// Public 与 Admin 共用的首屏启动门禁与浏览器错误信标。

import { createEffect } from "solid-js";

import { createValueMemo } from "../../reactive/memo";

const BROWSER_ERROR_ROUTE = "/api/v1/browser-errors";

/** 页面 panic（已发布的协议值 `wasm_panic`）、DTO 解码、实时协议与译文格式化共用的服务端闭集。 */
export type BrowserErrorClass = "wasm_panic" | "dto_decode" | "realtime_protocol" | "i18n_format";

const BUILD_ID_META_NAME = "auction-build-id";
const PACKAGE_VERSION_META_NAME = "auction-package-version";

/** 优先从入口 HTML 的 <meta> 读取构建标识，测试无 DOM 时回退全局常量；非法值降级为包版本或 unknown。
 * 构建号不经 JS 编译期 define 内联，确保未改动的 JS 分块在跨版本或对端修改时保持相同内容哈希。 */
function readDocumentMeta(name: string): string | null {
  if (typeof document === "undefined" || typeof document.querySelector !== "function") {
    return null;
  }
  return document.querySelector(`meta[name="${name}"]`)?.getAttribute("content") ?? null;
}

function resolveInitialBuildId(): string {
  const candidate = readDocumentMeta(BUILD_ID_META_NAME) ?? globalThis.__AUCTION_BUILD_ID__ ?? "";
  if (buildIdIsValid(candidate)) {
    return candidate;
  }
  const fallback =
    readDocumentMeta(PACKAGE_VERSION_META_NAME) ?? globalThis.__AUCTION_PACKAGE_VERSION__ ?? "";
  return buildIdIsValid(fallback) ? fallback : "unknown";
}

const BUILD_ID = resolveInitialBuildId();

let errorHookInstalled = false;
let panicReported = false;

export function browserErrorClassCode(value: BrowserErrorClass): string {
  return value;
}

export function buildId(): string {
  return BUILD_ID;
}

/** 构建标识：一至 64 字节的 ASCII 字母、数字、点、下划线或连字符。 */
export function buildIdIsValid(value: string): boolean {
  if (value.length < 1 || value.length > 64) {
    return false;
  }
  for (let index = 0; index < value.length; index += 1) {
    const code = value.charCodeAt(index);
    const allowed =
      (code >= 48 && code <= 57) ||
      (code >= 65 && code <= 90) ||
      (code >= 97 && code <= 122) ||
      code === 45 ||
      code === 46 ||
      code === 95;
    if (!allowed) {
      return false;
    }
  }
  return true;
}

/** 信标只带类别与构建标识；发送失败不能反过来影响页面。 */
export function reportBrowserError(errorClass: BrowserErrorClass): void {
  reportBrowserErrorWithBuildId(errorClass, BUILD_ID);
}

/** 首屏请求完成后才移除加载语义；宿主如果已被失败标记，就不再写就绪标记。
 * 参数必须是访问器，让条件从假变真时仍能触发写入；一次性布尔值会冻结在初始化时刻。 */
export function useAppBootReady(ready: () => boolean): void {
  const readyValue = createValueMemo(ready);
  createEffect(readyValue, (currentReady) => {
    if (!currentReady) {
      return;
    }
    if (typeof document === "undefined") {
      return;
    }
    const root = document.getElementById("main");
    if (root === null || root.hasAttribute("data-app-failed")) {
      return;
    }
    root.setAttribute("data-app-ready", "true");
    root.setAttribute("aria-busy", "false");
  });
}

/** 浏览器错误等价于 Rust 恐慌钩子：同一生命周期只上报一次，并保留可见失败标记。 */
export function installErrorHook(): void {
  if (errorHookInstalled) {
    return;
  }
  if (typeof window === "undefined") {
    return;
  }
  errorHookInstalled = true;
  window.addEventListener("error", (event) => {
    if (isBenignResizeObserverLoop(event)) {
      return;
    }
    handleBrowserFailure(event.error ?? event.message);
  });
  window.addEventListener("unhandledrejection", (event) => {
    handleBrowserFailure(event.reason);
  });
}

/** 以显式构建标识发送信标；非法值降级为 `unknown`。导出仅供测试使用。 */
export function reportBrowserErrorWithBuildId(errorClass: BrowserErrorClass, value: string): void {
  if (typeof window === "undefined" || window.document === undefined) {
    return;
  }
  const reportedBuildId = buildIdIsValid(value) ? value : "unknown";
  const url = `${BROWSER_ERROR_ROUTE}?class=${browserErrorClassCode(errorClass)}&build=${reportedBuildId}`;
  try {
    void fetch(url, { method: "POST" }).catch(() => undefined);
  } catch {
    // fetch 可能同步抛出（宿主缺少 fetch 或实现被替换）；信标失败不能反过来影响页面或递归进失败钩子。
  }
}

/** ResizeObserver 单帧内未能送达全部通知时，浏览器按规范向 window 派发的 error 事件：
 * Chromium 与 Firefox 的 message 为下列首条，旧版 Chromium 为第二条；均无 "Uncaught " 前缀
 * （该前缀只加在被抛出的异常上），且 event.error 为 null（没有异常对象）。
 * 只认 error 为空且 message 精确相等：页面代码自己抛出的同文本 Error 带有异常对象，仍按真实失败处理。 */
const RESIZE_OBSERVER_LOOP_MESSAGES: readonly string[] = [
  "ResizeObserver loop completed with undelivered notifications.",
  "ResizeObserver loop limit exceeded",
];

function isBenignResizeObserverLoop(event: ErrorEvent): boolean {
  return (
    (event.error === null || event.error === undefined) &&
    RESIZE_OBSERVER_LOOP_MESSAGES.includes(event.message)
  );
}

function handleBrowserFailure(value: unknown): void {
  console.error(`页面出现未处理的错误：${failureText(value)}`);
  showFailureBanner();
  if (!panicReported) {
    panicReported = true;
    reportBrowserError("wasm_panic");
  }
}

function showFailureBanner(): void {
  if (typeof document === "undefined") {
    return;
  }
  const root = document.getElementById("main");
  if (root === null) {
    return;
  }
  root.setAttribute("data-app-failed", "true");
  root.removeAttribute("data-app-ready");
  root.setAttribute("aria-busy", "false");
}

function failureText(value: unknown): string {
  try {
    return String(value);
  } catch {
    return "无法读取的错误";
  }
}
