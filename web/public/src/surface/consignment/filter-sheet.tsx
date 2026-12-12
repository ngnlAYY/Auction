// 寄售目录手机筛选面板：底部弹出的模态面板，承载挂单模式、状态、可砍价、装备类型、等级与排序。
// 面板内只改草稿；点“完成”、关闭按钮、遮罩或 Escape 时一次性写入查询（与装备类型面板同一语义），
// 保护的不变量：URL 查询键与语义不变，非法等级草稿不会写入查询。

import { EQUIPMENT_CATEGORY_CODES } from "@auction/contracts/dto/public/catalog/lot";
import { createCell } from "@auction/web-shared/reactive/cell";
import { t } from "@auction/web-shared/ui/i18n";
import type { JSX } from "@solidjs/web";
import { Portal } from "@solidjs/web";
import { For, Show, untrack } from "solid-js";

import { catalogCategoryLabel } from "../catalog/presentation";
import { catalogCategoryKeys, toggleCatalogCategory } from "../query/category";
import {
  type ConsignmentFilterQuery,
  MODES,
  parseConsignmentSort,
  parseMaxLevelDraft,
  SORT_LABEL_KEYS,
  SORTS,
  STATE_FILTER_KEYS,
  STATES,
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

function CloseIcon(): JSX.Element {
  return (
    <svg
      class="public-consignment-filter-sheet__close-icon"
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      stroke-width="1.5"
      stroke-linecap="round"
      stroke-linejoin="round"
      aria-hidden="true"
    >
      <path d="M6 6l12 12M18 6 6 18" />
    </svg>
  );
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
    if (parsedMax !== "invalid") {
      if (parsedMax !== applied.maxLevel) patch.maxLevel = parsedMax;
      if (includeUnleveled.peek() !== applied.includeUnleveled) {
        patch.includeUnleveled = includeUnleveled.peek();
      }
    }
    if (sort.peek() !== applied.sort) patch.sort = sort.peek();
    if (Object.keys(patch).length > 0) props.onCommit(patch);
    return true;
  };
  const close = (strict: boolean): void => {
    if (commit(strict)) props.onClose();
  };

  return (
    <Portal>
      {/* biome-ignore lint/a11y/noStaticElementInteractions: 遮罩只承担关闭点击，键盘关闭由面板根处理。 */}
      {/* biome-ignore lint/a11y/useKeyWithClickEvents: 面板根统一处理 Escape，遮罩不单独接收键盘。 */}
      <div class="public-consignment-filter-sheet__scrim" onClick={() => close(false)} />
      <div
        class="public-consignment-filter-sheet"
        role="dialog"
        aria-modal="true"
        aria-labelledby={TITLE_ID}
        tabindex="-1"
        onKeyDown={(event) => {
          if (event.key === "Escape" && !event.isComposing) {
            event.preventDefault();
            event.stopPropagation?.();
            close(false);
          }
        }}
      >
        <header class="public-consignment-filter-sheet__head">
          <h2 id={TITLE_ID} class="public-consignment-filter-sheet__title">
            {t("consignment-filter-sheet-title")}
          </h2>
          <button
            type="button"
            class="public-consignment-filter-sheet__close"
            aria-label={t("catalog-close")}
            title={t("catalog-close")}
            onClick={() => close(false)}
          >
            <CloseIcon />
          </button>
        </header>
        <div class="public-consignment-filter-sheet__body">
          <fieldset class="public-consignment-filter-sheet__group">
            <legend>{t("consignment-mode")}</legend>
            <div class="public-consignment-filter-sheet__grid">
              <button
                type="button"
                class="public-consignment-filter-sheet__option"
                aria-pressed={mode() === null ? "true" : "false"}
                onClick={() => mode.set(null)}
              >
                {t("filter-all")}
              </button>
              <For each={MODES} keyed={false}>
                {(item) => (
                  <button
                    type="button"
                    class="public-consignment-filter-sheet__option"
                    aria-pressed={mode() === item() ? "true" : "false"}
                    onClick={() => mode.set(item())}
                  >
                    {t(listingModeKey(item()))}
                  </button>
                )}
              </For>
            </div>
          </fieldset>
          <fieldset class="public-consignment-filter-sheet__group">
            <legend>{t("consignment-state-filter")}</legend>
            <div class="public-consignment-filter-sheet__grid">
              <button
                type="button"
                class="public-consignment-filter-sheet__option"
                aria-pressed={state() === null ? "true" : "false"}
                onClick={() => state.set(null)}
              >
                {t("filter-all")}
              </button>
              <For each={STATES} keyed={false}>
                {(item) => (
                  <button
                    type="button"
                    class="public-consignment-filter-sheet__option"
                    aria-pressed={state() === item() ? "true" : "false"}
                    onClick={() => state.set(item())}
                  >
                    {t(STATE_FILTER_KEYS[item()])}
                  </button>
                )}
              </For>
            </div>
            <button
              type="button"
              class="public-consignment-filter-sheet__option public-consignment-filter-sheet__option--wide"
              aria-pressed={allowOffers() ? "true" : "false"}
              onClick={() => allowOffers.update((value) => !value)}
            >
              {t("consignment-filter-offers-only")}
            </button>
          </fieldset>
          <fieldset class="public-consignment-filter-sheet__group">
            <legend>{t("filter-equipment-type")}</legend>
            <div class="public-consignment-filter-sheet__grid">
              <button
                type="button"
                class="public-consignment-filter-sheet__option"
                aria-pressed={selectedCategories().length === 0 ? "true" : "false"}
                onClick={() => category.set("all")}
              >
                {t("filter-all")}
              </button>
              <For each={EQUIPMENT_CATEGORY_CODES} keyed={(entry) => entry[0]}>
                {(entry) => (
                  <button
                    type="button"
                    class="public-consignment-filter-sheet__option"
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
          <fieldset class="public-consignment-filter-sheet__group">
            <legend>{t("filter-max-level")}</legend>
            <div class="public-consignment-filter-sheet__level">
              <input
                id={MAX_LEVEL_ID}
                class="public-consignment-filter-sheet__input"
                name="sheet_max_level"
                type="text"
                inputmode="numeric"
                enterkeyhint="done"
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
              <label class="public-consignment-filter-sheet__check" for={UNLEVELED_ID}>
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
              <p id={LEVEL_ERROR_ID} class="public-catalog-level-filter__error" role="alert">
                {t("filter-level-invalid")}
              </p>
            </Show>
          </fieldset>
          <div class="public-consignment-filter-sheet__group">
            <label class="public-consignment-filter-sheet__legend" for={SORT_ID}>
              {t("consignment-sort-label")}
            </label>
            <select
              id={SORT_ID}
              class="public-consignment-filter-sheet__select"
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
        <footer class="public-consignment-filter-sheet__foot">
          <button
            type="button"
            class="public-consignment-filter-sheet__done"
            onClick={() => close(true)}
          >
            {t("filter-done")}
          </button>
        </footer>
      </div>
    </Portal>
  );
}
