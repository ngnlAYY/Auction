// 验证免登录登记进度与凭命令 ID 查询结果的线协议。

import { expect, test } from "bun:test";

import { decode } from "../../../wire";
import { StoredCommandResultSchema } from "./commands";
import { readResponse } from "./consignment-fixture";
import { DirectCommandResultSchema, DirectListingProgressSchema } from "./direct";

const ACCEPTED = "public/consignment-command-result.json";
/** 与已受理夹具回执中的 listing_id 相同。 */
const PROGRESS = {
  listing_id: "00000000-0000-4000-8000-000000000001",
  version: 1,
  effective_state: "resolving",
  effective_reason: null,
  expires_at: "2026-11-21T18:00:00Z",
};

test("免登录挂单进度的终态原因只能指向其固定终态，且不出现寄售专属状态", () => {
  for (const [effective_state, effective_reason, accepted] of [
    ["closed", "seller_cancelled", true],
    ["closed", "season_closed", true],
    ["expired", "lookup_deadline", true],
    ["rejected", "not_tradeable", true],
    ["expired", "seller_cancelled", false],
    ["expired", "season_closed", false],
    ["closed", "sold", false],
    ["resolving", "service_disabled", false],
    ["awaiting_deposit", null, false],
  ] as const) {
    expect(
      decode(DirectListingProgressSchema, { ...PROGRESS, effective_state, effective_reason }).ok,
      `${effective_state}/${effective_reason}`,
    ).toBe(accepted);
  }
});

test("免登录命令结果只在已登记时带挂单，且挂单必须是回执定位的那一个", async () => {
  const { data: result } = await readResponse(ACCEPTED, StoredCommandResultSchema);
  expect(decode(DirectCommandResultSchema, { result, listing: PROGRESS }).ok).toBe(true);
  for (const [label, listing] of [
    [
      "挂单不是回执定位的那一个",
      { ...PROGRESS, listing_id: "00000000-0000-4000-8000-000000000002" },
    ],
    ["已登记却没有挂单", null],
  ] as const) {
    expect(decode(DirectCommandResultSchema, { result, listing }).ok, label).toBe(false);
  }
});
