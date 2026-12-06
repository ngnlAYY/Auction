// 验证 v2 公开/本人挂单投影、全部状态、原因闭集与撤回意愿回执。

import { expect, expectTypeOf, test } from "bun:test";

import * as v from "valibot";

import { decode, struct } from "../../../wire";
import { readFixture, readResponse } from "./consignment-fixture";
import {
  ListingActionV2Schema,
  ListingDetailV2Schema,
  ListingReasonV2Schema,
  ListingStateV2Schema,
  type ListingSummaryV2,
  ListingSummaryV2Schema,
  ListingViewV2Schema,
  OwnedListingPageV2Schema,
  OwnedListingV2Schema,
  PublicListingStateV2Schema,
  type WithdrawListingV2,
  WithdrawListingV2Schema,
  WithdrawReceiptV2Schema,
} from "./listing-v2";

const PUBLIC = "public/consignment-listing-v2-public.json";
const OWNED = "public/consignment-listing-v2-owned.json";
const HELD = "public/consignment-listing-v2-held.json";
const PAGE_V2 = "public/consignment-owned-listings-v2.json";
const HELD_ACCEPTED = "public/consignment-listing-v2-held-accepted.json";
const VIEWS = "public/consignment-listing-views-v2.json";
const WITHDRAWAL = "public/consignment-withdrawal-requested-receipt.json";
const WITHDRAW_CLOSED = "public/consignment-withdraw-closed-receipt.json";
const WITHDRAW_REQUEST = "public/consignment-withdrawal-request-v2.json";
const ENUMS = "public/consignment-enums-v2.json";

const EQUIPMENT = {
  name: "Fixture Oak Staff",
  alt_name: null,
  category: "Staff",
  level: { kind: "assigned", value: 42 },
  tradeable: true,
  stat_groups: [],
  source: "hvdata-equip-v1",
  observed_at: "2026-11-20T18:10:00Z",
} as const;

function record(value: unknown): Record<string, unknown> {
  return value as Record<string, unknown>;
}

test("公开详情只表达 public 状态与购买动作", async () => {
  const { data: detail } = await readResponse(PUBLIC, ListingDetailV2Schema);
  expect(detail.summary).toMatchObject({
    state: "available",
    generation: 1,
    effective_reason: null,
    allowed_actions: [],
    purchasable: false,
  });
  const summary = record(structuredClone(detail.summary));
  for (const state of [
    "deposit_accepted",
    "sale_pending",
    "held_off_market",
    "withdrawal_pending",
  ]) {
    expect(decode(ListingSummaryV2Schema, { ...summary, state }).ok).toBe(false);
  }
  for (const actions of [["admin_delist"], ["release_hold"], ["reprice"]]) {
    expect(decode(ListingSummaryV2Schema, { ...summary, allowed_actions: actions }).ok).toBe(false);
  }
  expect(
    decode(ListingSummaryV2Schema, {
      ...summary,
      allowed_actions: ["purchase", "purchase"],
    }).ok,
  ).toBe(false);
  expect(decode(ListingSummaryV2Schema, { ...summary, generation: null }).ok).toBe(false);
  expect(
    decode(ListingSummaryV2Schema, {
      ...summary,
      level: { kind: "soulbound" },
    }).ok,
  ).toBe(false);
  expect(
    decode(ListingSummaryV2Schema, {
      ...summary,
      listing_id: "00000000-0000-0000-0000-000000000000",
    }).ok,
  ).toBe(false);
});

test("公开购买能力保持布尔，并只在 available 上允许 purchase", async () => {
  const { data: detail } = await readResponse(PUBLIC, ListingDetailV2Schema);
  const summary = record(structuredClone(detail.summary));
  const purchasable = { ...summary, purchasable: true, allowed_actions: ["purchase"] };
  expect(decode(ListingSummaryV2Schema, purchasable).ok).toBe(true);
  expect(
    decode(ListingSummaryV2Schema, {
      ...purchasable,
      state: "awaiting_deposit",
      generation: null,
    }).ok,
  ).toBe(false);
});

test("公开摘要拒绝未知模式和状态、缺失字段及不合规标量", async () => {
  const { data: detail } = await readResponse(PUBLIC, ListingDetailV2Schema);
  const summary = record(structuredClone(detail.summary));
  const { seller_name: _sellerName, ...missingSeller } = summary;
  expect(decode(ListingSummaryV2Schema, missingSeller).ok).toBe(false);
  expect(decode(ListingSummaryV2Schema, Object.values(summary)).ok).toBe(false);
  for (const patch of [
    { version: Number.MAX_SAFE_INTEGER },
    { external_equipment_id: "42".repeat(16) },
    { updated_at: "2024-02-29t18:10:00z" },
    { updated_at: "2026-11-20T18:10:00.123456789+00:00" },
    // 卖家名按账户用户名口径：单行文本，上限 256 字节。
    { seller_name: `${"名".repeat(85)}x` },
  ]) {
    expect(decode(ListingSummaryV2Schema, { ...summary, ...patch }).ok, JSON.stringify(patch)).toBe(
      true,
    );
  }
  for (const patch of [
    { mode: "future_mode" },
    { mode: null },
    // available 只属于寄售件。
    { mode: "direct" },
    { state: "resolving" },
    { world_id: "future_world" },
    { price: "101" },
    { price: 101.5 },
    { price: 1_000_000_001 },
    { version: Number.MAX_SAFE_INTEGER + 1 },
    { external_equipment_id: "0" },
    { external_equipment_id: "042" },
    { external_equipment_id: "1".repeat(33) },
    { external_equipment_id: "42\n" },
    { external_equipment_id: 42 },
    { listing_id: "00000000-0000-4000-8000-00000000000A" },
    { updated_at: "2026-11-20T10:10:00-08:00" },
    { updated_at: "2026-11-20 18:10:00Z" },
    { updated_at: "2026-02-30T18:10:00Z" },
    { updated_at: "2026-11-20T18:10:00Z\n" },
    { seller_name: "x".repeat(257) },
    { seller_name: "" },
    { seller_name: " Seller" },
    { seller_name: "Sel\u2028ler" },
    { purchasable: true },
  ]) {
    expect(decode(ListingSummaryV2Schema, { ...summary, ...patch }).ok, JSON.stringify(patch)).toBe(
      false,
    );
  }
});

test("公开详情要求摘要与安全快照一致", async () => {
  const { data: detail } = await readResponse(PUBLIC, ListingDetailV2Schema);
  expect(
    decode(ListingDetailV2Schema, {
      ...detail,
      equipment: { ...detail.equipment, name: "Fixture Other Staff" },
    }).ok,
  ).toBe(false);
});

test("本人挂单接受 available 与 held_off_market 形状", async () => {
  const { data: available } = await readResponse(OWNED, OwnedListingV2Schema);
  const { data: held } = await readResponse(HELD, OwnedListingV2Schema);
  expect(available).toMatchObject({
    stored_state: "available",
    effective_state: "available",
    allowed_actions: ["reprice", "withdraw"],
    generation: 1,
  });
  expect(held).toMatchObject({
    effective_state: "held_off_market",
    effective_reason: "operations_hold",
    allowed_actions: ["withdraw"],
  });
  const view = record(structuredClone(held.view));
  const heldWire = record(structuredClone(held));
  expect(
    decode(OwnedListingV2Schema, {
      ...heldWire,
      view: { ...view, reason: "quota_blocked", hold_id: null },
      effective_reason: "quota_blocked",
      allowed_actions: ["withdraw", "relist"],
    }).ok,
  ).toBe(true);
  expect(
    decode(OwnedListingV2Schema, {
      ...heldWire,
      allowed_actions: ["withdraw", "relist"],
    }).ok,
  ).toBe(false);
  // 本人视图不带 hold_id：运营止售的 hold_id 为空也合法。
  expect(
    decode(OwnedListingV2Schema, {
      ...heldWire,
      view: { ...view, hold_id: null },
    }).ok,
  ).toBe(true);
  // 只有运营止售（对已接受未取得的件）可以没有处分代，其余原因必须有。
  expect(decode(OwnedListingV2Schema, { ...heldWire, generation: null }).ok).toBe(true);
  expect(
    decode(OwnedListingV2Schema, {
      ...heldWire,
      generation: null,
      view: { ...view, reason: "quota_blocked", hold_id: null },
      effective_reason: "quota_blocked",
      allowed_actions: ["withdraw", "relist"],
    }).ok,
  ).toBe(false);
});

test("seller_ineligible 与 service_disabled 的 held 和 closed 视图都合法", async () => {
  const { data: held } = await readResponse(HELD, OwnedListingV2Schema);
  if (held.view.kind !== "held_off_market") throw new Error("夹具须为 held_off_market");
  const heldWire = record(structuredClone(held));
  for (const reason of ["seller_ineligible", "service_disabled"] as const) {
    expect(
      decode(OwnedListingV2Schema, {
        ...heldWire,
        effective_reason: reason,
        view: {
          kind: "held_off_market",
          equipment: held.view.equipment,
          reason,
          hold_id: null,
        },
      }).ok,
    ).toBe(true);
    expect(
      decode(OwnedListingV2Schema, {
        ...heldWire,
        stored_state: "closed",
        effective_state: "closed",
        effective_reason: reason,
        generation: null,
        allowed_actions: [],
        view: {
          kind: "closed",
          reason,
          equipment: held.view.equipment,
        },
      }).ok,
    ).toBe(true);
  }
});

test("强制终结例外只允许持久态推进到 closed，不能借 held 原因跳过持久状态", async () => {
  const { data: held } = await readResponse(HELD, OwnedListingV2Schema);
  if (held.view.kind !== "held_off_market") throw new Error("夹具须为 held_off_market");
  const heldWire = record(structuredClone(held));
  for (const reason of ["seller_ineligible", "service_disabled"] as const) {
    // 同属 held 闭集的强制终结原因不能把活动持久态直接改写成 held_off_market。
    expect(
      decode(OwnedListingV2Schema, {
        ...heldWire,
        stored_state: "available",
        effective_reason: reason,
        view: {
          kind: "held_off_market",
          equipment: held.view.equipment,
          reason,
          hold_id: null,
        },
      }).ok,
    ).toBe(false);
    // 同一原因推进到 effective closed 仍是合法的强制终结。
    expect(
      decode(OwnedListingV2Schema, {
        ...heldWire,
        stored_state: "available",
        effective_state: "closed",
        effective_reason: reason,
        allowed_actions: [],
        view: { kind: "closed", reason, equipment: held.view.equipment },
      }).ok,
    ).toBe(true);
  }
});

test("本人动作与状态、处分代和有效投影严格一致", async () => {
  const { data: available } = await readResponse(OWNED, OwnedListingV2Schema);
  const wire = record(structuredClone(available));
  for (const allowed_actions of [["purchase"], ["relist"], ["reprice", "reprice"]]) {
    expect(decode(OwnedListingV2Schema, { ...wire, allowed_actions }).ok).toBe(false);
  }
  expect(decode(OwnedListingV2Schema, { ...wire, generation: null }).ok).toBe(false);
  expect(decode(OwnedListingV2Schema, { ...wire, effective_state: "held_off_market" }).ok).toBe(
    false,
  );
  expect(decode(OwnedListingV2Schema, { ...wire, effective_reason: "review" }).ok).toBe(false);
});

test("全部 12 种本人视图按共享夹具解码", async () => {
  const views = await readFixture(VIEWS, v.array(ListingViewV2Schema));
  expect(views.map(({ kind }) => kind)).toEqual([
    "resolving",
    "lookup_failed",
    "ineligible",
    "displayed",
    "awaiting_deposit",
    "deposit_accepted",
    "available",
    "sale_pending",
    "held_off_market",
    "withdrawal_pending",
    "closed",
    "expired",
  ]);
});

test("视图原因必须属于对应闭集", async () => {
  const views = await readFixture(VIEWS, v.array(ListingViewV2Schema));
  const byKind = new Map(views.map((view) => [view.kind, view]));
  for (const [kind, reason] of [
    ["closed", "quota_blocked"],
    ["expired", "sold"],
    ["held_off_market", "sold"],
    ["lookup_failed", "not_tradeable"],
    ["ineligible", "owner_missing"],
  ] as const) {
    const view = record(structuredClone(byKind.get(kind)));
    expect(decode(ListingViewV2Schema, { ...view, reason }).ok).toBe(false);
  }
});

test("held_off_market 七个原因都能解码，hold_id 可空", async () => {
  const { data: held } = await readResponse(HELD, OwnedListingV2Schema);
  const view = record(structuredClone(held.view));
  for (const reason of [
    "unpaid_recovered",
    "paid_returned",
    "seller_ineligible",
    "service_disabled",
    "quota_blocked",
    "operations_hold",
    "review",
  ]) {
    expect(
      decode(ListingViewV2Schema, {
        ...view,
        reason,
        hold_id: reason === "operations_hold" ? "00000000-0000-4000-8000-000000000416" : null,
      }).ok,
    ).toBe(true);
  }
  expect(decode(ListingViewV2Schema, { ...view, hold_id: null }).ok).toBe(true);
});

test("撤回意愿回执携带 L 与 intent ID", async () => {
  const receipt = await readResponse(WITHDRAWAL, WithdrawReceiptV2Schema);
  expect(receipt.data).toMatchObject({
    operation: "withdraw",
    disposition: "withdrawal_requested",
    listing_version: 4,
    state: "deposit_accepted",
    intent_id: "00000000-0000-4000-8000-000000000417",
  });
  for (const state of ["deposit_accepted", "withdrawal_pending", "held_off_market"]) {
    expect(decode(WithdrawReceiptV2Schema, { ...receipt.data, state }).ok).toBe(true);
  }
  for (const state of ["available", "resolving", "closed"]) {
    expect(decode(WithdrawReceiptV2Schema, { ...receipt.data, state }).ok).toBe(false);
  }
  const closed = await readResponse(WITHDRAW_CLOSED, WithdrawReceiptV2Schema);
  expect(closed.data).toMatchObject({ disposition: "closed", state: "closed" });
  for (const state of ["available", "awaiting_deposit", "withdrawal_pending"]) {
    expect(decode(WithdrawReceiptV2Schema, { ...closed.data, state }).ok).toBe(false);
  }
  expect(
    decode(WithdrawReceiptV2Schema, {
      ...closed.data,
      intent_id: "00000000-0000-4000-8000-000000000417",
    }).ok,
  ).toBe(false);
});

test("撤回回执必须携带固定 schema 2", async () => {
  for (const file of [WITHDRAWAL, WITHDRAW_CLOSED]) {
    const { data } = await readResponse(file, WithdrawReceiptV2Schema);
    for (const schemaVersion of [1, 3]) {
      expect(decode(WithdrawReceiptV2Schema, { ...data, schema_version: schemaVersion }).ok).toBe(
        false,
      );
    }
    const missing = record(structuredClone(data));
    delete missing.schema_version;
    expect(decode(WithdrawReceiptV2Schema, missing).ok).toBe(false);
  }
});

test("v2 撤回请求强制 UUIDv4 与正版本", async () => {
  expectTypeOf<v.InferOutput<typeof WithdrawListingV2Schema>>().toEqualTypeOf<WithdrawListingV2>();
  const request = await readFixture(WITHDRAW_REQUEST, WithdrawListingV2Schema);
  expect(request.expected_version).toBe(4);
  for (const command_id of [
    "00000000-0000-5000-8000-000000000001",
    "00000000-0000-0000-8000-000000000001",
    "00000000-0000-4000-8000-00000000000A",
  ]) {
    expect(decode(WithdrawListingV2Schema, { ...request, command_id }).ok).toBe(false);
  }
  for (const expected_version of [0, -1, 1.5, "4"]) {
    expect(decode(WithdrawListingV2Schema, { ...request, expected_version }).ok).toBe(false);
  }
});

test("挂单相关枚举与共享夹具逐字一致", async () => {
  const enums = await readFixture(
    ENUMS,
    struct({
      listing_states: v.array(v.string()),
      public_listing_states: v.array(v.string()),
      listing_reasons: v.array(v.string()),
      hold_reasons: v.array(v.string()),
      listing_actions: v.array(v.string()),
    }),
  );
  for (const value of enums.listing_states) {
    expect(v.is(ListingStateV2Schema, value)).toBe(true);
  }
  for (const value of enums.public_listing_states) {
    expect(v.is(PublicListingStateV2Schema, value)).toBe(true);
  }
  for (const value of enums.listing_reasons) {
    expect(v.is(ListingReasonV2Schema, value)).toBe(true);
  }
  for (const value of enums.hold_reasons) {
    expect(v.is(ListingReasonV2Schema, value)).toBe(true);
  }
  for (const value of enums.listing_actions) {
    expect(v.is(ListingActionV2Schema, value)).toBe(true);
  }
});

test("公开快照字段白名单与安全 DTO 一致", () => {
  expectTypeOf<keyof ListingSummaryV2>().toEqualTypeOf<
    | "listing_id"
    | "version"
    | "mode"
    | "state"
    | "world_id"
    | "external_equipment_id"
    | "name"
    | "category"
    | "level"
    | "price"
    | "seller_name"
    | "seller_verified"
    | "updated_at"
    | "expires_at"
    | "generation"
    | "effective_reason"
    | "allowed_actions"
    | "purchasable"
    | "note"
    | "allow_offers"
  >();
  expect(Object.keys(record(EQUIPMENT)).sort()).toEqual(
    [
      "alt_name",
      "category",
      "level",
      "name",
      "observed_at",
      "source",
      "stat_groups",
      "tradeable",
    ].sort(),
  );
});

test("本人 v2 列表含代管态，服务端只宣告可执行的动作", async () => {
  const { data: page } = await readResponse(PAGE_V2, OwnedListingPageV2Schema);
  expect(
    page.items.map(({ effective_state, generation, allowed_actions }) => [
      effective_state,
      generation,
      allowed_actions,
    ]),
  ).toEqual([
    ["available", 1, ["withdraw"]],
    ["held_off_market", 1, ["withdraw"]],
    ["deposit_accepted", null, ["withdraw"]],
  ]);
});

test("对已接受件设止售或解除转复核后没有处分代，其余原因与 available 仍须有代", async () => {
  const { data: held } = await readResponse(HELD_ACCEPTED, OwnedListingV2Schema);
  expect(held).toMatchObject({ effective_state: "held_off_market", generation: null });
  if (held.view.kind !== "held_off_market") throw new Error("夹具须为 held_off_market");
  expect(
    decode(OwnedListingV2Schema, {
      ...held,
      effective_reason: "review",
      allowed_actions: [],
      view: { ...held.view, reason: "review" },
    }).ok,
  ).toBe(true);
  expect(
    decode(OwnedListingV2Schema, {
      ...held,
      effective_reason: "quota_blocked",
      view: { ...held.view, reason: "quota_blocked" },
    }).ok,
  ).toBe(false);
  const { data: page } = await readResponse(PAGE_V2, OwnedListingPageV2Schema);
  const available = page.items[0];
  if (!available) throw new Error("夹具须有 available 项");
  expect(decode(OwnedListingV2Schema, { ...available, generation: null }).ok).toBe(false);
});
