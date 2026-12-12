// 寄售公开目录的纯排序映射、状态徽标与列表行展示投影，不含 JSX 且不触及能力入口。

import type {
  ListingSummaryV2,
  PublicListingStateV2,
} from "@auction/contracts/dto/public/consignment/listing-v2";
import { rustTrim } from "@auction/web-shared/text";
import { badgeClass } from "@auction/web-shared/ui/components/badge";
import { formatCreditAmount, formatCreditAmountFull } from "@auction/web-shared/ui/format";
import { t } from "@auction/web-shared/ui/i18n";

import type { ConsignmentCatalogSort } from "../../api/consignment-catalog";
import { catalogCategoryKey, catalogCategoryLabel } from "../catalog/presentation";
import { consignmentWorldLabel } from "./filter-query";
import { listingModeKey } from "./labels";
import { purchaseHref } from "./order-labels";
import { consignmentLevelLabel, publicListingStateLabel } from "./read-view";

export interface CatalogRowPresentation {
  readonly detailsHref: string;
  readonly notePreview: { readonly raw: string; readonly compact: string } | null;
  readonly categoryLabel: string;
  readonly levelLabel: string;
  readonly worldLabel: string;
  readonly modeLabel: string;
  readonly sellerLabel: string;
  readonly priceLabel: string;
  readonly fullPrice: string;
  readonly abbreviatedPrice: boolean;
  readonly stateBadgeClass: string;
  readonly stateLabel: string;
  readonly noticeText: string | null;
  readonly purchaseHref: string;
}

/** 计算等级或价格列的当前排序箭头方向。 */
export function sortArrowDirection(
  sort: ConsignmentCatalogSort,
  field: "level" | "price",
): "asc" | "desc" | "none" {
  if (field === "level") {
    if (sort === "level_asc") return "asc";
    if (sort === "level_desc") return "desc";
    return "none";
  }
  if (sort === "price_asc") return "asc";
  if (sort === "price_desc") return "desc";
  return "none";
}

/** 将排序箭头方向映射为表头 `aria-sort` 值。 */
export function ariaSortValue(
  direction: "asc" | "desc" | "none",
): "ascending" | "descending" | "none" {
  if (direction === "asc") return "ascending";
  if (direction === "desc") return "descending";
  return "none";
}

/** 根据当前排序与点击列计算下一次排序方式。 */
export function nextCatalogSort(
  sort: ConsignmentCatalogSort,
  field: "level" | "price",
): ConsignmentCatalogSort {
  if (field === "level") {
    return sort === "level_desc" ? "level_asc" : "level_desc";
  }
  return sort === "price_asc" ? "price_desc" : "price_asc";
}

/** 公开寄售挂单状态的徽标样式类；`wrap` 供窄列表格单元格换行显示完整状态文字。 */
export function stateBadgeClass(state: PublicListingStateV2, wrap = false): string {
  switch (state) {
    case "available":
      return badgeClass("ok", { wrap });
    case "awaiting_deposit":
      return badgeClass("warn", { wrap });
    default:
      return badgeClass("neutral", { wrap });
  }
}

/** “开放砍价”徽标（信息语气）。 */
export const OFFERS_BADGE_CLASS = badgeClass("info");

/** 不可交易徽标（危险语气）。 */
export const UNTRADEABLE_BADGE_CLASS = badgeClass("danger");

/** 挂单模式徽标：代管用信息语气，直售用中性。 */
export function modeBadgeClass(mode: "consigned" | "direct"): string {
  return badgeClass(mode === "consigned" ? "info" : "neutral");
}

/** 判断点击事件目标是否位于行内交互控件中，避免误触打开预览抽屉。 */
export function isInteractiveTarget(target: EventTarget | null): boolean {
  if (target === null || typeof target !== "object") return false;
  if ("closest" in target && typeof target.closest === "function") {
    return target.closest("a, button, input, select, textarea") !== null;
  }
  return false;
}

function compactListingNote(
  raw: string | null,
): { readonly raw: string; readonly compact: string } | null {
  if (raw === null) return null;
  const compact = rustTrim(raw.replace(/\s+/gu, " "));
  return compact === "" ? null : { raw, compact };
}

function listingNoticeText(listing: ListingSummaryV2): string | null {
  if (listing.mode === "direct") return t("consignment-direct-notice");
  // 等待到货时状态徽标已完整表达同一信息，列表不再重复渲染同义提示行（详情页仍保留）。
  return null;
}

/** 构造寄售目录行所需的展示文本与样式类投影。 */
export function buildCatalogRowPresentation(listing: ListingSummaryV2): CatalogRowPresentation {
  const priceLabel = formatCreditAmount(listing.price);
  const fullPrice = formatCreditAmountFull(listing.price);
  return {
    detailsHref: `/consignment/listings/${listing.listing_id}`,
    notePreview: compactListingNote(listing.note),
    categoryLabel: catalogCategoryLabel(catalogCategoryKey(listing.category)),
    levelLabel: consignmentLevelLabel(listing.level),
    worldLabel: consignmentWorldLabel(listing.world_id),
    modeLabel: t(listingModeKey(listing.mode)),
    sellerLabel: listing.seller_verified
      ? listing.seller_name
      : `${listing.seller_name} · ${t("consignment-seller-unverified")}`,
    priceLabel,
    fullPrice,
    abbreviatedPrice: priceLabel !== `${fullPrice}c`,
    stateBadgeClass: stateBadgeClass(listing.state, true),
    stateLabel: publicListingStateLabel(listing.state),
    noticeText: listingNoticeText(listing),
    purchaseHref: purchaseHref(listing.listing_id),
  };
}
