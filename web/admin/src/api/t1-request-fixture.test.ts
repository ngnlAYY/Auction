// 接口与表单测试的浏览器请求构造和内存回执。

import { spyOn } from "bun:test";

import { type FetchHandler, fixtureFetch, restoreAfterTest } from "./api-request-fixture";

/** 局部替换 fetch，并提供 Bun 类型要求的预连接入口以捕获意外调用。 */
export function spyOnBrowserFetch() {
  const spy = spyOn(globalThis, "fetch");
  const restore = restoreAfterTest(() => spy.mockRestore());
  return {
    respondWith(handler: FetchHandler): void {
      spy.mockImplementation(fixtureFetch(handler));
    },
    restore,
  };
}
