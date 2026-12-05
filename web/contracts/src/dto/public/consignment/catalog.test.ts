// 验证寄售分页外壳与装备白名单的线协议。

import { expect, expectTypeOf, test } from "bun:test";

import { decode } from "../../../wire";
import {
  EquipmentLevelSchema,
  type EquipmentStat,
  type EquipmentStatGroup,
  EquipmentStatGroupSchema,
  EquipmentStatSchema,
  type EquipmentView,
  EquipmentViewSchema,
} from "./catalog";
import { ListingSummaryV2PageSchema } from "./catalog-v2";
import { readResponse } from "./consignment-fixture";
import { ListingDetailV2Schema } from "./listing-v2";

const DETAIL = "public/consignment-listing-v2-public.json";
const PAGE = "public/consignment-listings-v2.json";

async function readEquipment() {
  return (await readResponse(DETAIL, ListingDetailV2Schema)).data.equipment;
}

test("分页允许空页及偏移上界，拒绝越界和非安全整数", () => {
  const page = { items: [], total: Number.MAX_SAFE_INTEGER, page: 10_001, page_size: 1 };
  expect(decode(ListingSummaryV2PageSchema, page)).toEqual({ ok: true, value: page });
  expect(decode(ListingSummaryV2PageSchema, { ...page, page: 1, page_size: 37 }).ok).toBe(true);
  for (const patch of [
    { total: -1 },
    { total: Number.MAX_SAFE_INTEGER + 1 },
    { page: 0 },
    { page: 10_002 },
    { page: 1.5 },
    { page_size: 0 },
    { page: 1, page_size: 201 },
    { items: {} },
  ]) {
    expect(
      decode(ListingSummaryV2PageSchema, { ...page, ...patch }).ok,
      JSON.stringify(patch),
    ).toBe(false);
  }
});

test("分页条数及总数必须与本页位置一致", async () => {
  const { data } = await readResponse(PAGE, ListingSummaryV2PageSchema);
  const [item] = data.items;
  if (!item) throw new Error("公开目录夹具须有条目");
  // 同页两条、页长 37：第 2 页的偏移加条数恰为 39。
  const page = { ...data, items: [item, item], total: 2, page_size: 37 };
  expect(decode(ListingSummaryV2PageSchema, page).ok).toBe(true);
  expect(decode(ListingSummaryV2PageSchema, { ...page, page_size: 1 }).ok).toBe(false);
  expect(decode(ListingSummaryV2PageSchema, { ...page, total: 0 }).ok).toBe(false);
  expect(decode(ListingSummaryV2PageSchema, { ...page, page: 2 }).ok).toBe(false);
  expect(decode(ListingSummaryV2PageSchema, { ...page, page: 2, total: 39 }).ok).toBe(true);
  expect(decode(ListingSummaryV2PageSchema, { ...page, page: 2, items: [] }).ok).toBe(true);
  expect(decode(ListingSummaryV2PageSchema, { ...page, total: 0, items: [] }).ok).toBe(true);
});

test("装备等级按形态封闭，属性验类型及字节和数值边界", async () => {
  const equipment = await readEquipment();
  const { alt_name: _altName, ...missingAltName } = equipment;
  const stat = { name: "Fixture stat", value: 12.5, base: null };
  expect(decode(EquipmentLevelSchema, { kind: "unassigned" }).ok).toBe(true);
  for (const level of [
    { kind: "assigned", value: 0 },
    { kind: "assigned", value: 100_001 },
    { kind: "assigned", value: "42" },
    { kind: "assigned", value: 42.5 },
    { kind: "assigned" },
    { kind: "unassigned", value: 42 },
    { kind: "soulbound", value: null },
    { kind: "future_level" },
  ]) {
    expect(decode(EquipmentLevelSchema, level).ok, JSON.stringify(level)).toBe(false);
  }
  for (const [value, base] of [
    [12.5, 10.25],
    [-2.5, null],
  ] as const) {
    expect(decode(EquipmentStatSchema, { ...stat, value, base })).toEqual({
      ok: true,
      value: { ...stat, value, base },
    });
  }
  expect(decode(EquipmentStatSchema, { name: stat.name, value: stat.value }).ok).toBe(false);
  for (const value of [1_000_000_001, Number.POSITIVE_INFINITY, "12.5", null]) {
    expect(decode(EquipmentStatSchema, { ...stat, value }).ok, String(value)).toBe(false);
  }
  expect(decode(EquipmentStatGroupSchema, { name: "Fixture group", stats: stat }).ok).toBe(false);
  expect(decode(EquipmentViewSchema, missingAltName).ok).toBe(false);
  for (const alt_name of [null, "合成测试橡木杖"]) {
    expect(decode(EquipmentViewSchema, { ...equipment, alt_name }).ok).toBe(true);
  }
  expect(decode(EquipmentViewSchema, { ...equipment, name: `${"装".repeat(170)}ab` }).ok).toBe(
    true,
  );
  for (const patch of [
    { name: "装".repeat(171) },
    { name: " Fixture equipment" },
    { category: "Cloth\nFixture" },
    { source: "upstream-raw" },
    { level: { kind: "soulbound" }, tradeable: true },
  ]) {
    expect(decode(EquipmentViewSchema, { ...equipment, ...patch }).ok, JSON.stringify(patch)).toBe(
      false,
    );
  }
});

test("装备 DTO 类型精确限定白名单字段", () => {
  expectTypeOf<keyof EquipmentView>().toEqualTypeOf<
    | "name"
    | "alt_name"
    | "category"
    | "level"
    | "tradeable"
    | "stat_groups"
    | "source"
    | "observed_at"
  >();
  expectTypeOf<keyof EquipmentStat>().toEqualTypeOf<"name" | "value" | "base">();
  expectTypeOf<keyof EquipmentStatGroup>().toEqualTypeOf<"name" | "stats">();
});

test("装备属性及属性分组拒绝额外凭据字段", async () => {
  const equipment = await readEquipment();
  const [group] = equipment.stat_groups;
  const stat = group?.stats[0];
  if (!group || !stat) throw new Error("公开详情夹具须包含装备属性");
  expect(decode(EquipmentStatSchema, { ...stat, key: "fixture-only" }).ok).toBe(false);
  expect(decode(EquipmentStatGroupSchema, { ...group, equipment_url: "fixture-only" }).ok).toBe(
    false,
  );
});
