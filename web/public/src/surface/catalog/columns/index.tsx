// 目录与寄售目录共用的列设置：类型工具栏右端的图标按钮与下拉面板（标题、全选、逐列勾选）。
// 只改写本地列偏好，不改变目录查询、URL 或竞价状态；隐藏列不卸载表格命令宿主。

import { focusElementById } from "@auction/web-shared/platform/a11y";
import { usePagePanelEscape } from "@auction/web-shared/platform/a11y/escape";
import type { Cell } from "@auction/web-shared/reactive/cell";
import { createCell } from "@auction/web-shared/reactive/cell";
import { createValueMemo } from "@auction/web-shared/reactive/memo";
import { unreachable } from "@auction/web-shared/result";
import { t } from "@auction/web-shared/ui/i18n";
import type { JSX } from "@solidjs/web";
import { For, Show } from "solid-js";

import {
  type CatalogColumn,
  type CatalogLayout,
  type CatalogVisibility,
  catalogLayoutColumns,
  catalogVisibilityContains,
  catalogVisibilityForLayout,
  catalogVisibilitySave,
  catalogVisibilityVisibleCount,
  catalogVisibilityWithAllColumns,
  catalogVisibilityWithColumn,
  catalogVisibilityWithOnlyItem,
} from "./state";

/** 列设置面板；`prefix` 决定 DOM id 与样式类前缀（`public-<prefix>-columns*`），位集与存储由调用方负责。 */
export function ColumnsMenu<Column extends string>(props: {
  readonly prefix: "catalog" | "consignment";
  readonly columns: readonly Column[];
  readonly shownCount: () => number;
  readonly isShown: (column: Column) => boolean;
  /** 恒不可取消的列（寄售的装备列）。 */
  readonly locked?: (column: Column) => boolean;
  /** 锁定列的悬停说明（只在 `locked` 命中时显示）。 */
  readonly lockedTitle?: string;
  readonly label: (column: Column) => string;
  readonly onAll: (checked: boolean) => void;
  readonly onColumn: (column: Column, checked: boolean) => void;
}): JSX.Element {
  const open = createCell(false);
  const all = createValueMemo(() => props.shownCount() === props.columns.length);
  const lastColumn = createValueMemo(() => props.shownCount() === 1);
  const base = `public-${props.prefix}-column`;
  const toggleId = `${base}s-toggle`;
  const panelId = `${base}s-panel`;
  const titleId = `${base}s-title`;
  const allId = `${base}-all`;
  const inputId = (column: Column): string => `${base}-${column.replaceAll("_", "-")}`;

  const close = (): void => {
    open.set(false);
    if (typeof document !== "undefined" && typeof document.getElementById === "function") {
      focusElementById(toggleId);
    }
  };
  usePagePanelEscape(open, { triggerId: toggleId, panelId, dismiss: close });

  return (
    <div class="ui-columns-menu">
      <button
        id={toggleId}
        class="ui-columns-menu__toggle"
        type="button"
        aria-controls={panelId}
        aria-expanded={open() ? "true" : "false"}
        aria-label={t("catalog-columns-settings")}
        title={t("catalog-columns-settings")}
        onClick={() => open.set(!open())}
      >
        <svg
          class="ui-columns-menu__icon"
          viewBox="0 0 24 24"
          fill="none"
          stroke="currentColor"
          stroke-width="1.5"
          stroke-linecap="round"
          stroke-linejoin="round"
          aria-hidden="true"
        >
          <path d="M8 6h13M8 12h13M8 18h13M3 6h.01M3 12h.01M3 18h.01" />
        </svg>
      </button>
      <Show when={open()} fallback={<div id={panelId} hidden={true} />}>
        {/* 透明遮罩接住面板外的点击；勾选立即生效，点外面即关闭。 */}
        {/* biome-ignore lint/a11y/noStaticElementInteractions: 遮罩只承担关闭点击，键盘关闭由文档监听处理。 */}
        {/* biome-ignore lint/a11y/useKeyWithClickEvents: 遮罩不单独接收键盘，文档监听处理 Escape。 */}
        <div class="ui-columns-menu__backdrop" onClick={() => close()} />
        {/* biome-ignore lint/a11y/useSemanticElements: 保留 div role=group；改成 fieldset 会改变布局与样式选择器。 */}
        <div
          id={panelId}
          class="ui-columns-menu__panel"
          role="group"
          aria-labelledby={titleId}
          aria-description={t("catalog-columns-hint")}
        >
          <strong id={titleId} class="ui-columns-menu__title">
            {t("catalog-columns")}
          </strong>
          <label for={allId} class="ui-columns-menu__option">
            <input
              id={allId}
              type="checkbox"
              checked={all()}
              // 至少保留一列，所以“全选”只有全部与部分两种状态；部分可见是混合态。
              // 原生 indeterminate 只能由脚本设置，这里用 aria-checked 表达并由样式绘制。
              aria-checked={all() ? "true" : "mixed"}
              onChange={(event) => props.onAll(event.currentTarget.checked)}
            />
            <span>{t("catalog-columns-all")}</span>
          </label>
          <For each={props.columns} keyed={(column) => column}>
            {(column) => (
              <label
                for={inputId(column())}
                class="ui-columns-menu__option"
                title={props.locked?.(column()) === true ? props.lockedTitle : undefined}
              >
                <input
                  id={inputId(column())}
                  type="checkbox"
                  checked={props.isShown(column())}
                  disabled={
                    props.locked?.(column()) === true || (lastColumn() && props.isShown(column()))
                  }
                  onChange={(event) => props.onColumn(column(), event.currentTarget.checked)}
                />
                <span>{props.label(column())}</span>
              </label>
            )}
          </For>
        </div>
      </Show>
    </div>
  );
}

/** 目录列设置入口与下拉面板：勾选立即生效并写入本地偏好，没有待提交的输入。 */
export function CatalogColumnsMenu(props: {
  readonly visibility: Cell<CatalogVisibility>;
  readonly layout: CatalogLayout;
}): JSX.Element {
  const visible = createValueMemo(() =>
    catalogVisibilityForLayout(props.visibility(), props.layout),
  );
  const apply = (next: (current: CatalogVisibility) => CatalogVisibility): void => {
    const current = props.visibility();
    const updated = next(current);
    if (updated.bits !== current.bits) {
      props.visibility.set(updated);
      catalogVisibilitySave(updated);
    }
  };
  return (
    <ColumnsMenu
      prefix="catalog"
      columns={catalogLayoutColumns(props.layout).map(([column]) => column)}
      shownCount={() => catalogVisibilityVisibleCount(visible(), props.layout)}
      isShown={(column) => catalogVisibilityContains(visible(), column)}
      label={(column) => catalogColumnLabel(column, props.layout)}
      // 勾选显示当前布局的全部列；取消时只保留装备列。
      onAll={(checked) =>
        apply((current) =>
          checked
            ? catalogVisibilityWithAllColumns(current, props.layout)
            : catalogVisibilityWithOnlyItem(current, props.layout),
        )
      }
      onColumn={(column, checked) =>
        apply((current) => catalogVisibilityWithColumn(current, props.layout, column, checked))
      }
    />
  );
}

/** 列标题；价格列在预览期与竞价期用不同标题。表头与列设置面板共用。 */
export function catalogColumnLabel(column: CatalogColumn, layout: CatalogLayout): string {
  switch (column) {
    case "code":
      return t("catalog-code");
    case "item":
      return t("catalog-item");
    case "group":
      return t("catalog-group");
    case "average_roll":
      return t("equipment-avg-roll");
    case "level":
      return t("catalog-level");
    case "attributes":
      return t("catalog-primary-attributes");
    case "seller":
      return t("catalog-seller");
    case "price":
      return layout === "preview" ? t("catalog-start-price") : t("catalog-current");
    case "next_bid":
      return t("catalog-next-bid");
    case "leader":
      return t("catalog-leader");
    case "remaining":
      return t("catalog-remaining");
    case "status":
      return t("catalog-status");
    case "actions":
      return t("catalog-actions");
    default:
      return unreachable(column);
  }
}
