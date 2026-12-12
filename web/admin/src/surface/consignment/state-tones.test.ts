// 回归：挂单与订单的每个状态都有徽标语气，失败类状态为 danger，不再落到绿色或灰色。

import { expect, test } from "bun:test";

import { ListingStateV2Schema } from "@auction/contracts/dto/public/consignment/listing-v2";
import { OrderStateV2Schema } from "@auction/contracts/dto/public/consignment/order-v2";

import { listingStateBadgeClass, listingStateTone } from "./labels";
import { orderStateBadgeClass, orderStateTone } from "./order-labels";

const TONES = ["ok", "info", "warn", "danger", "neutral"];

test("每个挂单状态都有合法语气", () => {
  for (const state of ListingStateV2Schema.options) {
    expect(TONES, state).toContain(listingStateTone(state));
  }
  expect(listingStateTone("rejected")).toBe("danger");
  expect(listingStateTone("displayed")).toBe("ok");
  expect(listingStateTone("awaiting_deposit")).toBe("warn");
  expect(listingStateBadgeClass("rejected")).toBe("ui-badge ui-badge--danger");
  expect(listingStateBadgeClass("closed")).toBe("ui-badge");
});

test("每个订单状态都有合法语气", () => {
  for (const state of OrderStateV2Schema.options) {
    expect(TONES, state).toContain(orderStateTone(state));
  }
  expect(orderStateTone("reconcile")).toBe("danger");
  expect(orderStateTone("completed")).toBe("ok");
  expect(orderStateBadgeClass("cancelled")).toBe("ui-badge");
});
