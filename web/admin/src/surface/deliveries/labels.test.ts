// 回归：投递状态标签必须经 t() 翻译，不能把 i18n 键名直接显示给用户。

import { expect, test } from "bun:test";

import { installAdminTranslation } from "../admin-locale-fixture.test";
import { DELIVERY_STATUS_VALUES, deliveryStatusLabel } from "./labels";

test("已知投递状态返回译文而不是键名，未知状态保留原文", () => {
  const restore = installAdminTranslation((id) => `译:${id}`);
  try {
    for (const status of DELIVERY_STATUS_VALUES) {
      expect(deliveryStatusLabel(status).startsWith("译:delivery-status-"), status).toBe(true);
    }
    expect(deliveryStatusLabel("manual_reconcile")).toBe("译:delivery-status-manual");
    expect(deliveryStatusLabel("unknown_status")).toBe("unknown_status");
  } finally {
    restore();
  }
});
