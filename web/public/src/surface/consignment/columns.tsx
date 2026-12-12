// 寄售目录列设置：9 列闭集身份、权重归一化、浏览器本地偏好与弹出设置面板。
// 只控制本地列的显隐与比例，不修改目录查询、URL 或任何交易状态。

import { getItem, setItem } from "@auction/web-shared/platform/storage";
import type { Cell } from "@auction/web-shared/reactive/cell";
import { unreachable } from "@auction/web-shared/result";
import { t } from "@auction/web-shared/ui/i18n";
import type { JSX } from "@solidjs/web";

import { ColumnsMenu } from "../catalog/columns";
import { countBits, parseColumnBits } from "../catalog/columns/state";

/** 寄售目录表格的 9 个固定列身份；位序属于 v1 本地偏好格式，不可重排。 */
export type ConsignmentColumn =
  | "item"
  | "category"
  | "level"
  | "world"
  | "mode"
  | "seller"
  | "price"
  | "status"
  | "actions";

/** 寄售列显隐位集；只在 `consignment*` 列偏好函数之间传递。 */
export interface ConsignmentColumnVisibility {
  readonly bits: number;
}

const CONSIGNMENT_COLUMNS: readonly (readonly [ConsignmentColumn, number])[] = [
  ["item", 21],
  ["category", 8],
  ["level", 7],
  ["world", 7],
  ["mode", 13],
  ["seller", 11],
  ["price", 12],
  ["status", 15],
  ["actions", 8],
];

const COLUMN_IDS = CONSIGNMENT_COLUMNS.map(([column]) => column);

const COLUMN_BITS: Readonly<Record<ConsignmentColumn, number>> = {
  item: 1 << 0,
  category: 1 << 1,
  level: 1 << 2,
  world: 1 << 3,
  mode: 1 << 4,
  seller: 1 << 5,
  price: 1 << 6,
  status: 1 << 7,
  actions: 1 << 8,
};

const ALL_COLUMNS = 0b1_1111_1111;
const STORAGE_KEY = "hv.public.consignment-columns.v1";

/** 默认全部 9 列可见，保证首次进入与既有表格视图一致。 */
export function consignmentColumnsDefault(): ConsignmentColumnVisibility {
  return { bits: ALL_COLUMNS };
}

/** 读取本地列偏好；缺失或格式非法时回退默认全部可见。 */
export function consignmentColumnsLoad(): ConsignmentColumnVisibility {
  const stored = getItem(STORAGE_KEY);
  return stored === null
    ? consignmentColumnsDefault()
    : (fromStored(stored) ?? consignmentColumnsDefault());
}

/** 将列偏好持久化到浏览器存储；写入失败时保留当前内存状态。 */
export function consignmentColumnsSave(visibility: ConsignmentColumnVisibility): void {
  setItem(STORAGE_KEY, effectiveVisibility(visibility).bits.toString());
}

function fromStored(value: string): ConsignmentColumnVisibility | null {
  const bits = parseColumnBits(value, 3);
  if (bits === null || (bits & ~ALL_COLUMNS) !== 0) {
    return null;
  }
  // 装备列不可隐藏；旧值或手动改动若未含 item 位，则兜底保留 item。
  return { bits: bits | COLUMN_BITS.item };
}

function effectiveVisibility(visibility: ConsignmentColumnVisibility): ConsignmentColumnVisibility {
  const masked = visibility.bits & ALL_COLUMNS;
  if (masked === 0) {
    return withBits(COLUMN_BITS.item, visibility);
  }
  if ((masked & COLUMN_BITS.item) === 0) {
    return withBits(masked | COLUMN_BITS.item, visibility);
  }
  return masked === visibility.bits ? visibility : { bits: masked };
}

function withBits(
  bits: number,
  original: ConsignmentColumnVisibility,
): ConsignmentColumnVisibility {
  return bits === original.bits ? original : { bits };
}

/** 判断指定列在当前偏好下是否可见。 */
export function consignmentColumnVisible(
  visibility: ConsignmentColumnVisibility,
  column: ConsignmentColumn,
): boolean {
  return (effectiveVisibility(visibility).bits & COLUMN_BITS[column]) !== 0;
}

/** 统计当前可见列数量（至少为 1）。 */
export function consignmentColumnsVisibleCount(visibility: ConsignmentColumnVisibility): number {
  return countBits(effectiveVisibility(visibility).bits);
}

/** 切换单列可见性；`item` 列与最后一列不允许被取消。 */
export function consignmentColumnsWithColumn(
  visibility: ConsignmentColumnVisibility,
  column: ConsignmentColumn,
  shown: boolean,
): ConsignmentColumnVisibility {
  const current = effectiveVisibility(visibility);
  if (column === "item" && !shown) {
    return current;
  }
  const bit = COLUMN_BITS[column];
  if (
    consignmentColumnVisible(current, column) === shown ||
    (!shown && consignmentColumnsVisibleCount(current) === 1)
  ) {
    return current;
  }
  return withBits(shown ? current.bits | bit : current.bits & ~bit, current);
}

/** 全部显示 9 列。 */
export function consignmentColumnsWithAll(
  visibility: ConsignmentColumnVisibility,
): ConsignmentColumnVisibility {
  return withBits(ALL_COLUMNS, visibility);
}

/** 取消全选时仅保留装备列，保证表格至少有一列可见。 */
export function consignmentColumnsWithOnlyItem(
  visibility: ConsignmentColumnVisibility,
): ConsignmentColumnVisibility {
  return withBits(COLUMN_BITS.item, visibility);
}

/** 返回当前可见列的归一化整数百分比数组（总和固定为 100）。 */
export function consignmentVisibleWidths(visibility: ConsignmentColumnVisibility): number[] {
  const visible = effectiveVisibility(visibility);
  const activeWeights: number[] = [];
  for (const [column, width] of CONSIGNMENT_COLUMNS) {
    if ((visible.bits & COLUMN_BITS[column]) !== 0) {
      activeWeights.push(width);
    }
  }
  const totalWeight = activeWeights.reduce((sum, weight) => sum + weight, 0);
  if (totalWeight <= 0 || activeWeights.length === 0) {
    return [100];
  }
  const scaled = activeWeights.map((weight, index) => {
    const exact = (weight * 100) / totalWeight;
    const floored = Math.max(1, Math.floor(exact));
    return { index, floored, remainder: exact - Math.floor(exact) };
  });
  let sum = scaled.reduce((acc, entry) => acc + entry.floored, 0);
  if (sum < 100) {
    const byRemainder = [...scaled].sort((a, b) => b.remainder - a.remainder || a.index - b.index);
    let cursor = 0;
    while (sum < 100 && byRemainder.length > 0) {
      const target = byRemainder[cursor % byRemainder.length];
      if (target !== undefined) {
        target.floored += 1;
        sum += 1;
      }
      cursor += 1;
    }
  } else if (sum > 100) {
    const byRemainder = [...scaled].sort((a, b) => a.remainder - b.remainder || b.index - a.index);
    let cursor = 0;
    while (sum > 100) {
      const target = byRemainder.find((entry) => entry.floored > 1);
      if (target === undefined) break;
      target.floored -= 1;
      sum -= 1;
      cursor += 1;
      if (cursor > scaled.length * 100) break;
    }
  }
  return scaled.map((entry) => entry.floored);
}

/** 寄售目录列设置入口与弹出面板；勾选即时生效并支持点击外部或 Escape 关闭。 */
export function ConsignmentColumnsMenu(props: {
  readonly visibility: Cell<ConsignmentColumnVisibility>;
}): JSX.Element {
  const apply = (next: (current: ConsignmentColumnVisibility) => ConsignmentColumnVisibility) => {
    const current = props.visibility();
    const updated = next(current);
    if (updated.bits !== current.bits) {
      props.visibility.set(updated);
      consignmentColumnsSave(updated);
    }
  };
  return (
    <ColumnsMenu
      prefix="consignment"
      columns={COLUMN_IDS}
      shownCount={() => consignmentColumnsVisibleCount(props.visibility())}
      isShown={(column) => consignmentColumnVisible(props.visibility(), column)}
      locked={(column) => column === "item"}
      lockedTitle={t("consignment-column-locked")}
      label={columnLabel}
      onAll={(checked) =>
        apply((current) =>
          checked ? consignmentColumnsWithAll(current) : consignmentColumnsWithOnlyItem(current),
        )
      }
      onColumn={(column, checked) =>
        apply((current) => consignmentColumnsWithColumn(current, column, checked))
      }
    />
  );
}

function columnLabel(column: ConsignmentColumn): string {
  switch (column) {
    case "item":
      return t("catalog-item");
    case "category":
      return t("consignment-category");
    case "level":
      return t("catalog-level");
    case "world":
      return t("consignment-world");
    case "mode":
      return t("consignment-mode");
    case "seller":
      return t("consignment-seller");
    case "price":
      return t("consignment-price");
    case "status":
      return t("catalog-status");
    case "actions":
      return t("catalog-actions");
    default:
      return unreachable(column);
  }
}
