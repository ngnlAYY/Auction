// 行为测试的统一收尾机制与自动还原的全局替身；只在 bun test 里使用。
//
// 收尾登记表按后进先出执行，等价于嵌套 try/finally 的释放顺序；它挂在 bun 的
// onTestFinished 上，用例通过、断言失败、抛错或超时都会执行，不依赖文件间顺序。
// 收尾函数应当幂等：用例体可以提前手动释放同一资源。

import { onTestFinished } from "bun:test";
import type { Context } from "solid-js";

type Cleanup = () => unknown;

let pending: Cleanup[] | null = null;

async function drain(stack: readonly Cleanup[]): Promise<void> {
  const errors: unknown[] = [];
  for (const cleanup of stack.toReversed()) {
    try {
      await cleanup();
    } catch (error) {
      // 与 finally 一致：某一项失败不能让其余全局替身泄漏给后续用例。
      errors.push(error);
    }
  }
  if (errors.length === 1) throw errors[0];
  if (errors.length > 1) throw new AggregateError(errors, "测试收尾失败");
}

/** 登记当前用例结束后执行的还原函数，后登记的先执行；只能在用例体内调用。 */
export function cleanupAfterTest(cleanup: Cleanup): void {
  if (pending === null) {
    const stack: Cleanup[] = [];
    onTestFinished(async () => {
      if (pending === stack) pending = null;
      await drain(stack);
    });
    pending = stack;
  }
  pending.push(cleanup);
}

/** 替换 globalThis 的属性，用例结束后按原描述符还原（原先不存在则删除）；返回的函数可提前还原。 */
export function stubGlobal(key: string, value: unknown): () => void {
  const previous = Object.getOwnPropertyDescriptor(globalThis, key);
  Object.defineProperty(globalThis, key, { configurable: true, writable: true, value });
  const restore = (): void => {
    if (previous === undefined) Reflect.deleteProperty(globalThis, key);
    else Object.defineProperty(globalThis, key, previous);
  };
  cleanupAfterTest(restore);
  return restore;
}

/** 覆盖 Context 的默认值，用例结束后还原。 */
export function overrideContext<T>(context: Context<T>, value: T): () => void {
  const previous = context.defaultValue;
  context.defaultValue = value;
  const restore = (): void => {
    context.defaultValue = previous;
  };
  cleanupAfterTest(restore);
  return restore;
}

/** 用 `handle` 替换 globalThis.fetch，用例结束后还原；补上 Bun 类型要求的 preconnect。 */
export function stubFetch(
  handle: (input: RequestInfo | URL, init?: RequestInit) => Response | Promise<Response>,
): () => void {
  const previous = globalThis.fetch;
  globalThis.fetch = Object.assign(
    async (input: RequestInfo | URL, init?: RequestInit) => handle(input, init),
    {
      preconnect: previous.preconnect,
    },
  );
  const restore = (): void => {
    globalThis.fetch = previous;
  };
  cleanupAfterTest(restore);
  return restore;
}
