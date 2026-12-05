// 装备属性的展示排序与数值格式：基础值按最短十进制显示且不用科学计数法，roll 百分比四舍五入到一位小数。

import type { PublicEquipmentStatResponse } from "@auction/contracts/dto/public/catalog/lot";
import { compareText } from "@auction/web-shared/text";

interface StatRow {
  readonly name: string;
  readonly value: string;
}
export function statRows(stats: Record<string, PublicEquipmentStatResponse>): StatRow[] {
  return Object.entries(stats)
    .sort(([left], [right]) => compareText(left, right))
    .map(([name, stat]) => ({
      name,
      value: statValueLabel(stat.value, stat.base, stat.roll),
    }));
}
/** 属性值后附带括号里的 roll：游戏给出的 0–200 基础值与对应的百分比，如 `+109.1(195/97.5%)`。
 * 没有 roll 的属性（元素伤害、元素减伤等）只显示数值；只有其中一项时括号里只放那一项。
 * 两个数都来自服务端投影，这里不互相换算；百分比保留一位小数，整数不带小数位。 */
export function statValueLabel(
  value: string,
  base: number | null | undefined,
  roll: number | null | undefined,
): string {
  const rollLabel = roll == null ? null : `${plainNumber(roundTenthsAwayFromZero(roll))}%`;
  if (base != null && rollLabel !== null) {
    return `${value}(${plainNumber(base)}/${rollLabel})`;
  }
  if (base != null) {
    return `${value}(${plainNumber(base)})`;
  }
  if (rollLabel !== null) {
    return `${value}(${rollLabel})`;
  }
  return value;
}

/** 最短十进制写法，不用科学计数法：`String` 在 0 < |x| < 1e-6 与 |x| ≥ 1e21 时给出指数形式，这里按位展开。 */
function plainNumber(value: number): string {
  const text = String(value);
  const exponentAt = text.indexOf("e");
  if (exponentAt < 0) {
    return text;
  }
  const sign = text.startsWith("-") ? "-" : "";
  const digits = text.slice(sign.length, exponentAt).replace(".", "");
  const exponent = Number(text.slice(exponentAt + 1));
  return exponent < 0
    ? `${sign}0.${"0".repeat(-exponent - 1)}${digits}`
    : `${sign}${digits}${"0".repeat(exponent + 1 - digits.length)}`;
}

/** 按绝对值四舍五入到十分位，恰好半时远离零。 */
function roundTenthsAwayFromZero(value: number): number {
  const tenths = Math.round(Math.abs(value) * 10) / 10;
  return value < 0 ? -tenths : tenths;
}
