// 浏览器错误类别与构建标识校验的回归用例，逐条对照 Rust `ui::bootstrap` 的测试。

import { expect, test } from "bun:test";

import { stubFetch, stubGlobal } from "../../testing/cleanup-fixture";

Object.defineProperty(globalThis, "__AUCTION_BUILD_ID__", {
  configurable: true,
  value: "test-build",
});
Object.defineProperty(globalThis, "__AUCTION_PACKAGE_VERSION__", {
  configurable: true,
  value: "0.0.0",
});

const {
  browserErrorClassCode,
  buildIdIsValid,
  installErrorHook,
  reportBrowserError,
  reportBrowserErrorWithBuildId,
} = await import("./index");

test("classes_are_a_closed_wire_set：错误类别使用闭集线上取值", () => {
  expect(browserErrorClassCode("wasm_panic")).toBe("wasm_panic");
  expect(browserErrorClassCode("dto_decode")).toBe("dto_decode");
  expect(browserErrorClassCode("realtime_protocol")).toBe("realtime_protocol");
});

test("build_id_accepts_only_url_safe_bounded_values：构建标识只接受长度受限的 URL 安全字符", () => {
  expect(buildIdIsValid("0.1.0")).toBe(true);
  expect(buildIdIsValid("build_2026-11-04.abc")).toBe(true);
  expect(buildIdIsValid("")).toBe(false);
  expect(buildIdIsValid("two words")).toBe(false);
  expect(buildIdIsValid("a/b")).toBe(false);
  expect(buildIdIsValid("a".repeat(65))).toBe(false);
});

test("non_browser_reporter_is_a_noop：宿主环境没有 window 时上报不发请求", () => {
  let requests = 0;
  stubFetch(() => {
    requests += 1;
    return Promise.reject(new Error("unexpected fetch"));
  });
  stubGlobal("window", undefined);
  reportBrowserError("wasm_panic");
  reportBrowserErrorWithBuildId("dto_decode", "invalid build id");
  expect(requests).toBe(0);
});

test("error_hook_ignores_resize_observer_loop：只忽略 error 为空的 ResizeObserver 循环报错", () => {
  const listeners = new Map<string, (event: unknown) => void>();
  const attributes = new Map<string, string>();
  const root = {
    setAttribute: (name: string, value: string) => attributes.set(name, value),
    removeAttribute: (name: string) => attributes.delete(name),
  };
  const beacons: string[] = [];
  stubFetch((input) => {
    beacons.push(String(input));
    return Promise.resolve(new Response(null, { status: 204 }));
  });
  stubGlobal("document", { getElementById: () => root, querySelector: () => null });
  stubGlobal("window", {
    document: {},
    addEventListener: (name: string, handler: (event: unknown) => void) => {
      listeners.set(name, handler);
    },
  });
  const errors = console.error;
  console.error = () => undefined;
  try {
    installErrorHook();
    const onError = listeners.get("error");
    expect(onError).toBeDefined();
    const loop = "ResizeObserver loop completed with undelivered notifications.";
    // 浏览器派发的原生事件：error 为 null，只有 message。
    onError?.({ error: null, message: loop });
    onError?.({ error: null, message: "ResizeObserver loop limit exceeded" });
    expect(attributes.has("data-app-failed")).toBe(false);
    expect(beacons).toHaveLength(0);
    // 其他 message 仍然失败。
    onError?.({ error: null, message: "Script error." });
    expect(attributes.get("data-app-failed")).toBe("true");
    expect(beacons).toHaveLength(1);
    // 带异常对象的同文本是页面自己抛出的，按真实失败处理（此处已上报过，只验证横幅）。
    attributes.delete("data-app-failed");
    onError?.({ error: new Error(loop), message: loop });
    expect(attributes.get("data-app-failed")).toBe("true");
  } finally {
    console.error = errors;
  }
});
