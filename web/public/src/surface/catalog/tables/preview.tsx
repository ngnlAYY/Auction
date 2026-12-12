// Public 拍卖目录的预览表格。

import { createRefMemo, createValueMemo } from "@auction/web-shared/reactive/memo";
import { TableColumns } from "@auction/web-shared/ui/components/table-columns";
import { t } from "@auction/web-shared/ui/i18n";
import type { JSX } from "@solidjs/web";
import { For } from "solid-js";

import type { CatalogRow } from "../../../api/model";
import type { CatalogVisibility } from "../columns/state";
import { catalogVisibilityWidths } from "../columns/state";
import { CatalogHiddenColumnsContext, createCatalogHiddenColumns } from "../columns/visibility";
import { PreviewCatalogRow } from "../rows";

/** 预览期目录表格；只展示拍品事实与查看入口，列宽度按预览布局归一化。 */
export function PreviewCatalogTable(props: {
  readonly rows: readonly CatalogRow[];
  readonly indices: readonly number[];
  readonly visibility: CatalogVisibility;
}): JSX.Element {
  const hiddenColumns = createCatalogHiddenColumns(() => props.visibility);
  const widths = createValueMemo(() => catalogVisibilityWidths(props.visibility, "preview"));
  const selectedRows = createRefMemo(() =>
    props.indices.map((index) => {
      const row = props.rows[index];
      if (row === undefined) {
        throw new Error("目录行索引越界");
      }
      return row;
    }),
  );
  return (
    <div class="public-auction-catalog">
      <CatalogHiddenColumnsContext value={hiddenColumns}>
        <table
          class="ui-table ui-card-table ui-card-table--compact ui-card-table--cols-2 public-auction-catalog__table public-auction-catalog__table--preview"
          aria-label={t("auction-preview-lots")}
        >
          {/* 预览目录的操作列只有查看入口；隐藏列后按相同权重重新归一化。 */}
          <TableColumns layout="public-catalog-preview" widths={widths()} />
          <thead>
            <tr>
              <th hidden={hiddenColumns.code()} scope="col">
                {t("catalog-code")}
              </th>
              <th hidden={hiddenColumns.item()} scope="col">
                {t("catalog-item")}
              </th>
              <th hidden={hiddenColumns.group()} scope="col">
                {t("catalog-group")}
              </th>
              <th
                hidden={hiddenColumns.average_roll()}
                scope="col"
                class="public-auction-catalog__number"
              >
                {t("equipment-avg-roll")}
              </th>
              <th
                hidden={hiddenColumns.level()}
                scope="col"
                class="public-auction-catalog__level public-auction-catalog__number"
              >
                {t("catalog-level")}
              </th>
              <th hidden={hiddenColumns.attributes()} scope="col">
                {t("catalog-primary-attributes")}
              </th>
              <th hidden={hiddenColumns.seller()} scope="col">
                {t("catalog-seller")}
              </th>
              <th hidden={hiddenColumns.price()} scope="col" class="public-auction-catalog__number">
                {t("catalog-start-price")}
              </th>
              <th hidden={hiddenColumns.leader()} scope="col">
                {t("catalog-leader")}
              </th>
              <th hidden={hiddenColumns.remaining()} scope="col">
                {t("catalog-remaining")}
              </th>
              <th hidden={hiddenColumns.status()} scope="col">
                {t("catalog-status")}
              </th>
              <th
                hidden={hiddenColumns.actions()}
                scope="col"
                class="public-auction-catalog__actions-head"
              >
                {t("catalog-actions")}
              </th>
            </tr>
          </thead>
          <tbody>
            {/* 以 lot_id 作为稳定 key，避免刷新后行状态错位绑定到别的 lot。 */}
            <For each={selectedRows()} keyed={(row) => row.lotId}>
              {(row) => <PreviewCatalogRow row={row()} />}
            </For>
          </tbody>
        </table>
      </CatalogHiddenColumnsContext>
    </div>
  );
}
