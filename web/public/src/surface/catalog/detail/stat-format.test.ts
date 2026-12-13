// 装备属性值的基础值与 roll 百分比格式。

import { expect, test } from "bun:test";
import { parseJson } from "@auction/web-shared/net/wire";
import { ok } from "@auction/web-shared/result";
import { formatOneDecimal } from "@auction/web-shared/text";
import { decodeLotDetail } from "../../../api/decoder/lot";
import { LOT_ID, lotDetailReceipt } from "../../commands/competition-fixture.test";

const { statValueLabel, statRows, splitStatValue } = await import("./stat-format");

test("stat_values_carry_base_and_roll_percent_in_parentheses：属性值在括号里带基础值与 roll 百分比", () => {
  expect(statValueLabel("+109.1", 195.0, 97.5)).toBe("+109.1(195/97.5%)");
  expect(statValueLabel("+1985", 200.0, 100.0)).toBe("+1985(200/100%)");
  // 基础值不是整数时原样保留小数；百分比只保留一位小数。
  expect(statValueLabel("+0.35", 179.5, 89.75)).toBe("+0.35(179.5/89.8%)");
  // 只有其中一项时括号里只放那一项，不留下悬空的斜杠。
  expect(statValueLabel("+0.25", 180.0, null)).toBe("+0.25(180)");
  expect(statValueLabel("+0.25", null, 90.0)).toBe("+0.25(90%)");
  // 没有 roll 的属性只显示数值，不出现空括号。
  expect(statValueLabel("+28.75", null, null)).toBe("+28.75");
  // 极小或极大的数值按位展开，不出现科学计数法。
  expect(statValueLabel("+1", 1e-7, null)).toBe("+1(0.0000001)");
  expect(statValueLabel("+1", 1.5e-7, null)).toBe("+1(0.00000015)");
  expect(statValueLabel("+1", 1e21, null)).toBe("+1(1000000000000000000000)");
  expect(statValueLabel("+1", -1.2345e25, 1e21)).toBe(
    "+1(-12345000000000000000000000/1000000000000000000000%)",
  );
});

test.each([
  ["-0.0", "0", "0.0"],
  ["-0.1", "-0.1", "-0.1"],
  ["0.0", "0", "0.0"],
] as const)("装备详情从原始 wire 显示属性与平均 roll（%s）", async (token, roll, average) => {
  const body = (await lotDetailReceipt(LOT_ID).text())
    .replace('"avg_roll":70', `"avg_roll":${token}`)
    .replace('"stats":{}', `"stats":{"Test":{"value":"+1","base":169.99,"roll":${token}}}`);
  const payload = parseJson(body);
  if (!payload.ok) throw new Error("测试详情不是 JSON");
  const detail = decodeLotDetail(
    {
      status: 200,
      statusText: "OK",
      headers: new Headers(),
      text: () => body,
      body: new TextEncoder().encode(body),
      json: () => ok(payload.value),
    },
    null,
    LOT_ID,
  );
  if (!detail.ok || detail.value.projection_kind !== "live" || detail.value.lot == null) {
    throw new Error("测试详情没有通过生产解码器");
  }
  const equipment = detail.value.lot.equipment;
  expect(statRows(equipment.stats)).toEqual([{ name: "Test", value: `+1(169.99/${roll}%)` }]);
  expect(formatOneDecimal(equipment.avg_roll ?? 1)).toBe(average);
});

test("split_stat_value：括号部分单独成段，无括号时不拆", () => {
  expect(splitStatValue("+70.36(199/96.7%)")).toEqual({ main: "+70.36", detail: "(199/96.7%)" });
  expect(splitStatValue("+28.75")).toEqual({ main: "+28.75", detail: null });
  expect(splitStatValue("(5)")).toEqual({ main: "(5)", detail: null });
});
