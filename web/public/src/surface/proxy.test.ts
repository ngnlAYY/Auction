// 代理迁移历史：手机逐步列出与桌面摘要必须来自同一份顺序与文案。

import { expect, test } from "bun:test";

import type { OwnedProxy } from "../api/account";
import { proxyTransitionSteps, proxyTransitionSummary } from "./proxy";

function proxyWith(transitions: OwnedProxy["transitions"]): OwnedProxy {
  return { transitions } as OwnedProxy;
}

test("迁移历史按服务端顺序逐步列出，摘要是其逗号拼接", () => {
  const proxy = proxyWith([
    { transition_number: 1, kind: "created", new_maximum_amount: 150_000 },
    { transition_number: 2, kind: "closed", new_maximum_amount: 150_000 },
  ] as OwnedProxy["transitions"]);
  const steps = proxyTransitionSteps(proxy);
  expect(steps).toHaveLength(2);
  expect(steps[0]?.startsWith("1: ")).toBe(true);
  expect(steps[1]?.startsWith("2: ")).toBe(true);
  expect(proxyTransitionSummary(proxy)).toBe(steps.join(", "));
});

test("空迁移历史没有步骤，摘要使用空值文案", () => {
  const proxy = proxyWith([]);
  expect(proxyTransitionSteps(proxy)).toEqual([]);
  expect(proxyTransitionSummary(proxy).length).toBeGreaterThan(0);
});
