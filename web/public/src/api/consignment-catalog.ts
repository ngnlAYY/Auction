// 寄售公开目录的查询编码与分类匹配。

import { EQUIPMENT_CATEGORY_CODES } from "@auction/contracts/dto/public/catalog/lot";
import type { ListingMode, ListingWorld } from "@auction/contracts/dto/public/consignment";

/** 公开目录的六项查询条件；空筛选不发到接口。
 * `category` 是拍卖页同款的分类代码逗号列表（地址栏 `type`，如 "one,sta"），空串表示不筛选；
 * 请求时由 `consignmentCatalogParams` 映射为后端的规范分类名。 */
export interface ConsignmentCatalogQuery {
  readonly world: ListingWorld | null;
  readonly mode: ListingMode | null;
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

/** 目录请求的查询参数：分类按后端格式写成逗号分隔的规范分类名。 */
export function consignmentCatalogParams(query: ConsignmentCatalogQuery): URLSearchParams {
  const params = new URLSearchParams();
  if (query.world !== null) params.set("world", query.world);
  if (query.mode !== null) params.set("mode", query.mode);
  if (query.category !== "") params.set("category", categoryNames(query.category).join(","));
  if (query.q !== "") params.set("q", query.q);
  params.set("page", String(query.page));
  params.set("page_size", String(query.pageSize));
  return params;
}
