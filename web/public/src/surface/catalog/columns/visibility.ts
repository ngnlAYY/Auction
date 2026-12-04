// 目录列隐藏状态上下文；由表格一次订阅 13 个 boolean memo，切换单列偏好时只通知对应列。

import { createValueMemo } from "@auction/web-shared/reactive/memo";
import type { Accessor } from "solid-js";
import { createContext, useContext } from "solid-js";

import { type CatalogColumn, type CatalogVisibility, catalogVisibilityContains } from "./state";

/** 13 个目录列的响应式隐藏读取器集合。 */
export type CatalogHiddenColumns = {
  readonly [K in CatalogColumn]: Accessor<boolean>;
};

const ALL_COLUMNS: readonly CatalogColumn[] = [
  "code",
  "item",
  "group",
  "average_roll",
  "level",
  "attributes",
  "seller",
  "price",
  "next_bid",
  "leader",
  "remaining",
  "status",
  "actions",
];

/** 共享目录列隐藏状态上下文；由目录表格负责提供。 */
export const CatalogHiddenColumnsContext = createContext<CatalogHiddenColumns | null>(null);

/** 为表格创建共享的 13 列隐藏 boolean memo。 */
export function createCatalogHiddenColumns(
  visibility: Accessor<CatalogVisibility>,
): CatalogHiddenColumns {
  const hidden = {} as Record<CatalogColumn, Accessor<boolean>>;
  for (const column of ALL_COLUMNS) {
    hidden[column] = createValueMemo(() => !catalogVisibilityContains(visibility(), column));
  }
  return hidden;
}

/** 读取表格提供的 13 列隐藏状态；未挂载在目录表格上下文内时失败关闭。 */
export function useCatalogHiddenColumns(): CatalogHiddenColumns {
  const context = useContext(CatalogHiddenColumnsContext);
  if (context === null) {
    throw new Error("缺少目录列隐藏状态上下文 CatalogHiddenColumnsContext");
  }
  return context;
}
