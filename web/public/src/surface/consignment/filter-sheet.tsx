// 寄售目录手机筛选面板：底部弹出的模态面板，承载挂单模式、状态、可砍价、装备类型、等级与排序。
// 面板内只改草稿；点“完成”、关闭按钮、遮罩或 Escape 时一次性写入查询（与装备类型面板同一语义），
// 保护的不变量：URL 查询键与语义不变，非法等级草稿不会写入查询。

import { EQUIPMENT_CATEGORY_CODES } from "@auction/contracts/dto/public/catalog/lot";
import { createCell } from "@auction/web-shared/reactive/cell";
import { createValueMemo } from "@auction/web-shared/reactive/memo";
import { Drawer } from "@auction/web-shared/ui/components/drawer";
import { t } from "@auction/web-shared/ui/i18n";
import type { JSX } from "@solidjs/web";
import { createEffect, For, Show, untrack } from "solid-js";

import { catalogCategoryLabel } from "../catalog/presentation";
import { catalogCategoryKeys, toggleCatalogCategory } from "../query/category";
import { MODE_CHOICES, STATE_CHOICES, ToggleOptions } from "./filter-controls";
import {
  type ConsignmentFilterQuery,
  parseConsignmentSort,
  parseMaxLevelDraft,
  SORT_LABEL_KEYS,
  SORTS,
  STATE_FILTER_KEYS,
} from "./filter-query";
import { listingModeKey } from "./labels";

const TITLE_ID = "public-consignment-sheet-title";
const MAX_LEVEL_ID = "public-consignment-sheet-max-level";
const UNLEVELED_ID = "public-consignment-sheet-include-unleveled";
const LEVEL_ERROR_ID = "public-consignment-sheet-level-error";
const SORT_ID = "public-consignment-sheet-sort";

/** 面板属性：`query` 是已应用查询；`onCommit` 只在有变化时由面板调用。 */
export interface ConsignmentFilterSheetProps {
  readonly query: ConsignmentFilterQuery;
  readonly onCommit: (patch: Partial<ConsignmentFilterQuery>) => void;
  readonly onClose: () => void;
}

/** 手机筛选面板；经 Portal 挂到 body，模态语义交给根壳层的焦点陷阱处理。 */
export function ConsignmentFilterSheet(props: ConsignmentFilterSheetProps): JSX.Element {
  const initial = untrack(() => props.query);
  const mode = createCell(initial.mode);
  const state = createCell(initial.state);
  const allowOffers = createCell(initial.allowOffers);
  const category = createCell(initial.category === "" ? "all" : initial.category);
  const maxLevel = createCell(initial.maxLevel === null ? "" : String(initial.maxLevel));
  const includeUnleveled = createCell(initial.includeUnleveled);
  const sort = createCell(initial.sort);
  const levelInvalid = createCell(false);
  const selectedCategories = () => catalogCategoryKeys(category());

  // 面板打开期间已应用条件被外部改写（浏览器前进、后退）时重置草稿，关闭不得用旧草稿覆盖新查询。
  // 只跟踪面板持有的条件：后台刷新引起的页码纠偏不得清掉正在编辑的草稿。
  const appliedConditions = createValueMemo(() => {
    const { mode, state, allowOffers, category, maxLevel, includeUnleveled, sort } = props.query;
    return { mode, state, allowOffers, category, maxLevel, includeUnleveled, sort };
  });
  createEffect(appliedConditions, (next) => {
    mode.set(next.mode);
    state.set(next.state);
    allowOffers.set(next.allowOffers);
    category.set(next.category === "" ? "all" : next.category);
    maxLevel.set(next.maxLevel === null ? "" : String(next.maxLevel));
    includeUnleveled.set(next.includeUnleveled);
    sort.set(next.sort);
    levelInvalid.set(false);
  });

  // 等级草稿非法时：点“完成”留在面板内提示；其他关闭方式放弃等级草稿，其余条件照常生效。
  const commit = (strict: boolean): boolean => {
    const parsedMax = parseMaxLevelDraft(maxLevel.peek());
    if (parsedMax === "invalid" && strict) {
      levelInvalid.set(true);
      return false;
    }
    const applied = props.query;
    const patch: { -readonly [K in keyof ConsignmentFilterQuery]?: ConsignmentFilterQuery[K] } = {};
    if (mode.peek() !== applied.mode) patch.mode = mode.peek();
    if (state.peek() !== applied.state) patch.state = state.peek();
    if (allowOffers.peek() !== applied.allowOffers) patch.allowOffers = allowOffers.peek();
    const nextCategory = category.peek() === "all" ? "" : category.peek();
    if (nextCategory !== applied.category) patch.category = nextCategory;
    if (parsedMax !== "invalid" && parsedMax !== applied.maxLevel) patch.maxLevel = parsedMax;
    if (includeUnleveled.peek() !== applied.includeUnleveled) {
      patch.includeUnleveled = includeUnleveled.peek();
    }
    if (sort.peek() !== applied.sort) patch.sort = sort.peek();
    if (Object.keys(patch).length > 0) props.onCommit(patch);
    return true;
  };
  const close = (strict: boolean): void => {
    if (commit(strict)) props.onClose();
  };

  return (
    <Drawer
      title={t("consignment-filter-sheet-title")}
      closeLabel={t("catalog-close")}
      side="bottom"
      headingId={TITLE_ID}
      onClose={() => close(false)}
      footer={
        <button
          type="button"
          class="ui-button ui-button--primary ui-button--block public-consignment-filter-sheet__done"
          onClick={() => close(true)}
        >
          {t("filter-done")}
        </button>
      }
    >
      <div class="public-consignment-filter-sheet__body">
        <fieldset class="ui-fieldset public-consignment-filter-sheet__group">
          <legend>{t("consignment-mode")}</legend>
          <div class="public-consignment-filter-sheet__grid">
            <ToggleOptions
              variant="chip"
              options={MODE_CHOICES}
              selected={mode()}
              label={(item) => (item === null ? t("filter-all") : t(listingModeKey(item)))}
              onSelect={mode.set}
            />
          </div>
        </fieldset>
        <fieldset class="ui-fieldset public-consignment-filter-sheet__group">
          <legend>{t("consignment-state-filter")}</legend>
          <div class="public-consignment-filter-sheet__grid">
            <ToggleOptions
              variant="chip"
              options={STATE_CHOICES}
              selected={state()}
              label={(item) => (item === null ? t("filter-all") : t(STATE_FILTER_KEYS[item]))}
              onSelect={state.set}
            />
          </div>
          <button
            type="button"
            class="ui-chip"
            aria-pressed={allowOffers() ? "true" : "false"}
            onClick={() => allowOffers.update((value) => !value)}
          >
            {t("consignment-filter-offers-only")}
          </button>
        </fieldset>
        <fieldset class="ui-fieldset public-consignment-filter-sheet__group">
          <legend>{t("filter-equipment-type")}</legend>
          <div class="public-consignment-filter-sheet__grid">
            <button
              type="button"
              class="ui-chip"
              aria-pressed={selectedCategories().length === 0 ? "true" : "false"}
              onClick={() => category.set("all")}
            >
              {t("filter-all")}
            </button>
            <For each={EQUIPMENT_CATEGORY_CODES} keyed={(entry) => entry[0]}>
              {(entry) => (
                <button
                  type="button"
                  class="ui-chip"
                  aria-pressed={selectedCategories().includes(entry()[0]) ? "true" : "false"}
                  onClick={() =>
                    category.update((value) => toggleCatalogCategory(value, entry()[0]))
                  }
                >
                  {catalogCategoryLabel(entry()[0])}
                </button>
              )}
            </For>
          </div>
        </fieldset>
        <fieldset class="ui-fieldset public-consignment-filter-sheet__group">
          <legend>{t("filter-max-level")}</legend>
          <div class="public-consignment-filter-sheet__level">
            <input
              id={MAX_LEVEL_ID}
              class="ui-input public-consignment-filter-sheet__input"
              name="sheet_max_level"
              type="text"
              inputmode="numeric"
              enterkeyhint="done"
              onKeyDown={(event) => {
                if (event.key !== "Enter" || event.isComposing) return;
                event.preventDefault();
                close(true);
              }}
              autocomplete="off"
              spellcheck="false"
              maxlength="6"
              aria-label={t("filter-max-level")}
              value={maxLevel()}
              placeholder={t("filter-level-unlimited")}
              aria-invalid={levelInvalid() ? "true" : "false"}
              aria-description={t("filter-level-hint")}
              aria-describedby={levelInvalid() ? LEVEL_ERROR_ID : undefined}
              onInput={(event) => {
                maxLevel.set(event.currentTarget.value);
                levelInvalid.set(false);
              }}
            />
            <label class="ui-check" for={UNLEVELED_ID}>
              <input
                id={UNLEVELED_ID}
                type="checkbox"
                checked={includeUnleveled()}
                aria-description={t("filter-level-hint")}
                onChange={(event) => includeUnleveled.set(event.currentTarget.checked)}
              />
              <span>{t("filter-include-unleveled")}</span>
            </label>
          </div>
          <Show when={levelInvalid()}>
            <p id={LEVEL_ERROR_ID} class="ui-field__error" role="alert">
              {t("filter-level-invalid")}
            </p>
          </Show>
        </fieldset>
        <div class="ui-field public-consignment-filter-sheet__group">
          <label class="ui-field__label" for={SORT_ID}>
            {t("consignment-sort-label")}
          </label>
          <select
            id={SORT_ID}
            class="ui-input ui-input--select"
            name="sheet_sort"
            value={sort()}
            onChange={(event) => {
              const next = parseConsignmentSort(event.currentTarget.value);
              if (next !== null) sort.set(next);
            }}
          >
            <For each={SORTS} keyed={false}>
              {(item) => <option value={item()}>{t(SORT_LABEL_KEYS[item()])}</option>}
            </For>
          </select>
        </div>
      </div>
    </Drawer>
  );
}
