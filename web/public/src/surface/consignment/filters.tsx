// 寄售目录的专用 URL 查询与筛选区：外观与交互沿用拍卖页（世界、分类、等级）和成交历史页（名称搜索、标签条）。
//
// 地址栏键：`world` 归外壳管理（寄售目录与拍卖列表一样是跨世界页面，缺省为全部世界），
// 本文件拥有 `mode`、`state`、`offers`、`max_level`、`include_unleveled`、`sort`、`type`、`name`、
// `consignment_page`、`consignment_page_size`。
// `type` 与拍卖页同为分类闭集代码的逗号列表；请求时由 api/consignment-catalog 映射成后端的规范分类名。

import type { ListingWorld } from "@auction/contracts/dto/public/consignment";
import type { QueryPair } from "@auction/web-shared/net/query";
import { focusElementById } from "@auction/web-shared/platform/a11y";
import { createCell } from "@auction/web-shared/reactive/cell";
import { createValueMemo } from "@auction/web-shared/reactive/memo";
import { Link } from "@auction/web-shared/router";
import { rustTrim } from "@auction/web-shared/text";
import { t } from "@auction/web-shared/ui/i18n";
import type { JSX } from "@solidjs/web";
import { createEffect, For, onCleanup, onSettled, Show, untrack, useContext } from "solid-js";

import { WorldTabs } from "../board/world";
import { CATEGORY_FILTER_FOCUS_IDS } from "../filter-focus";
import { CategoryFilter as DesktopCategoryFilter } from "../presentation/desktop";
import { CATEGORY_TOGGLE_ID, CategoryFilter as MobileCategoryFilter } from "../presentation/mobile";
import { normalizedWorldQuery, usePublicQueryState, type WorldScope } from "../query";
import { updatePublicQueryPairs } from "../query/location";
import { WorldSwitchContext } from "../shell/contexts";
import { MODE_CHOICES, STATE_CHOICES, ToggleOptions } from "./filter-controls";
import {
  buildConsignmentFilterChips,
  type ConsignmentFilterQuery,
  consignmentWorldLabel,
  DEFAULT_CONSIGNMENT_QUERY,
  hasActiveConsignmentFilters,
  hasCredentialFragment,
  parseConsignmentSort,
  parseMaxLevelDraft,
  type RejectedFilter,
  SORT_LABEL_KEYS,
  SORTS,
  STATE_FILTER_KEYS,
  validSearch,
  WORLD_SCOPES,
} from "./filter-query";
import { ConsignmentFilterSheet } from "./filter-sheet";
import { listingModeKey } from "./labels";
import { createTouchLayoutCell } from "./touch-layout";

export {
  type ConsignmentFilterQuery,
  consignmentWorldLabel,
  DEFAULT_CONSIGNMENT_QUERY,
  hasActiveConsignmentFilters,
  parseConsignmentQuery,
  useConsignmentCatalogQuery,
} from "./filter-query";

const NAME_ID = "public-consignment-name";
const NAME_HINT_ID = "public-consignment-name-hint";
const NAME_ERROR_ID = "public-consignment-name-error";
const MAX_LEVEL_ID = "public-consignment-max-level";
const UNLEVELED_ID = "public-consignment-include-unleveled";
const LEVEL_ERROR_ID = "public-consignment-level-error";
const SORT_ID = "public-consignment-sort";

/** 触控布局的“筛选”按钮：分类收进筛选面板后，它是工具栏里第一个可见的筛选控件。 */
export const CONSIGNMENT_FILTER_OPEN_ID = "public-consignment-filter-open";

/** 寄售目录清除筛选后的焦点候选：宽屏交给分类条“全部”，触控布局两个分类控件都不可见，交给“筛选”按钮。 */
export const CONSIGNMENT_FILTER_FOCUS_IDS: readonly string[] = [
  ...CATEGORY_FILTER_FOCUS_IDS,
  CONSIGNMENT_FILTER_OPEN_ID,
];

/** 筛选栏组件属性；`total`、`toolbarEnd` 与 `onClearAll` 由目录页按需传入。 */
export interface ConsignmentFiltersProps {
  readonly query: ConsignmentFilterQuery | null;
  readonly rejected: RejectedFilter | null;
  /** 寄售能力为登记就绪；仅此时在工具栏右端给出登记入口（不论是否登录，登记页自行处理身份）。 */
  readonly registrationReady: boolean;
  readonly total?: number | null;
  readonly toolbarEnd?: JSX.Element;
  readonly onClearAll?: () => void;
  readonly onApply: (query: ConsignmentFilterQuery) => void;
  readonly onReject: (field: RejectedFilter) => void;
}

/** 世界、挂单模式、状态、可砍价、分类、等级、排序即点即生效，名称搜索以一次表单提交生效；都回到第一页。 */
export function Filters(props: ConsignmentFiltersProps): JSX.Element {
  const worldSwitch = useContext(WorldSwitchContext);
  const shellQuery = usePublicQueryState();

  const activeWorld = createValueMemo((): ListingWorld | null =>
    normalizedWorldQuery(shellQuery.state().world),
  );
  const fallbackWorld = (): WorldScope => activeWorld() ?? "all";
  const chooseFallbackWorld = (scope: WorldScope): void => {
    if (scope === fallbackWorld()) return;
    const pairs: readonly QueryPair[] = scope === "all" ? [] : [["world", scope]];
    updatePublicQueryPairs(shellQuery.state, ["world", "consignment_page"], pairs, "push");
  };

  const applied = (): ConsignmentFilterQuery => props.query ?? DEFAULT_CONSIGNMENT_QUERY;
  const apply = (patch: Partial<ConsignmentFilterQuery>): void =>
    props.onApply({ ...applied(), ...patch, page: 1 });

  // 名称草稿只在已应用的名称改变时恢复；切换其他筛选不能打断正在输入的文字。
  const appliedName = createValueMemo(() => props.query?.q ?? "");
  const name = createCell(untrack(appliedName));
  const invalid = createCell(false);
  createEffect(appliedName, (value) => {
    name.set(value);
    invalid.set(false);
  });
  const nameInvalid = () => invalid() && props.rejected === null;

  // 等级草稿同步自已应用查询；失焦提交延后到微任务，同一任务内的 change 或卸载可将其作废。
  const maximumLevel = createCell(
    untrack(() => (applied().maxLevel === null ? "" : String(applied().maxLevel))),
  );
  const includeUnleveled = createCell(untrack(() => applied().includeUnleveled));
  const levelInvalid = createCell(false);
  let levelBlurToken = 0;
  onCleanup(() => {
    levelBlurToken += 1;
  });
  const appliedLevel = createValueMemo(
    () => [props.query?.maxLevel ?? null, props.query?.includeUnleveled ?? true] as const,
  );
  createEffect(appliedLevel, ([maxLevelValue, includeValue]) => {
    maximumLevel.set(maxLevelValue === null ? "" : String(maxLevelValue));
    includeUnleveled.set(includeValue);
    levelInvalid.set(false);
  });
  const applyLevel = (nextInclude: boolean): void => {
    const parsedMax = parseMaxLevelDraft(maximumLevel.peek());
    if (parsedMax === "invalid") {
      levelInvalid.set(true);
      return;
    }
    levelInvalid.set(false);
    const current = applied();
    if (parsedMax === current.maxLevel && nextInclude === current.includeUnleveled) {
      return;
    }
    apply({ maxLevel: parsedMax, includeUnleveled: nextInclude });
  };

  const applyLevelAfterBlur = (event: FocusEvent): void => {
    // 点标签文字时浏览器先聚焦复选框、再派发 change，微任务会在两者之间运行：
    // 焦点移到复选框时不提交，由 change 或复选框失焦提交一次。
    if ((event.relatedTarget as Element | null)?.id === UNLEVELED_ID) return;
    const token = levelBlurToken + 1;
    levelBlurToken = token;
    queueMicrotask(() => {
      if (token === levelBlurToken) applyLevel(includeUnleveled.peek());
    });
  };

  const categoryFocusRequest = createCell(false);
  const activeCategory = () => (applied().category === "" ? "all" : applied().category);
  const changeCategory = (category: string): boolean => {
    apply({ category: category === "all" ? "" : category });
    return true;
  };

  const hasActive = createValueMemo(
    () => props.query !== null && hasActiveConsignmentFilters(props.query, activeWorld()),
  );
  const activeChips = createValueMemo(() => buildConsignmentFilterChips(props.query, apply));
  // 手机筛选面板：只在触控布局下可开；视口变宽时随布局一并收起，避免桌面残留模态层。
  const sheetOpen = createCell(false);
  const touchLayout = createTouchLayoutCell();
  // 面板因布局或查询失效而卸载时同时复位开关，条件恢复后不得自行弹出。
  createEffect(
    () => touchLayout() && props.query !== null,
    (available) => {
      if (!available) sheetOpen.set(false);
    },
  );

  return (
    <div class="public-auction-live">
      <div class="public-auction-group-toolbar">
        {/* 单拍卖世界下 WorldTabs 会自我隐藏；寄售目录仍需提供跨世界（全部/主世界/异世界）切换。 */}
        <Show
          when={worldSwitch.selectable()}
          fallback={
            <nav class="public-auction-filter public-world-filter" aria-label={t("common-world")}>
              <span class="public-auction-filter__label">{t("common-world")}</span>
              <div class="ui-segmented">
                <ToggleOptions
                  variant="segmented"
                  options={WORLD_SCOPES}
                  selected={fallbackWorld()}
                  label={(scope) =>
                    scope === "all" ? t("auction-history-world-all") : consignmentWorldLabel(scope)
                  }
                  onSelect={chooseFallbackWorld}
                />
              </div>
            </nav>
          }
        >
          <WorldTabs />
        </Show>
        <nav class="public-auction-filter" aria-label={t("consignment-mode")}>
          <span class="public-auction-filter__label">{t("consignment-mode")}</span>
          <div class="ui-segmented">
            <ToggleOptions
              variant="segmented"
              options={MODE_CHOICES}
              selected={applied().mode}
              label={(mode) => (mode === null ? t("filter-all") : t(listingModeKey(mode)))}
              onSelect={(mode) => apply({ mode })}
            />
          </div>
        </nav>
        <nav
          class="public-auction-filter public-consignment-filter--state"
          aria-label={t("consignment-state-filter")}
        >
          <span class="public-auction-filter__label">{t("consignment-state-filter")}</span>
          <div class="ui-segmented">
            <ToggleOptions
              variant="segmented"
              options={STATE_CHOICES}
              selected={applied().state}
              label={(state) => (state === null ? t("filter-all") : t(STATE_FILTER_KEYS[state]))}
              onSelect={(state) => apply({ state })}
            />
          </div>
          <button
            type="button"
            class="ui-chip public-consignment-filter__toggle"
            aria-pressed={applied().allowOffers ? "true" : "false"}
            onClick={() => apply({ allowOffers: !applied().allowOffers })}
          >
            {t("consignment-filter-offers-only")}
          </button>
        </nav>
        <Show when={props.registrationReady}>
          <Link
            class="ui-button ui-button--primary ui-button--sm public-consignment-register"
            href="/consignment/new"
          >
            {t("consignment-new")}
          </Link>
        </Show>
      </div>
      <div class="public-auction-type-toolbar">
        <DesktopCategoryFilter active={activeCategory()} onChange={changeCategory} />
        <MobileCategoryFilter
          active={activeCategory()}
          focusRequest={categoryFocusRequest}
          onChange={(category) => {
            const written = changeCategory(category);
            // 寄售工具栏应用分类后不重新挂载，没有“重挂载后还焦”的时机：当场交还给开关。
            focusElementById(CATEGORY_TOGGLE_ID);
            return written;
          }}
        />
        <form
          class="public-catalog-level-filter public-consignment-level-filter"
          autocomplete="off"
          novalidate
          onSubmit={(event) => {
            event.preventDefault();
            applyLevel(includeUnleveled.peek());
          }}
        >
          <div class="public-catalog-level-filter__controls">
            <label class="public-catalog-level-filter__maximum" for={MAX_LEVEL_ID}>
              <span>{t("filter-max-level")}</span>
              <input
                id={MAX_LEVEL_ID}
                name="max_level"
                type="text"
                inputmode="numeric"
                enterkeyhint="done"
                autocomplete="off"
                spellcheck="false"
                maxlength="6"
                value={maximumLevel()}
                placeholder={t("filter-level-unlimited")}
                aria-invalid={levelInvalid() ? "true" : "false"}
                aria-description={t("filter-level-hint")}
                aria-describedby={levelInvalid() ? LEVEL_ERROR_ID : undefined}
                onInput={(event) => {
                  maximumLevel.set(event.currentTarget.value);
                  levelInvalid.set(false);
                }}
                onBlur={applyLevelAfterBlur}
              />
            </label>
            <label
              class="public-catalog-level-filter__unleveled"
              for={UNLEVELED_ID}
              // 按下鼠标就会让输入框失焦，微任务先于 change 运行；阻止焦点转移，改由 change 一次提交。
              onMouseDown={(event) => event.preventDefault()}
            >
              <input
                id={UNLEVELED_ID}
                name="include_unleveled"
                type="checkbox"
                checked={includeUnleveled()}
                aria-description={t("filter-level-hint")}
                onBlur={applyLevelAfterBlur}
                onChange={(event) => {
                  levelBlurToken += 1;
                  const checked = event.currentTarget.checked;
                  const parsed = parseMaxLevelDraft(maximumLevel.peek());
                  if (parsed === "invalid") {
                    levelInvalid.set(true);
                    event.currentTarget.checked = applied().includeUnleveled;
                    return;
                  }
                  includeUnleveled.set(checked);
                  applyLevel(checked);
                }}
              />
              <span>{t("filter-include-unleveled")}</span>
            </label>
          </div>
          <Show when={levelInvalid()}>
            <p id={LEVEL_ERROR_ID} class="ui-field__error" role="alert">
              {t("filter-level-invalid")}
            </p>
          </Show>
        </form>
        <label class="public-consignment-sort" for={SORT_ID}>
          <span class="public-consignment-sort__label">{t("consignment-sort-label")}</span>
          <select
            id={SORT_ID}
            class="ui-input ui-input--select ui-input--sm"
            name="sort"
            aria-label={t("consignment-sort-label")}
            value={applied().sort}
            onChange={(event) => {
              const nextSort = parseConsignmentSort(event.currentTarget.value);
              if (nextSort !== null && nextSort !== applied().sort) {
                apply({ sort: nextSort });
              }
            }}
          >
            <For each={SORTS} keyed={false}>
              {(sort) => <option value={sort()}>{t(SORT_LABEL_KEYS[sort()])}</option>}
            </For>
          </select>
        </label>
        {/* 名称搜索与装备分类同在类型栏一行；说明文字作输入框的无障碍描述与悬停提示。 */}
        <form
          class="public-consignment-search"
          autocomplete="off"
          novalidate
          onSubmit={(event) => {
            event.preventDefault();
            // 服务端拒绝首尾空白；输入框尾随空格不应让整次搜索报“名称无效”。
            const q = rustTrim(name.peek());
            if (hasCredentialFragment(q)) {
              name.set("");
              props.onReject("name");
            } else if (!validSearch(q)) {
              invalid.set(true);
              const form = event.currentTarget;
              onSettled(() => form.querySelector<HTMLElement>(`#${NAME_ID}`)?.focus());
            } else {
              invalid.set(false);
              name.set(q);
              apply({ q });
            }
          }}
        >
          <div class="public-history-primary-filters">
            <label for={NAME_ID}>{t("history-filter-name")}</label>
            <div class="public-consignment-search__input-wrap">
              <input
                id={NAME_ID}
                class="ui-input ui-input--sm"
                name="name"
                type="search"
                enterkeyhint="search"
                autocapitalize="none"
                spellcheck="false"
                placeholder={t("history-filter-name-placeholder")}
                title={t("history-filter-name-hint")}
                value={name()}
                aria-invalid={nameInvalid() || props.rejected !== null ? "true" : "false"}
                aria-describedby={
                  nameInvalid() || props.rejected !== null
                    ? `${NAME_HINT_ID} ${NAME_ERROR_ID}`
                    : NAME_HINT_ID
                }
                onInput={(event) => {
                  name.set(event.currentTarget.value);
                  invalid.set(false);
                }}
                onBlur={() => {
                  const q = rustTrim(name.peek());
                  invalid.set(!hasCredentialFragment(q) && !validSearch(q));
                }}
              />
              <Show when={name() !== ""}>
                <button
                  type="button"
                  class="ui-button ui-button--ghost ui-button--icon ui-button--sm public-consignment-search__clear"
                  aria-label={t("history-filter-remove", { label: t("history-filter-name") })}
                  title={t("history-filter-remove", { label: t("history-filter-name") })}
                  onClick={() => {
                    name.set("");
                    invalid.set(false);
                    if (applied().q !== "") {
                      apply({ q: "" });
                    }
                  }}
                >
                  <span aria-hidden="true">×</span>
                </button>
              </Show>
            </div>
            <div class="public-history-filter-toolbar">
              <button
                type="submit"
                class="ui-button ui-button--primary public-history-filter-actions__apply"
              >
                {t("history-filter-apply")}
              </button>
            </div>
          </div>
          <p id={NAME_HINT_ID} class="public-consignment-search__hint ui-sr-only">
            {t("history-filter-name-hint")}
          </p>
          <Show when={nameInvalid() || props.rejected !== null}>
            <p id={NAME_ERROR_ID} class="ui-field__error" role="alert">
              {t("history-filter-error-name-invalid")}
            </p>
          </Show>
        </form>
        <button
          id={CONSIGNMENT_FILTER_OPEN_ID}
          type="button"
          class="ui-button public-consignment-filter-open"
          aria-haspopup="dialog"
          onClick={() => sheetOpen.set(true)}
        >
          {activeChips().length === 0
            ? t("consignment-filter-open")
            : t("consignment-filter-open-count", { count: String(activeChips().length) })}
        </button>
        {props.toolbarEnd}
      </div>
      <Show when={props.total != null || hasActive()}>
        <div class="public-consignment-filter-bar">
          <Show when={props.total != null}>
            <span class="public-consignment-filter-bar__count">
              {t("consignment-results-count", { total: String(props.total) })}
            </span>
          </Show>
          <Show when={hasActive()}>
            {/* biome-ignore lint/a11y/useSemanticElements: 条件标签组按视觉条排布，不适合 fieldset 边框。 */}
            <div
              class="public-consignment-filter-bar__chips"
              role="group"
              aria-label={t("history-active-filters-label")}
            >
              <For each={activeChips()} keyed={(chip) => chip.key}>
                {(chip) => (
                  <button
                    type="button"
                    class="ui-chip ui-chip--removable public-consignment-filter-chip"
                    aria-label={t("history-filter-remove", { label: chip().label })}
                    title={t("history-filter-remove", { label: chip().label })}
                    onClick={() => chip().remove()}
                  >
                    <span class="public-consignment-filter-chip__text">
                      {chip().value === null
                        ? chip().label
                        : t("history-filter-chip", {
                            label: chip().label,
                            value: chip().value ?? "",
                          })}
                    </span>
                  </button>
                )}
              </For>
              <button
                type="button"
                class="ui-button ui-button--sm public-consignment-filter-bar__reset"
                onClick={() =>
                  props.onClearAll ? props.onClearAll() : props.onApply(DEFAULT_CONSIGNMENT_QUERY)
                }
              >
                {t("filter-clear")}
              </button>
            </div>
          </Show>
        </div>
      </Show>
      <Show when={sheetOpen() && touchLayout() && props.query !== null}>
        <ConsignmentFilterSheet
          query={applied()}
          onCommit={(patch) => apply(patch)}
          onClose={() => sheetOpen.set(false)}
        />
      </Show>
    </div>
  );
}
