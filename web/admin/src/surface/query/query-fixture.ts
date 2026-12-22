// Admin query 测试的窗口与响应式作用域替身。

import type { QueryState } from "@auction/web-shared/net/query";
import { installFakeWindow } from "@auction/web-shared/router/test-window";
import { createRoot, flush } from "solid-js";
import { cleanupScope } from "../../test-scope-fixture";

/** 在内存地址栏上挂载 query hook；用例结束时自动拆卸，返回值的 dispose 可提前调用。 */
export function mountQueryState<T>(
  initialUrl: string,
  factory: () => QueryState<T>,
): {
  readonly fake: ReturnType<typeof installFakeWindow>["fake"];
  readonly state: QueryState<T>;
  dispose(): void;
} {
  const { fake, restore } = installFakeWindow(initialUrl);
  const scope = cleanupScope();
  // 释放顺序：响应式根、刷新队列、窗口。
  scope.defer(restore);
  scope.defer(flush);
  const state = createRoot((disposeRoot) => {
    scope.defer(disposeRoot);
    return factory();
  });
  flush();
  return { fake, state, dispose: scope.dispose };
}
