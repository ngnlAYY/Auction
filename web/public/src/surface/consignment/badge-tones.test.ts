// 寄售状态到共享徽标语气的映射：只验证语气落点与换行修饰，样式本身归共享原语。

import { expect, test } from "bun:test";

import { modeBadgeClass, stateBadgeClass } from "./catalog-model";
import { offerStateBadgeClass, ownedViewBadgeClass } from "./labels";
import { orderStateBadgeClass } from "./order-labels";

test("挂单状态徽标：在售为 ok、待寄为 warn，其余中性，窄列单元格另带换行修饰", () => {
  expect(stateBadgeClass("available")).toBe("ui-badge ui-badge--ok");
  expect(stateBadgeClass("awaiting_deposit")).toBe("ui-badge ui-badge--warn");
  expect(stateBadgeClass("displayed")).toBe("ui-badge");
  expect(stateBadgeClass("available", true)).toBe("ui-badge ui-badge--ok ui-badge--wrap");
});

test("挂单模式徽标：代管用 info，直售中性", () => {
  expect(modeBadgeClass("consigned")).toBe("ui-badge ui-badge--info");
  expect(modeBadgeClass("direct")).toBe("ui-badge");
});

test("本人视图、砍价与订单状态徽标沿用同一组语气", () => {
  expect(ownedViewBadgeClass("available")).toBe("ui-badge ui-badge--ok");
  expect(ownedViewBadgeClass("lookup_failed")).toBe("ui-badge ui-badge--danger");
  expect(ownedViewBadgeClass("closed")).toBe("ui-badge");
  expect(offerStateBadgeClass("accepted")).toBe("ui-badge ui-badge--ok");
  expect(offerStateBadgeClass("cancelled")).toBe("ui-badge");
  expect(orderStateBadgeClass("reconcile")).toBe("ui-badge ui-badge--danger");
});
