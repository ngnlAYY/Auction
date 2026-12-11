// 测试收尾登记表：后进先出、失败后仍继续、全局替身自动还原。

import { expect, test } from "bun:test";
import { createContext } from "solid-js";

import { cleanupAfterTest, overrideContext, stubFetch, stubGlobal } from "./cleanup-fixture";

const order: string[] = [];
const context = createContext("origin");

test("收尾后进先出，异步收尾也会等待", () => {
  cleanupAfterTest(() => order.push("first"));
  cleanupAfterTest(async () => {
    await Bun.sleep(1);
    order.push("middle");
  });
  cleanupAfterTest(() => order.push("last"));
  // 本用例的断言放在下一个用例里：收尾在用例结束后才执行。
});

test("上一用例的收尾已按逆序执行", () => {
  expect(order).toEqual(["last", "middle", "first"]);
});

test("全局替身与 Context 默认值在用例结束后还原", () => {
  const fetchBefore = globalThis.fetch;
  stubGlobal("auctionTestStub", 1);
  overrideContext(context, "stub");
  stubFetch(() => new Response("x"));
  expect(Reflect.get(globalThis, "auctionTestStub")).toBe(1);
  expect(context.defaultValue).toBe("stub");
  expect(globalThis.fetch).not.toBe(fetchBefore);
  cleanupAfterTest(() => {
    order.push("restored-check");
  });
});

test("替身已还原", () => {
  expect(Reflect.has(globalThis, "auctionTestStub")).toBe(false);
  expect(context.defaultValue).toBe("origin");
  expect(order.at(-1)).toBe("restored-check");
});
