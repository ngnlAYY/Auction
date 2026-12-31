// 历史成交价已应用筛选的条件标签条，支持逐项移除与一键清空。

import { createValueMemo } from "@auction/web-shared/reactive/memo";
import { t } from "@auction/web-shared/ui/i18n";
import type { JSX } from "@solidjs/web";
import { For, flush, Show } from "solid-js";

import type { PriceHistoryQuery } from "../../../../api/model";
import { worldLabel } from "../../../board/world";
import { historyDaysInMonth, historyIsValidDate, historyPriceParts } from "../values";

export interface HistoryActiveFilterChip {
  readonly key: string;
  readonly paramKey: string;
  readonly label: string;
  readonly value: string;
}

type ChipField = "world" | "name" | "from" | "to" | "minPrice" | "maxPrice" | "buyer" | "seller";

/** 按表单顺序排列：查询字段、地址栏参数名、标题译文键与取值回显。 */
const CHIP_FIELDS: readonly (readonly [
  field: ChipField,
  paramKey: string,
  labelKey: string,
  format: (raw: string) => string,
])[] = [
  ["world", "world", "common-world", worldLabel],
  ["name", "name", "history-filter-name", (raw) => raw],
  ["from", "from", "history-filter-from", (raw) => formatHistoryDateChip(raw, false)],
  ["to", "to", "history-filter-to", (raw) => formatHistoryDateChip(raw, true)],
  ["minPrice", "min_price", "history-filter-min-price", formatHistoryPriceChip],
  ["maxPrice", "max_price", "history-filter-max-price", formatHistoryPriceChip],
  ["buyer", "buyer", "common-buyer", (raw) => raw],
  ["seller", "seller", "common-seller", (raw) => raw],
];

/** 按表单顺序生成已生效的筛选标签；存在非法或重复条件时不展示，避免与错误提示冲突。 */
export function activeHistoryFilterChips(
  query: PriceHistoryQuery,
  valid: boolean,
): readonly HistoryActiveFilterChip[] {
  if (!valid) {
    return [];
  }
  const chips: HistoryActiveFilterChip[] = [];
  for (const [field, paramKey, labelKey, format] of CHIP_FIELDS) {
    const raw = query[field];
    // 世界的缺省范围是 "all"，不成标签；其余字段的缺省值是 null 或空串。
    if (raw === null || raw === (field === "world" ? "all" : "")) {
      continue;
    }
    chips.push({ key: `${field}:${raw}`, paramKey, label: t(labelKey), value: format(raw) });
  }
  return chips;
}

/** 筛选卡片内的已应用条件标签条。 */
export function HistoryActiveFilterChips(props: {
  readonly query: PriceHistoryQuery;
  readonly valid: boolean;
  readonly onRemove: (paramKey: string) => void;
  readonly onClearAll: () => void;
  /** 最后一个标签移除、整条卸载后接手焦点。 */
  readonly onEmptied: () => void;
}): JSX.Element {
  const chips = createValueMemo(() => activeHistoryFilterChips(props.query, props.valid));
  let group: HTMLDivElement | undefined;
  const removeButtons = (): HTMLButtonElement[] =>
    Array.from(
      group?.querySelectorAll<HTMLButtonElement>(".public-history-filter-chip__remove") ?? [],
    );
  // 被点的标签连同按钮一起卸载：焦点交给原位置的下一个移除按钮（末位则清空按钮），避免掉回 body。
  const remove = (paramKey: string, button: HTMLButtonElement): void => {
    const index = removeButtons().indexOf(button);
    props.onRemove(paramKey);
    flush();
    if (index < 0) return;
    if (chips().length === 0) {
      props.onEmptied();
      return;
    }
    const next =
      removeButtons()[index] ??
      group?.querySelector<HTMLButtonElement>(".public-history-active-filters__clear");
    next?.focus();
  };
  return (
    <Show when={chips().length > 0}>
      {/* biome-ignore lint/a11y/useSemanticElements: 条件标签组按视觉条排布，不适合 fieldset 边框。 */}
      <div
        ref={(element) => {
          group = element;
        }}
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
                onClick={(event) => remove(chip().paramKey, event.currentTarget)}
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
          {t("filter-clear")}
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
