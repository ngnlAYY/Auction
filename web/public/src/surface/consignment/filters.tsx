// 寄售目录的专用 URL 查询与筛选区：外观与交互沿用拍卖页（世界、分类、等级）和成交历史页（名称搜索、标签条）。
//
// 地址栏键：`world` 归外壳管理（寄售目录与拍卖列表一样是跨世界页面，缺省为全部世界），
// 本文件拥有 `mode`、`state`、`offers`、`max_level`、`include_unleveled`、`sort`、`type`、`name`、
// `consignment_page`、`consignment_page_size`。
// `type` 与拍卖页同为分类闭集代码的逗号列表；请求时由 api/consignment-catalog 映射成后端的规范分类名。

import type { ListingWorld } from "@auction/contracts/dto/public/consignment";
import { consignmentTextSchema } from "@auction/contracts/dto/public/consignment/scalar";
import { MAX_PUBLIC_PAGE_SIZE } from "@auction/contracts/dto/public/pagination";
import { decode } from "@auction/contracts/wire";
import { type QueryPair, useQueryState, writeQueryPairs } from "@auction/web-shared/net/query";
import { createCell } from "@auction/web-shared/reactive/cell";
import { createValueMemo } from "@auction/web-shared/reactive/memo";
import { Link, RouterContext } from "@auction/web-shared/router";
import { t } from "@auction/web-shared/ui/i18n";
import type { JSX } from "@solidjs/web";
import {
  type Context,
  createEffect,
  For,
  onCleanup,
  onSettled,
  Show,
  untrack,
  useContext,
} from "solid-js";

import type {
  ConsignmentCatalogQuery,
  ConsignmentCatalogSort,
  ConsignmentPublicStateFilter,
} from "../../api/consignment-catalog";
import { WorldTabs } from "../board/world";
import { catalogCategoryLabel } from "../catalog/presentation";
import { DEFAULT_PAGE_SIZE } from "../pagination";
import { publicOffsetLastPage } from "../pagination/parameters";
import { CategoryFilter as DesktopCategoryFilter } from "../presentation/desktop";
import { CategoryFilter as MobileCategoryFilter } from "../presentation/mobile";
import {
  catalogCategoryKeys,
  normalizeCatalogCategories,
  normalizedWorldQuery,
  usePublicQueryState,
  type WorldScope,
} from "../query";
import {
  currentBrowserSearch,
  PublicLocationRevisionContext,
  updatePublicQueryPairs,
  writePublicQueryPatch,
} from "../query/location";
import { historyNameValue } from "../reads/history/filters/validation";
import { WorldSwitchContext } from "../shell/contexts";
import { listingModeKey } from "./labels";

const KEYS = [
  "mode",
  "state",
  "offers",
  "max_level",
  "include_unleveled",
  "sort",
  "type",
  "name",
  "consignment_page",
  "consignment_page_size",
];

const MAX_CONSIGNMENT_LEVEL = 100_000;

/** 寄售页自己管理的筛选与分页；世界由外壳的 `world` 键给出，请求前再并入。 */
export type ConsignmentFilterQuery = Omit<ConsignmentCatalogQuery, "world">;

/** 独立查询的空筛选和契约分页默认值。 */
export const DEFAULT_CONSIGNMENT_QUERY: ConsignmentFilterQuery = {
  mode: null,
  state: null,
  allowOffers: false,
  maxLevel: null,
  includeUnleveled: true,
  sort: "updated_desc",
  category: "",
  q: "",
  page: 1,
  pageSize: DEFAULT_PAGE_SIZE,
};

const SEARCH = consignmentTextSchema(320);
const NAME_ID = "public-consignment-name";
const NAME_HINT_ID = "public-consignment-name-hint";
const NAME_ERROR_ID = "public-consignment-name-error";
const MAX_LEVEL_ID = "public-consignment-max-level";
const UNLEVELED_ID = "public-consignment-include-unleveled";
const LEVEL_ERROR_ID = "public-consignment-level-error";
const SORT_ID = "public-consignment-sort";

/** 唯一可能带凭证片段的自由文本筛选；分类是闭集代码，不会携带。 */
type RejectedFilter = "name";

const MODES = ["direct", "consigned"] as const;
const STATES: readonly ConsignmentPublicStateFilter[] = [
  "available",
  "awaiting_deposit",
  "displayed",
];
const SORTS: readonly ConsignmentCatalogSort[] = [
  "updated_desc",
  "price_asc",
  "price_desc",
  "level_desc",
  "level_asc",
  "expires_asc",
];
const WORLD_SCOPES: readonly WorldScope[] = ["all", "main", "isekai"];

const STATE_FILTER_KEYS: Record<ConsignmentPublicStateFilter, string> = {
  available: "consignment-available",
  awaiting_deposit: "consignment-awaiting-deposit",
  displayed: "consignment-displayed",
};

const SORT_LABEL_KEYS: Record<ConsignmentCatalogSort, string> = {
  updated_desc: "consignment-sort-updated-desc",
  price_asc: "consignment-sort-price-asc",
  price_desc: "consignment-sort-price-desc",
  level_desc: "consignment-sort-level-desc",
  level_asc: "consignment-sort-level-asc",
  expires_asc: "consignment-sort-expires-asc",
};

function hasCredentialFragment(value: string): boolean {
  // 不变量 7：与下架说明同口径，拦截装备链接、独立 10 位十六进制键与 43 位令牌形态。
  return (
    /:\/\/|\/equip[/?]|key=/i.test(value) ||
    value.split(/[^0-9a-z_-]/iu).some((token) => token.length === 43) ||
    value.split(/[^0-9a-z]/iu).some((token) => token.length === 10 && /^[0-9a-f]+$/iu.test(token))
  );
}

/** 规范单行文本、整串不超过 80 个字符，再按成交历史页的口径拆词：1 至 8 个片段、每段不超过 128 字节。 */
function validSearch(q: string): boolean {
  if (q === "") return true;
  if (!decode(SEARCH, q).ok || /[\u2028\u2029]/u.test(q) || [...q].length > 80) return false;
  const terms = historyNameValue(q);
  // 只有分隔符时历史页视为“不筛选”，目录与服务端一致按非法拒绝。
  return terms.ok && terms.value !== null;
}

function positiveInteger(value: string, fallback: number): number {
  if (value === "") return fallback;
  return /^[0-9]+$/u.test(value) ? Number(value) : 0;
}

function parseStateFilter(
  value: string | undefined,
): ConsignmentPublicStateFilter | null | "invalid" {
  if (value === undefined) return null;
  if (value === "available" || value === "awaiting_deposit" || value === "displayed") {
    return value;
  }
  return "invalid";
}

function parseOffersFilter(value: string | undefined): boolean | null {
  if (value === undefined) return false;
  return value === "true" ? true : null;
}

function parseMaxLevelValue(value: string | undefined): number | null | "invalid" {
  if (value === undefined) return null;
  if (!/^[1-9][0-9]*$/u.test(value)) return "invalid";
  const parsed = Number(value);
  if (!Number.isSafeInteger(parsed) || parsed < 1 || parsed > MAX_CONSIGNMENT_LEVEL) {
    return "invalid";
  }
  return parsed;
}

function parseMaxLevelDraft(value: string): number | null | "invalid" {
  return value === "" ? null : parseMaxLevelValue(value);
}

function parseIncludeUnleveled(value: string | undefined): boolean | null {
  if (value === undefined || value === "true") return true;
  return value === "false" ? false : null;
}

function parseConsignmentSort(value: string | undefined): ConsignmentCatalogSort | null {
  if (value === undefined) return "updated_desc";
  if (
    value === "updated_desc" ||
    value === "price_asc" ||
    value === "price_desc" ||
    value === "level_desc" ||
    value === "level_asc" ||
    value === "expires_asc"
  ) {
    return value;
  }
  return null;
}

/** 读取寄售专属查询；重复、非法值和越界偏移失败关闭。 */
export function parseConsignmentQuery(pairs: readonly QueryPair[]): ConsignmentFilterQuery | null {
  const relevant = pairs.filter(([key]) => KEYS.includes(key));
  const values = new Map(relevant);
  if (values.size !== relevant.length || relevant.some(([, value]) => value === "")) return null;

  const mode = values.get("mode") ?? null;
  const state = parseStateFilter(values.get("state"));
  const allowOffers = parseOffersFilter(values.get("offers"));
  const maxLevel = parseMaxLevelValue(values.get("max_level"));
  const includeUnleveled = parseIncludeUnleveled(values.get("include_unleveled"));
  const sort = parseConsignmentSort(values.get("sort"));
  const type = values.get("type");
  const category = type === undefined ? "" : normalizeCatalogCategories(type);
  const q = values.get("name") ?? "";
  const page = positiveInteger(values.get("consignment_page") ?? "", 1);
  const pageSize = positiveInteger(values.get("consignment_page_size") ?? "", DEFAULT_PAGE_SIZE);
  if (
    (mode !== null && mode !== "direct" && mode !== "consigned") ||
    state === "invalid" ||
    allowOffers === null ||
    maxLevel === "invalid" ||
    includeUnleveled === null ||
    sort === null ||
    category === null ||
    hasCredentialFragment(q) ||
    !validSearch(q) ||
    pageSize < 1 ||
    pageSize > MAX_PUBLIC_PAGE_SIZE ||
    page < 1 ||
    page > publicOffsetLastPage(pageSize)
  ) {
    return null;
  }
  return {
    mode,
    state,
    allowOffers,
    maxLevel,
    includeUnleveled,
    sort,
    category,
    q,
    page,
    pageSize,
  };
}

function serialize(query: ConsignmentFilterQuery | RejectedFilter | null): readonly QueryPair[] {
  if (query === null || typeof query === "string") return [];
  const pairs: QueryPair[] = [];
  if (query.mode !== null) pairs.push(["mode", query.mode]);
  if (query.state !== null) pairs.push(["state", query.state]);
  if (query.allowOffers) pairs.push(["offers", "true"]);
  if (query.maxLevel !== null) pairs.push(["max_level", String(query.maxLevel)]);
  if (!query.includeUnleveled) pairs.push(["include_unleveled", "false"]);
  if (query.sort !== "updated_desc") pairs.push(["sort", query.sort]);
  if (query.category !== "") pairs.push(["type", query.category]);
  if (query.q !== "") pairs.push(["name", query.q]);
  if (query.page !== 1) pairs.push(["consignment_page", String(query.page)]);
  if (query.pageSize !== DEFAULT_PAGE_SIZE) {
    pairs.push(["consignment_page_size", String(query.pageSize)]);
  }
  return pairs;
}

/** 当前是否至少启用了一项非默认筛选或排序条件。 */
export function hasActiveConsignmentFilters(
  query: ConsignmentFilterQuery | null,
  world: ListingWorld | null,
): boolean {
  if (query === null) return false;
  return (
    world !== null ||
    query.mode !== null ||
    query.state !== null ||
    query.allowOffers ||
    query.category !== "" ||
    query.maxLevel !== null ||
    !query.includeUnleveled ||
    query.sort !== "updated_desc" ||
    query.q !== ""
  );
}

/** 读取、写回寄售筛选并在浏览器前进、后退时恢复。 */
export function useConsignmentCatalogQuery() {
  return useQueryState(
    KEYS,
    (pairs): ConsignmentFilterQuery | RejectedFilter | null => {
      const query = parseConsignmentQuery(pairs);
      if (query !== null) return query;
      const names = pairs.filter(([key]) => key === "name");
      if (!names.some(([, value]) => hasCredentialFragment(value))) return null;
      // 书签里的凭证已在地址栏。替换当前历史项，同时保留无效状态供用户清除。
      writeQueryPairs(
        ["name"],
        names.filter(([, value]) => !hasCredentialFragment(value)),
        "replace",
      );
      return "name";
    },
    serialize,
  );
}

/** 两个世界的既有 Public 译文。 */
export function consignmentWorldLabel(world: "main" | "isekai"): string {
  return world === "main" ? t("auction-world-main") : t("auction-world-isekai");
}

function optionalContext<T>(context: Context<T>): T | null {
  try {
    return useContext(context);
  } catch {
    return null;
  }
}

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

interface FilterChip {
  readonly key: string;
  readonly label: string;
  readonly value: string | null;
  readonly remove: () => void;
}

/** 世界、挂单模式、状态、可砍价、分类、等级、排序即点即生效，名称搜索以一次表单提交生效；都回到第一页。 */
export function Filters(props: ConsignmentFiltersProps): JSX.Element {
  const worldSwitch = optionalContext(WorldSwitchContext);
  const router = optionalContext(RouterContext);
  const shellQuery = router === null ? null : usePublicQueryState();
  const locationRevision = useContext(PublicLocationRevisionContext);
  const fallbackWorldRevision = createCell(0);

  const activeWorld = createValueMemo((): ListingWorld | null => {
    if (shellQuery !== null) {
      return normalizedWorldQuery(shellQuery.state().world);
    }
    fallbackWorldRevision();
    locationRevision?.revision();
    if (typeof window === "undefined") return null;
    return normalizedWorldQuery(new URLSearchParams(currentBrowserSearch()).get("world"));
  });
  const fallbackWorld = (): WorldScope => activeWorld() ?? "all";
  const chooseFallbackWorld = (scope: WorldScope): void => {
    if (scope === fallbackWorld()) return;
    const pairs: readonly QueryPair[] = scope === "all" ? [] : [["world", scope]];
    if (shellQuery !== null) {
      updatePublicQueryPairs(shellQuery.state, ["world", "consignment_page"], pairs, "push");
      return;
    }
    if (writePublicQueryPatch(["world", "consignment_page"], pairs, "push")) {
      fallbackWorldRevision.update((value) => value + 1);
    }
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

  // 等级草稿同步自已应用查询；复选框在同一任务内先触发输入框失焦，延后到微任务由 change 取消。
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

  const categoryFocusRequest = createCell(false);
  const activeCategory = () => (applied().category === "" ? "all" : applied().category);
  const changeCategory = (category: string): boolean => {
    apply({ category: category === "all" ? "" : category });
    return true;
  };

  const hasActive = createValueMemo(
    () => props.query !== null && hasActiveConsignmentFilters(props.query, activeWorld()),
  );
  const activeChips = createValueMemo((): readonly FilterChip[] => {
    if (props.query === null) return [];
    const current = props.query;
    const chips: FilterChip[] = [];
    if (current.mode !== null) {
      const mode = current.mode;
      chips.push({
        key: `mode:${mode}`,
        label: t("consignment-mode"),
        value: t(listingModeKey(mode)),
        remove: () => apply({ mode: null }),
      });
    }
    if (current.state !== null) {
      const state = current.state;
      chips.push({
        key: `state:${state}`,
        label: t("consignment-state-filter"),
        value: t(STATE_FILTER_KEYS[state]),
        remove: () => apply({ state: null }),
      });
    }
    if (current.allowOffers) {
      chips.push({
        key: "offers:true",
        label: t("consignment-filter-offers-only"),
        value: null,
        remove: () => apply({ allowOffers: false }),
      });
    }
    if (current.category !== "") {
      const labels = catalogCategoryKeys(current.category)
        .map((code) => catalogCategoryLabel(code))
        .join(", ");
      chips.push({
        key: `category:${current.category}`,
        label: t("filter-equipment-type"),
        value: labels,
        remove: () => apply({ category: "" }),
      });
    }
    if (current.maxLevel !== null) {
      chips.push({
        key: `max_level:${current.maxLevel}`,
        label: t("filter-max-level"),
        value: String(current.maxLevel),
        remove: () => apply({ maxLevel: null }),
      });
    }
    if (!current.includeUnleveled) {
      chips.push({
        key: "include_unleveled:false",
        label: t("filter-include-unleveled"),
        value: t("consignment-allow-offers-no"),
        remove: () => apply({ includeUnleveled: true }),
      });
    }
    if (current.q !== "") {
      chips.push({
        key: `q:${current.q}`,
        label: t("history-filter-name"),
        value: current.q,
        remove: () => apply({ q: "" }),
      });
    }
    if (current.sort !== "updated_desc") {
      chips.push({
        key: `sort:${current.sort}`,
        label: t("consignment-sort-label"),
        value: t(SORT_LABEL_KEYS[current.sort]),
        remove: () => apply({ sort: "updated_desc" }),
      });
    }
    return chips;
  });

  return (
    <div class="public-auction-live">
      <div class="public-auction-group-toolbar">
        {/* 单拍卖世界下 WorldTabs 会自我隐藏；寄售目录仍需提供跨世界（全部/主世界/异世界）切换。 */}
        <Show
          when={worldSwitch?.selectable()}
          fallback={
            <nav class="public-auction-filter public-world-filter" aria-label={t("world-label")}>
              <span class="public-auction-filter__label">{t("world-label")}</span>
              <For each={WORLD_SCOPES} keyed={false}>
                {(scope) => {
                  const selected = () => fallbackWorld() === scope();
                  return (
                    <button
                      type="button"
                      class="public-auction-filter__tab"
                      aria-current={selected() ? "true" : "false"}
                      aria-pressed={selected() ? "true" : "false"}
                      onClick={() => chooseFallbackWorld(scope())}
                    >
                      {scope() === "all"
                        ? t("auction-history-world-all")
                        : scope() === "main"
                          ? t("auction-world-main")
                          : t("auction-world-isekai")}
                    </button>
                  );
                }}
              </For>
            </nav>
          }
        >
          <WorldTabs />
        </Show>
        <nav class="public-auction-filter" aria-label={t("consignment-mode")}>
          <span class="public-auction-filter__label">{t("consignment-mode")}</span>
          <button
            type="button"
            class="public-auction-filter__tab"
            aria-pressed={applied().mode === null ? "true" : "false"}
            aria-current={applied().mode === null ? "true" : "false"}
            onClick={() => apply({ mode: null })}
          >
            {t("filter-all")}
          </button>
          <For each={MODES} keyed={false}>
            {(mode) => (
              <button
                type="button"
                class="public-auction-filter__tab"
                aria-pressed={applied().mode === mode() ? "true" : "false"}
                aria-current={applied().mode === mode() ? "true" : "false"}
                onClick={() => apply({ mode: mode() })}
              >
                {t(listingModeKey(mode()))}
              </button>
            )}
          </For>
        </nav>
        <nav
          class="public-auction-filter public-consignment-filter--state"
          aria-label={t("consignment-state-filter")}
        >
          <span class="public-auction-filter__label">{t("consignment-state-filter")}</span>
          <button
            type="button"
            class="public-auction-filter__tab"
            aria-pressed={applied().state === null ? "true" : "false"}
            aria-current={applied().state === null ? "true" : "false"}
            onClick={() => apply({ state: null })}
          >
            {t("filter-all")}
          </button>
          <For each={STATES} keyed={false}>
            {(state) => (
              <button
                type="button"
                class="public-auction-filter__tab"
                aria-pressed={applied().state === state() ? "true" : "false"}
                aria-current={applied().state === state() ? "true" : "false"}
                onClick={() => apply({ state: state() })}
              >
                {t(STATE_FILTER_KEYS[state()])}
              </button>
            )}
          </For>
        </nav>
        <button
          type="button"
          class="public-auction-filter__tab public-consignment-filter__toggle"
          aria-pressed={applied().allowOffers ? "true" : "false"}
          onClick={() => apply({ allowOffers: !applied().allowOffers })}
        >
          {t("consignment-filter-offers-only")}
        </button>
        <Show when={props.registrationReady}>
          <Link class="public-consignment-register" href="/consignment/new">
            {t("consignment-new")}
          </Link>
        </Show>
      </div>
      <div class="public-auction-type-toolbar">
        <DesktopCategoryFilter active={activeCategory()} onChange={changeCategory} />
        <MobileCategoryFilter
          active={activeCategory()}
          focusRequest={categoryFocusRequest}
          onChange={changeCategory}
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
                aria-describedby={levelInvalid() ? LEVEL_ERROR_ID : ""}
                onInput={(event) => {
                  maximumLevel.set(event.currentTarget.value);
                  levelInvalid.set(false);
                }}
                onBlur={() => {
                  const token = levelBlurToken + 1;
                  levelBlurToken = token;
                  queueMicrotask(() => {
                    if (token === levelBlurToken) applyLevel(includeUnleveled.peek());
                  });
                }}
              />
            </label>
            <label class="public-catalog-level-filter__unleveled" for={UNLEVELED_ID}>
              <input
                id={UNLEVELED_ID}
                name="include_unleveled"
                type="checkbox"
                checked={includeUnleveled()}
                aria-description={t("filter-level-hint")}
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
            <p id={LEVEL_ERROR_ID} class="public-catalog-level-filter__error" role="alert">
              {t("filter-level-invalid")}
            </p>
          </Show>
        </form>
        <label class="public-consignment-sort" for={SORT_ID}>
          <span class="public-consignment-sort__label">{t("consignment-sort-label")}</span>
          <select
            id={SORT_ID}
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
            const q = name.peek();
            if (hasCredentialFragment(q)) {
              name.set("");
              props.onReject("name");
            } else if (!validSearch(q)) {
              invalid.set(true);
              const form = event.currentTarget;
              onSettled(() => form.querySelector<HTMLElement>(`#${NAME_ID}`)?.focus());
            } else {
              invalid.set(false);
              apply({ q });
            }
          }}
        >
          <div class="public-history-primary-filters">
            <label for={NAME_ID}>{t("history-filter-name")}</label>
            <div class="public-consignment-search__input-wrap">
              <input
                id={NAME_ID}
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
                onBlur={() =>
                  invalid.set(!hasCredentialFragment(name.peek()) && !validSearch(name.peek()))
                }
              />
              <Show when={name() !== ""}>
                <button
                  type="button"
                  class="public-consignment-search__clear"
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
              <button type="submit" class="public-history-filter-actions__apply">
                {t("history-filter-apply")}
              </button>
            </div>
          </div>
          <p id={NAME_HINT_ID} class="public-consignment-search__hint">
            {t("history-filter-name-hint")}
          </p>
          <Show when={nameInvalid() || props.rejected !== null}>
            <p id={NAME_ERROR_ID} class="public-history-field-error" role="alert">
              {t("history-filter-error-name-invalid")}
            </p>
          </Show>
        </form>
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
                  <span class="public-history-filter-chip public-consignment-filter-chip">
                    <span class="public-history-filter-chip__text">
                      {chip().value === null
                        ? chip().label
                        : t("history-filter-chip", {
                            label: chip().label,
                            value: chip().value ?? "",
                          })}
                    </span>
                    <button
                      type="button"
                      class="public-history-filter-chip__remove"
                      aria-label={t("history-filter-remove", { label: chip().label })}
                      title={t("history-filter-remove", { label: chip().label })}
                      onClick={() => chip().remove()}
                    >
                      <span aria-hidden="true">×</span>
                    </button>
                  </span>
                )}
              </For>
              <button
                type="button"
                class="public-consignment-filter-bar__reset"
                onClick={() =>
                  props.onClearAll ? props.onClearAll() : props.onApply(DEFAULT_CONSIGNMENT_QUERY)
                }
              >
                {t("consignment-filter-reset")}
              </button>
            </div>
          </Show>
        </div>
      </Show>
    </div>
  );
}
