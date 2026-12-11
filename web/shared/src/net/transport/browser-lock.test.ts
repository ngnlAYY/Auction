// withBrowserLock 的前置失败、排队取消与释放语义：用可控的 `navigator.locks` 替身覆盖
// 每个“不可用”分支，保护“前置失败不得进入 body、锁只在 body 收口后释放”的约定。

import { afterEach, beforeEach, expect, test } from "bun:test";

import { withBrowserLock } from "./browser-lock";

type Globals = { window?: unknown; navigator?: unknown; AbortController?: unknown };
const saved = new Map<string, PropertyDescriptor | undefined>();

function setGlobal(name: keyof Globals, value: unknown): void {
  if (!saved.has(name)) {
    saved.set(name, Object.getOwnPropertyDescriptor(globalThis, name));
  }
  Object.defineProperty(globalThis, name, { configurable: true, writable: true, value });
}

function install(locks: unknown, secure: unknown = true): void {
  setGlobal("window", { isSecureContext: secure });
  setGlobal("navigator", { locks });
}

beforeEach(() => saved.clear());
afterEach(() => {
  for (const [name, descriptor] of saved) {
    if (descriptor === undefined) {
      Reflect.deleteProperty(globalThis, name);
    } else {
      Object.defineProperty(globalThis, name, descriptor);
    }
  }
});

/** 立即授予锁的替身：回调返回的 Promise 完成即视为释放。 */
function grantingLocks(released: { value: boolean }) {
  return {
    request: (_name: string, _options: unknown, callback: (lock: unknown) => Promise<void>) =>
      callback({}).then(() => {
        released.value = true;
      }),
  };
}

async function unavailable(timeout = 20, signal?: AbortSignal): Promise<unknown> {
  const result = await withBrowserLock("test-lock", timeout, signal, async () => "unexpected");
  return result.ok ? "ok" : result.error;
}

test("缺少 window 或 navigator 时不可用", async () => {
  setGlobal("window", undefined);
  expect(await unavailable()).toBe("unavailable");
  setGlobal("window", { isSecureContext: true });
  setGlobal("navigator", undefined);
  expect(await unavailable()).toBe("unavailable");
});

test("非安全上下文、读取上下文抛错、locks 缺失或抛错都不可用", async () => {
  install({ request() {} }, false);
  expect(await unavailable()).toBe("unavailable");

  setGlobal("window", {
    get isSecureContext(): boolean {
      throw new Error("宿主已失效");
    },
  });
  expect(await unavailable()).toBe("unavailable");

  install(null);
  expect(await unavailable()).toBe("unavailable");

  setGlobal("window", { isSecureContext: true });
  setGlobal("navigator", {
    get locks(): never {
      throw new Error("宿主已失效");
    },
  });
  expect(await unavailable()).toBe("unavailable");
});

test("request 不是函数或读取它抛错都不可用", async () => {
  install({ request: "nope" });
  expect(await unavailable()).toBe("unavailable");
  install({
    get request(): never {
      throw new Error("宿主已失效");
    },
  });
  expect(await unavailable()).toBe("unavailable");
});

test("无法创建 AbortController 时不可用，request 同步抛错时清理后不可用", async () => {
  install({ request() {} });
  setGlobal(
    "AbortController",
    class {
      constructor() {
        throw new Error("宿主已失效");
      }
    },
  );
  expect(await unavailable()).toBe("unavailable");
  Object.defineProperty(globalThis, "AbortController", saved.get("AbortController") ?? {});

  install({
    request() {
      throw new Error("同步失败");
    },
  });
  const controller = new AbortController();
  expect(await unavailable(20, controller.signal)).toBe("unavailable");
});

test("一直排队超过期限返回 timeout，且不进入 body", async () => {
  install({ request: () => new Promise<void>(() => undefined) });
  expect(await unavailable(5)).toBe("timeout");
});

test("请求未授予即结束、授予 null 锁、排队被中止都是不可用", async () => {
  install({ request: () => Promise.resolve() });
  expect(await unavailable()).toBe("unavailable");

  install({
    request: (_n: string, _o: unknown, callback: (lock: unknown) => Promise<void>) =>
      callback(null),
  });
  expect(await unavailable()).toBe("unavailable");

  install({ request: () => new Promise<void>(() => undefined) });
  const controller = new AbortController();
  const pending = unavailable(10_000, controller.signal);
  controller.abort();
  expect(await pending).toBe("unavailable");

  // 调用方在排队前已中止：不进入 body。
  const released = { value: false };
  install(grantingLocks(released));
  expect(await unavailable(20, AbortSignal.abort())).toBe("unavailable");
});

test("授予后 body 返回值原样带出，抛错也释放锁", async () => {
  const released = { value: false };
  install(grantingLocks(released));
  const result = await withBrowserLock("test-lock", 20, undefined, async (signal) => {
    expect(signal.aborted).toBe(false);
    return 7;
  });
  expect(result).toEqual({ ok: true, value: 7 });
  await Promise.resolve();
  expect(released.value).toBe(true);

  released.value = false;
  await expect(
    withBrowserLock("test-lock", 20, undefined, async () => {
      throw new Error("body 失败");
    }),
  ).rejects.toThrow("body 失败");
  await Promise.resolve();
  expect(released.value).toBe(true);
});
