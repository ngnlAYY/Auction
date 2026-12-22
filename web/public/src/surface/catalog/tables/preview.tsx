// Public 拍卖目录的预览表格。

import { createValueMemo } from "@auction/web-shared/reactive/memo";
import { TableColumns } from "@auction/web-shared/ui/components/table-columns";
import { t } from "@auction/web-shared/ui/i18n";
import type { JSX } from "@solidjs/web";
import { For } from "solid-js";

import type { CatalogRow } from "../../../api/model";
import type { CatalogVisibility } from "../columns/state";
import { catalogVisibilityWidths } from "../columns/state";
import { CatalogHiddenColumnsContext, createCatalogHiddenColumns } from "../columns/visibility";
import { PreviewCatalogRow } from "../rows";
import { CatalogTableHead } from "./head";

/** 预览期目录表格；只展示拍品事实与查看入口，列宽度按预览布局归一化。 */
export function PreviewCatalogTable(props: {
  readonly rows: readonly CatalogRow[];
  readonly visibility: CatalogVisibility;
}): JSX.Element {
  const hiddenColumns = createCatalogHiddenColumns(() => props.visibility);
  const widths = createValueMemo(() => catalogVisibilityWidths(props.visibility, "preview"));
  return (
    <div class="public-auction-catalog">
      <CatalogHiddenColumnsContext value={hiddenColumns}>
        <table
          class="ui-table ui-card-table ui-card-table--compact ui-card-table--cols-2 public-auction-catalog__table public-auction-catalog__table--preview"
          aria-label={t("auction-preview-lots")}
        >
          {/* 预览目录的操作列只有查看入口；隐藏列后按相同权重重新归一化。 */}
          <TableColumns layout="public-catalog-preview" widths={widths()} />
          <CatalogTableHead layout="preview" />
          <tbody>
            {/* 以 lot_id 作为稳定 key，避免刷新后行状态错位绑定到别的 lot。 */}
            <For each={props.rows} keyed={(row) => row.lotId}>
              {(row) => <PreviewCatalogRow row={row()} />}
            </For>
          </tbody>
        </table>
      </CatalogHiddenColumnsContext>
    </div>
  );
}
