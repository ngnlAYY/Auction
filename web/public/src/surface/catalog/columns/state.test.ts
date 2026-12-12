// 目录列位集与布局的可见性语义：全选、取消全选和跨布局偏好。

import { expect, test } from "bun:test";

const {
  countBits,
  parseColumnBits,
  catalogLayoutColumns,
  catalogVisibilityContains,
  catalogVisibilityDefault,
  catalogVisibilityVisibleCount,
  catalogVisibilityWithAllColumns,
  catalogVisibilityWithColumn,
  catalogVisibilityWithOnlyItem,
} = await import("./state");

test("select_all_shows_every_column_of_the_layout：全选显示布局的全部列", () => {
  const all = catalogVisibilityWithAllColumns(catalogVisibilityDefault(), "live");
  expect(catalogVisibilityContains(all, "group")).toBe(true);
  expect(catalogVisibilityVisibleCount(all, "live")).toBe(catalogLayoutColumns("live").length);
});

test("clearing_select_all_keeps_only_the_item_column：取消全选只保留装备列", () => {
  const all = catalogVisibilityWithAllColumns(catalogVisibilityDefault(), "live");
  const cleared = catalogVisibilityWithOnlyItem(all, "live");
  expect(catalogVisibilityVisibleCount(cleared, "live")).toBe(1);
  expect(catalogVisibilityContains(cleared, "item")).toBe(true);
  // 目录始终至少保留一列：最后一列不能再被隐藏。
  expect(catalogVisibilityWithColumn(cleared, "live", "item", false)).toEqual(cleared);
});

test("clearing_select_all_preserves_columns_outside_the_layout：取消全选保留布局之外的列", () => {
  // 预览布局没有“下次最低价”列；在预览里取消全选不能丢掉竞价布局对它的偏好。
  const all = catalogVisibilityWithAllColumns(catalogVisibilityDefault(), "live");
  const cleared = catalogVisibilityWithOnlyItem(all, "preview");
  expect(catalogVisibilityContains(cleared, "next_bid")).toBe(true);
  expect(catalogVisibilityVisibleCount(cleared, "preview")).toBe(1);
});

test("parse_column_bits_accepts_only_strict_decimal_within_the_length：位集只接受长度内的严格十进制", () => {
  const cases: readonly [string, number, number | null][] = [
    ["1", 3, 1],
    ["511", 3, 511],
    ["5111", 3, null],
    ["", 3, null],
    ["0", 3, null],
    ["01", 3, null],
    [" 5", 3, null],
    ["5\n", 3, null],
    ["+5", 3, null],
    ["1e2", 3, null],
    ["５", 3, null],
  ];
  for (const [value, maxLength, expected] of cases) {
    expect(parseColumnBits(value, maxLength), JSON.stringify(value)).toBe(expected);
  }
  expect(countBits(0b1010_0110)).toBe(4);
});

test("live_layout_gives_remaining_enough_width：竞价布局的剩余时间列权重不低于 10", () => {
  const weights = new Map(catalogLayoutColumns("live"));
  // 桌面固定表格布局下，7% 的权重（旧值）会让“2d 01:43:09”被截成省略号。
  expect(weights.get("remaining")).toBeGreaterThanOrEqual(10);
  expect(weights.get("item")).toBeGreaterThanOrEqual(20);
});
