// Admin query 测试的窗口与响应式作用域替身。

import type { QueryState } from "@auction/web-shared/net/query";
import { installFakeWindow } from "@auction/web-shared/router/test-window";
import { cleanupAfterTest } from "@auction/web-shared/testing/cleanup-fixture";
import { createRoot, flush } from "solid-js";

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
  let disposeRoot = (): void => {};
  const dispose = (): void => {
    try {
      disposeRoot();
    } finally {
      try {
        flush();
      } finally {
        restore();
      }
    }
  };
  cleanupAfterTest(dispose);
  try {
    const state = createRoot((disposeCurrentRoot) => {
      disposeRoot = disposeCurrentRoot;
      return factory();
    });
    flush();
    return { fake, state, dispose };
  } catch (error) {
    dispose();
    throw error;
  }
}
