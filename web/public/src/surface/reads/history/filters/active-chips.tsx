// 历史成交价已应用筛选的条件标签条，支持逐项移除与一键清空。

import { createValueMemo } from "@auction/web-shared/reactive/memo";
import { t } from "@auction/web-shared/ui/i18n";
import type { JSX } from "@solidjs/web";
import { For, Show } from "solid-js";

import type { PriceHistoryQuery } from "../../../../api/model";
import { worldLabel } from "../../../board/world";
import { historyDaysInMonth, historyIsValidDate, historyPriceParts } from "../values";

export interface HistoryActiveFilterChip {
  readonly key: string;
  readonly paramKey: string;
  readonly label: string;
  readonly value: string;
}

/** 按表单顺序生成已生效的筛选标签；存在非法或重复条件时不展示，避免与错误提示冲突。 */
export function activeHistoryFilterChips(
  query: PriceHistoryQuery,
  valid: boolean,
): readonly HistoryActiveFilterChip[] {
  if (!valid) {
    return [];
  }
  const chips: HistoryActiveFilterChip[] = [];
  if (query.world !== null && query.world !== "all") {
    chips.push({
      key: `world:${query.world}`,
      paramKey: "world",
      label: t("history-filter-world"),
      value: worldLabel(query.world),
    });
  }
  if (query.name !== null && query.name !== "") {
    chips.push({
      key: `name:${query.name}`,
      paramKey: "name",
      label: t("history-filter-name"),
      value: query.name,
    });
  }
  if (query.from !== null && query.from !== "") {
    chips.push({
      key: `from:${query.from}`,
      paramKey: "from",
      label: t("history-filter-from"),
      value: formatHistoryDateChip(query.from, false),
    });
  }
  if (query.to !== null && query.to !== "") {
    chips.push({
      key: `to:${query.to}`,
      paramKey: "to",
      label: t("history-filter-to"),
      value: formatHistoryDateChip(query.to, true),
    });
  }
  if (query.minPrice !== null && query.minPrice !== "") {
    chips.push({
      key: `minPrice:${query.minPrice}`,
      paramKey: "min_price",
      label: t("history-filter-min-price"),
      value: formatHistoryPriceChip(query.minPrice),
    });
  }
  if (query.maxPrice !== null && query.maxPrice !== "") {
    chips.push({
      key: `maxPrice:${query.maxPrice}`,
      paramKey: "max_price",
      label: t("history-filter-max-price"),
      value: formatHistoryPriceChip(query.maxPrice),
    });
  }
  if (query.buyer !== null && query.buyer !== "") {
    chips.push({
      key: `buyer:${query.buyer}`,
      paramKey: "buyer",
      label: t("history-filter-buyer"),
      value: query.buyer,
    });
  }
  if (query.seller !== null && query.seller !== "") {
    chips.push({
      key: `seller:${query.seller}`,
      paramKey: "seller",
      label: t("history-filter-seller"),
      value: query.seller,
    });
  }
  return chips;
}

/** 筛选卡片内的已应用条件标签条。 */
export function HistoryActiveFilterChips(props: {
  readonly query: PriceHistoryQuery;
  readonly valid: boolean;
  readonly onRemove: (paramKey: string) => void;
  readonly onClearAll: () => void;
}): JSX.Element {
  const chips = createValueMemo(() => activeHistoryFilterChips(props.query, props.valid));
  return (
    <Show when={chips().length > 0}>
      {/* biome-ignore lint/a11y/useSemanticElements: 条件标签组按视觉条排布，不适合 fieldset 边框。 */}
      <div
        class="public-history-active-filters"
        role="group"
        aria-label={t("history-active-filters-label")}
      >
        <For each={chips()} keyed={(chip) => chip.key}>
          {(chip) => (
            <span class="public-history-filter-chip">
              <span class="public-history-filter-chip__text">
                {t("history-filter-chip", { label: chip().label, value: chip().value })}
              </span>
              <button
                type="button"
                class="public-history-filter-chip__remove"
                aria-label={t("history-filter-remove", { label: chip().label })}
                title={t("history-filter-remove", { label: chip().label })}
                onClick={() => props.onRemove(chip().paramKey)}
              >
                <span aria-hidden="true">×</span>
              </button>
            </span>
          )}
        </For>
        <button
          type="button"
          class="ui-button ui-button--sm public-history-active-filters__clear"
          onClick={() => props.onClearAll()}
        >
          {t("history-filter-clear")}
        </button>
      </div>
    </Show>
  );
}

/** 月初/月末边界回显为更紧凑的 YYYY-MM，保留深链里的精确日期。 */
function formatHistoryDateChip(value: string, end: boolean): string {
  if (!historyIsValidDate(value)) {
    return value;
  }
  const parts = value.split("-");
  const yearText = parts[0] ?? "";
  const monthText = parts[1] ?? "";
  const dayText = parts[2] ?? "";
  const year = Number(yearText);
  const month = Number(monthText);
  const boundaryDay = end ? historyDaysInMonth(year, month).toString().padStart(2, "0") : "01";
  return dayText === boundaryDay ? `${yearText}-${monthText}` : value;
}

/** 把地址栏里的 Credits 整数格式化成简洁的价格标签文本。 */
function formatHistoryPriceChip(value: string): string {
  const [amount, unit] = historyPriceParts(value);
  return unit === "C" ? `${amount}c` : `${amount}${unit}`;
}
