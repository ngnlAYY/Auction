// 验证运营寄售碰撞记录与下架的线协议。

import { expect, expectTypeOf, test } from "bun:test";

import * as v from "valibot";

import { decode, struct } from "../../../wire";
import { CommandReceiptSchema } from "../../public/consignment";
import { readFixture, readResponse } from "../../public/consignment/consignment-fixture";
import { type AdminDelistListing, AdminDelistListingSchema, ListingAuctionConflictSchema } from ".";

const DETAIL = "admin/consignment-listing-detail.json";
const DELIST = "admin/consignment-delist-request.json";

// 明显的模拟链接，仅用于验证写入和响应都拒绝运营说明中的装备路径。
const EQUIPMENT_LINK = "https://example.invalid/EQUIP/42/0000000000";

test("拍卖碰撞记录拒绝多余字段与缺失的检测时间", async () => {
  const { data: detail } = await readResponse(
    DETAIL,
    struct({ conflicts: v.array(ListingAuctionConflictSchema) }),
  );
  const [conflict] = detail.conflicts;
  if (!conflict) throw new Error("运营详情样本须有关联拍卖");
  expect(
    decode(ListingAuctionConflictSchema, { ...conflict, equipment_url: "fixture-only" }).ok,
  ).toBe(false);
  expect(decode(ListingAuctionConflictSchema, { ...conflict, detected_at: null }).ok).toBe(false);
});

test("运营下架请求和已关闭回执夹具对齐", async () => {
  expectTypeOf<
    v.InferOutput<typeof AdminDelistListingSchema>
  >().toEqualTypeOf<AdminDelistListing>();
  const request = await readFixture(DELIST, AdminDelistListingSchema);
  const { data: receipt } = await readResponse(
    "admin/consignment-delist-receipt.json",
    CommandReceiptSchema,
  );
  expect(receipt).toMatchObject({
    command_id: request.command_id,
    operation: "admin_delist",
    disposition: "closed",
    state: "closed",
    price: 101,
  });
});

function readReasonCases() {
  return readFixture(
    "admin/consignment-delist-reason-cases.json",
    v.array(v.tuple([v.string(), v.string(), v.boolean()])),
  );
}

test("下架请求筛查已知凭据形态及 Unicode 行分隔符", async () => {
  const cases = await readReasonCases();
  const request = await readFixture(DELIST, AdminDelistListingSchema);
  for (const [label, reason, accepted] of cases) {
    expect(decode(AdminDelistListingSchema, { ...request, reason }).ok, label).toBe(accepted);
  }
});

test("运营下架请求拒绝错误版本、非规范说明、装备链接和额外键", async () => {
  const request = await readFixture(DELIST, AdminDelistListingSchema);
  expect(decode(AdminDelistListingSchema, { ...request, reason: `${"装".repeat(85)}a` }).ok).toBe(
    true,
  );
  for (const reason of [
    null,
    "",
    " Fixture reason",
    "Fixture\nreason",
    "装".repeat(86),
    EQUIPMENT_LINK,
  ]) {
    expect(decode(AdminDelistListingSchema, { ...request, reason }).ok).toBe(false);
  }
  expect(decode(AdminDelistListingSchema, { ...request, expected_version: 1.5 }).ok).toBe(false);
  expect(decode(AdminDelistListingSchema, { ...request, seller_user_id: "fixture-only" }).ok).toBe(
    false,
  );
});

test("下架说明只按 ASCII 大小写折叠，并拒绝本项目自身的前缀凭据形态", async () => {
  const request = await readFixture(DELIST, AdminDelistListingSchema);
  // 非 ASCII 的 dotless i 不属于 ASCII 片段，Rust 的 ASCII 大小写折叠不认它。
  expect(decode(AdminDelistListingSchema, { ...request, reason: "请复核 /equıp/ 片段" }).ok).toBe(
    true,
  );
  // 46 字节且带本项目前缀的形态与 43 字节裸主体同样拒绝；其他前缀不误伤。
  for (const prefix of ["C1-", "R1-", "S1-"]) {
    expect(
      decode(AdminDelistListingSchema, { ...request, reason: `${prefix}${"A".repeat(43)}` }).ok,
    ).toBe(false);
  }
  expect(decode(AdminDelistListingSchema, { ...request, reason: `XY-${"A".repeat(43)}` }).ok).toBe(
    true,
  );
});
