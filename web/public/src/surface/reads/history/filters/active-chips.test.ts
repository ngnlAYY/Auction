// 已应用筛选标签条的格式化与边界回显回归测试。

import { expect, test } from "bun:test";

import { priceHistoryQueryDefault } from "../../../../api/model";
import { worldLabel } from "../../../board/world";
import { activeHistoryFilterChips } from "./active-chips";

test("仅在查询有效时生成已应用标签，并按月界与价格单位格式化", () => {
  const query = {
    ...priceHistoryQueryDefault(),
    world: "isekai",
    name: "Phase Robe",
    from: "2026-02-01",
    to: "2026-02-28",
    minPrice: "150000",
    maxPrice: "2500000",
    buyer: "Alice",
    seller: "Bob",
  };
  expect(activeHistoryFilterChips(query, false)).toEqual([]);
  expect(activeHistoryFilterChips(priceHistoryQueryDefault(), true)).toEqual([]);
  expect(activeHistoryFilterChips({ ...priceHistoryQueryDefault(), world: "all" }, true)).toEqual(
    [],
  );

  const chips = activeHistoryFilterChips(query, true);
  expect(chips.map((chip) => [chip.paramKey, chip.value])).toEqual([
    ["world", worldLabel("isekai")],
    ["name", "Phase Robe"],
    ["from", "2026-02"],
    ["to", "2026-02"],
    ["min_price", "150K"],
    ["max_price", "2.5M"],
    ["buyer", "Alice"],
    ["seller", "Bob"],
  ]);

  // 深链里的非月初/非月末精确日期原样保留。
  const exactDates = activeHistoryFilterChips(
    { ...priceHistoryQueryDefault(), from: "2026-02-10", to: "2026-02-20", minPrice: "500" },
    true,
  );
  expect(exactDates.map((chip) => [chip.paramKey, chip.value])).toEqual([
    ["from", "2026-02-10"],
    ["to", "2026-02-20"],
    ["min_price", "500c"],
  ]);
});
