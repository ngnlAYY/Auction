// 寄售公开目录的 URL 查询参数解析、序列化、验证、标签构建与世界译文辅助。

import type { ListingWorld } from "@auction/contracts/dto/public/consignment";
import { consignmentTextSchema } from "@auction/contracts/dto/public/consignment/scalar";
import { MAX_PUBLIC_PAGE_SIZE } from "@auction/contracts/dto/public/pagination";
import { decode } from "@auction/contracts/wire";
import { type QueryPair, useQueryState, writeQueryPairs } from "@auction/web-shared/net/query";
import { t } from "@auction/web-shared/ui/i18n";

import type {
  ConsignmentCatalogQuery,
  ConsignmentCatalogSort,
  ConsignmentPublicStateFilter,
} from "../../api/consignment-catalog";
import { catalogCategoryLabel } from "../catalog/presentation";
import { DEFAULT_PAGE_SIZE } from "../pagination";
import { publicOffsetLastPage } from "../pagination/parameters";
import { storedPublicPageSize } from "../pagination/preferences";
import { catalogCategoryKeys, normalizeCatalogCategories, type WorldScope } from "../query";
import { historyNameValue } from "../reads/history/filters/validation";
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
const SEARCH = consignmentTextSchema(320);

/** 寄售页自己管理的筛选与分页；世界由外壳的 `world` 键给出，请求前再并入。 */
export type ConsignmentFilterQuery = Omit<ConsignmentCatalogQuery, "world">;

/** 唯一可能带凭证片段的自由文本筛选；分类是闭集代码，不会携带。 */
export type RejectedFilter = "name";

/** 已激活的筛选条件标签项。 */
export interface FilterChip {
  readonly key: string;
  readonly label: string;
  readonly value: string | null;
  readonly remove: () => void;
}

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

/** 允许筛选的挂单模式列表。 */
export const MODES = ["direct", "consigned"] as const;

/** 允许筛选的公开挂单状态列表。 */
export const STATES: readonly ConsignmentPublicStateFilter[] = [
  "available",
  "awaiting_deposit",
  "displayed",
];

/** 允许选择的排序方式列表。 */
export const SORTS: readonly ConsignmentCatalogSort[] = [
  "updated_desc",
  "price_asc",
  "price_desc",
  "level_desc",
  "level_asc",
  "expires_asc",
];

/** 单拍卖世界兜底按钮组展示的世界范围。 */
export const WORLD_SCOPES: readonly WorldScope[] = ["all", "main", "isekai"];

/** 公开状态筛选对应的译文键。 */
export const STATE_FILTER_KEYS: Record<ConsignmentPublicStateFilter, string> = {
  available: "consignment-available",
  awaiting_deposit: "consignment-awaiting-deposit",
  displayed: "consignment-displayed",
};

/** 排序选项对应的译文键。 */
export const SORT_LABEL_KEYS: Record<ConsignmentCatalogSort, string> = {
  updated_desc: "consignment-sort-updated-desc",
  price_asc: "consignment-sort-price-asc",
  price_desc: "consignment-sort-price-desc",
  level_desc: "consignment-sort-level-desc",
  level_asc: "consignment-sort-level-asc",
  expires_asc: "consignment-sort-expires-asc",
};

/** 检测输入是否包含类似装备链接或密钥的凭证片段。 */
export function hasCredentialFragment(value: string): boolean {
  // 不变量 7：与下架说明同口径，拦截装备链接、独立 10 位十六进制键与 43 位令牌形态。
  return (
    /:\/\/|\/equip[/?]|key=/i.test(value) ||
    value.split(/[^0-9a-z_-]/iu).some((token) => token.length === 43) ||
    value.split(/[^0-9a-z]/iu).some((token) => token.length === 10 && /^[0-9a-f]+$/iu.test(token))
  );
}

/** 规范单行文本、整串不超过 80 个字符，再按成交历史页的口径拆词：1 至 8 个片段、每段不超过 128 字节。 */
export function validSearch(q: string): boolean {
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

/** 解析等级上限输入框草稿；空白视为不限，非法数字返回 `"invalid"`。 */
export function parseMaxLevelDraft(value: string): number | null | "invalid" {
  return value === "" ? null : parseMaxLevelValue(value);
}

function parseIncludeUnleveled(value: string | undefined): boolean | null {
  if (value === undefined || value === "true") return true;
  return value === "false" ? false : null;
}

/** 解析排序字段值；缺省返回默认排序，未知值返回 `null`。 */
export function parseConsignmentSort(value: string | undefined): ConsignmentCatalogSort | null {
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
  const rawPageSize = values.get("consignment_page_size");
  const pageSize =
    rawPageSize === undefined
      ? storedPublicPageSize("consignment-catalog")
      : positiveInteger(rawPageSize, 0);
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

/** 将寄售查询序列化为省略默认值的 URL 参数对。 */
export function serializeConsignmentQuery(
  query: ConsignmentFilterQuery | RejectedFilter | null,
): readonly QueryPair[] {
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
  if (
    query.pageSize !== DEFAULT_PAGE_SIZE ||
    query.pageSize !== storedPublicPageSize("consignment-catalog")
  ) {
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
    serializeConsignmentQuery,
  );
}

/** 两个世界的既有 Public 译文。 */
export function consignmentWorldLabel(world: "main" | "isekai"): string {
  return world === "main" ? t("auction-world-main") : t("auction-world-isekai");
}

/** 由当前寄售查询生成可逐项移除的条件标签列表。 */
export function buildConsignmentFilterChips(
  current: ConsignmentFilterQuery | null,
  apply: (patch: Partial<ConsignmentFilterQuery>) => void,
): readonly FilterChip[] {
  if (current === null) return [];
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
}
