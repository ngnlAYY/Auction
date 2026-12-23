// 回归：投递状态标签必须经 t() 翻译，不能把 i18n 键名直接显示给用户。

import { expect, test } from "bun:test";
import { cleanupAfterTest } from "@auction/web-shared/testing/cleanup-fixture";

import { adminFtl, installAdminTranslation } from "../admin-locale-fixture";
import {
  actionBlockerLabel,
  DELIVERY_STATUS_VALUES,
  deliveryStatusBadgeClass,
  deliveryStatusLabel,
  deliveryStatusTone,
} from "./labels";

test("已知投递状态返回译文而不是键名，未知状态保留原文", () => {
  cleanupAfterTest(installAdminTranslation((id) => `译:${id}`));
  for (const status of DELIVERY_STATUS_VALUES) {
    expect(deliveryStatusLabel(status).startsWith("译:delivery-status-"), status).toBe(true);
  }
  expect(deliveryStatusLabel("manual_reconcile")).toBe("译:delivery-status-manual");
  expect(deliveryStatusLabel("unknown_status")).toBe("unknown_status");
});

test("每个投递状态都有语气，失败为 danger、成功为 ok、待对账为 warn、未知为中性", () => {
  for (const status of DELIVERY_STATUS_VALUES) {
    expect(["ok", "info", "warn", "danger"]).toContain(deliveryStatusTone(status));
  }
  expect(deliveryStatusTone("succeeded")).toBe("ok");
  expect(deliveryStatusTone("failed")).toBe("danger");
  expect(deliveryStatusTone("manual_reconcile")).toBe("warn");
  expect(deliveryStatusTone("sending")).toBe("info");
  expect(deliveryStatusTone("constructor")).toBe("neutral");
  expect(deliveryStatusBadgeClass("failed")).toBe("ui-badge ui-badge--danger");
});

test("领取类与恢复类判成功的阻断原因有独立文案键，五种语言齐全", () => {
  cleanupAfterTest(installAdminTranslation((id) => `译:${id}`));
  const key = "delivery-action-blocked-reconcile-proof-required";
  expect(actionBlockerLabel("reconcile_succeeded_requires_proof")).toBe(`译:${key}`);
  expect(actionBlockerLabel("reconcile_succeeded_for_send")).not.toBe(`译:${key}`);
  for (const locale of ["en", "zh-CN", "zh-TW", "ja", "ko"]) {
    const lines = adminFtl(locale).split("\n");
    expect(
      lines.some((line) => line.startsWith(`${key} = `)),
      locale,
    ).toBe(true);
  }
});
