// 寄售公开目录的查询编码、等级匹配与分类匹配。

import { EQUIPMENT_CATEGORY_CODES } from "@auction/contracts/dto/public/catalog/lot";
import type { ListingMode, ListingWorld } from "@auction/contracts/dto/public/consignment";
import type { EquipmentLevel } from "@auction/contracts/dto/public/consignment/catalog";

/** 公开目录支持筛选的挂单状态闭集。 */
export type ConsignmentPublicStateFilter = "available" | "awaiting_deposit" | "displayed";

/** 公开目录支持的排序闭集。 */
export type ConsignmentCatalogSort =
  | "updated_desc"
  | "price_asc"
  | "price_desc"
  | "level_desc"
  | "level_asc"
  | "expires_asc";

/** 公开目录的查询条件；默认筛选不发到接口以保持旧版请求形态兼容。
 * `category` 是拍卖页同款的分类代码逗号列表（地址栏 `type`，如 "one,sta"），空串表示不筛选；
 * 请求时由 `consignmentCatalogParams` 映射为后端的规范分类名。 */
export interface ConsignmentCatalogQuery {
  readonly world: ListingWorld | null;
  readonly mode: ListingMode | null;
  readonly state: ConsignmentPublicStateFilter | null;
  readonly allowOffers: boolean;
  readonly maxLevel: number | null;
  readonly includeUnleveled: boolean;
  readonly sort: ConsignmentCatalogSort;
  readonly category: string;
  readonly q: string;
  readonly page: number;
  readonly pageSize: number;
}

/** 分类代码列表对应的规范分类名；空串得到空数组。代码已由地址栏解析校验过闭集。 */
function categoryNames(category: string): readonly string[] {
  if (category === "") return [];
  return category
    .split(",")
    .map((code) => EQUIPMENT_CATEGORY_CODES.find(([key]) => key === code)?.[1] ?? code);
}

/** 响应条目的分类是否落在所选分类内；未选分类时任何条目都符合。 */
export function categoryAccepts(query: ConsignmentCatalogQuery, category: string): boolean {
  const names = categoryNames(query.category);
  return names.length === 0 || names.includes(category);
}

/** 响应条目的等级是否符合 `maxLevel` 与 `includeUnleveled` 约束；公开目录拒绝魂绑。 */
export function levelAccepts(query: ConsignmentCatalogQuery, level: EquipmentLevel): boolean {
  switch (level.kind) {
    case "assigned":
      return query.maxLevel === null || level.value <= query.maxLevel;
    case "unassigned":
      return query.includeUnleveled;
    case "soulbound":
      return false;
  }
}

/** 目录请求的查询参数：分类按后端格式写成逗号分隔的规范分类名，默认值省略。 */
export function consignmentCatalogParams(query: ConsignmentCatalogQuery): URLSearchParams {
  const params = new URLSearchParams();
  if (query.world !== null) params.set("world", query.world);
  if (query.mode !== null) params.set("mode", query.mode);
  if (query.state !== null) params.set("state", query.state);
  if (query.allowOffers) params.set("allow_offers", "true");
  if (query.maxLevel !== null) params.set("max_level", String(query.maxLevel));
  if (!query.includeUnleveled) params.set("include_unleveled", "false");
  if (query.sort !== "updated_desc") params.set("sort", query.sort);
  if (query.category !== "") params.set("category", categoryNames(query.category).join(","));
  if (query.q !== "") params.set("q", query.q);
  params.set("page", String(query.page));
  params.set("page_size", String(query.pageSize));
  return params;
}
