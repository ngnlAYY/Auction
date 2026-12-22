// 目录表格的表头：列集合与顺序取自布局的列定义，正式表与预览表共用。

import type { JSX } from "@solidjs/web";
import { For } from "solid-js";

import { catalogColumnLabel } from "../columns";
import { type CatalogColumn, type CatalogLayout, catalogLayoutColumns } from "../columns/state";
import { useCatalogHiddenColumns } from "../columns/visibility";

const HEAD_CLASS: Partial<Record<CatalogColumn, string>> = {
  average_roll: "public-auction-catalog__number",
  level: "public-auction-catalog__level public-auction-catalog__number",
  price: "public-auction-catalog__number",
  next_bid: "public-auction-catalog__number",
  actions: "public-auction-catalog__actions-head",
};

/** 须渲染在 `CatalogHiddenColumnsContext` 内：每个表头单元格跟随同一份列显隐。 */
export function CatalogTableHead(props: { readonly layout: CatalogLayout }): JSX.Element {
  const hiddenColumns = useCatalogHiddenColumns();
  return (
    <thead>
      <tr>
        <For each={catalogLayoutColumns(props.layout)}>
          {([column]) => (
            <th hidden={hiddenColumns[column]()} scope="col" class={HEAD_CLASS[column]}>
              {catalogColumnLabel(column, props.layout)}
            </th>
          )}
        </For>
      </tr>
    </thead>
  );
}
