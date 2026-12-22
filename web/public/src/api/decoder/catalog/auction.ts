// 场次、当前拍卖与拍卖目录页的字段闭集、响应绑定、状态组合和分页形状校验。

import {
  AuctionSummaryResponseSchema,
  AuctionSummaryV2ResponseSchema,
  auctionListResponseSchema,
} from "@auction/contracts/dto/public/catalog/auction";

import { parseStrictRfc3339 } from "../../session/rfc3339";
import {
  accountNonempty,
  anyValue,
  boolValue,
  int,
  isBool,
  matchesShape,
  nonnegative,
  nullable,
  object,
  positive,
  proxyMode,
  type Rules,
  rawNonemptyStr,
  string,
  time,
  uuid,
  world,
} from "..";

export const AUCTION_LIST_SCHEMA = auctionListResponseSchema(AuctionSummaryResponseSchema);
export const AUCTION_LIST_V2_SCHEMA = auctionListResponseSchema(AuctionSummaryV2ResponseSchema);

/** 编号页外壳的三个分页字段；各编号页形状在此之上追加自己的键。 */
export const NUMBERED_PAGE_RULES: Rules = {
  page: positive,
  page_size: positive,
  total: nonnegative,
};

const AUCTION_SUMMARY_TIMES: Rules = {
  opened_at: time,
  final_phase_at: time,
  effective_end_at: time,
  settled_at: time,
};

/** 校验世界目录的动态 key 与固定 value 字段闭集。 */
export function validWorlds(value: unknown): boolean {
  const worlds = object(value);
  if (worlds === null) return false;
  if (!matchesShape(worlds, { worlds: anyValue })) return false;
  const entries = object(worlds.worlds);
  if (entries === null) return false;
  return Object.entries(entries).every(([name, entry]) => {
    const status = object(entry);
    return status !== null && rawNonemptyStr(name) && matchesShape(status, { enabled: isBool });
  });
}

/** 校验当前拍卖响应的外层闭集，并绑定请求的世界。 */
export function validCurrentAuctionResponse(value: unknown, worldId: string): boolean {
  const response = object(value);
  if (response === null) return false;
  const auction = response.auction;
  return (
    matchesShape(response, { auction: anyValue }) &&
    (auction === null || validCurrentAuction(auction, worldId))
  );
}

function validCurrentAuction(value: unknown, worldId: string): boolean {
  const auction = object(value);
  if (auction === null) return false;
  if (
    !matchesShape(
      auction,
      {
        id: uuid,
        world: anyValue,
        number: positive,
        status: anyValue,
        opens_at: time,
        scheduled_ends_at: nullable(time),
        presentation_mode: anyValue,
        bidding_open: isBool,
        preview_revision: nonnegative,
        // 冻结策略的代理默认模式决定代理新建表单的初始选项；缺失或闭集外的值整条拒绝。
        proxy_default_mode: proxyMode,
      },
      { final_restriction: anyValue },
    ) ||
    string(auction.world) !== worldId
  ) {
    return false;
  }
  const presentationMode = string(auction.presentation_mode);
  const status = string(auction.status);
  const biddingOpen = boolValue(auction.bidding_open);
  if (presentationMode === "preview" || presentationMode === "opening") {
    return status === "preview" && biddingOpen === false && auction.scheduled_ends_at === null;
  }
  if (presentationMode === "live") {
    return (
      status === "live" || status === "final" || (status === "settling" && biddingOpen === false)
    );
  }
  return false;
}

/** 长缓存摘要只接受与请求 ID 相符的公开场次数据。 */
export function validSettledAuctionSummary(value: unknown, auctionId: string): boolean {
  const summary = object(value);
  if (summary === null) return false;
  return (
    matchesShape(summary, {
      id: anyValue,
      world,
      sequence: positive,
      effective_end_at: nullable(utcInstant),
    }) &&
    string(summary.id) === auctionId &&
    uuid(auctionId)
  );
}

function utcInstant(value: unknown): boolean {
  return typeof value === "string" && value.endsWith("Z") && parseStrictRfc3339(value) !== null;
}

/** 校验拍卖目录编号页及逐项响应绑定。 */
export function validAuctionList(
  value: unknown,
  worldId: string | null,
  status: string,
  withForumUrl: boolean,
): boolean {
  const page = object(value);
  if (page === null) return false;
  const auctions = page.auctions;
  if (!matchesShape(page, { ...NUMBERED_PAGE_RULES, auctions: anyValue })) return false;
  if (!Array.isArray(auctions)) return false;
  return auctions.every((auction: unknown) =>
    validAuctionSummary(auction, worldId, status, withForumUrl),
  );
}

function validAuctionSummary(
  value: unknown,
  worldId: string | null,
  status: string,
  withForumUrl: boolean,
): boolean {
  const auction = object(value);
  if (auction === null) return false;
  const optional = withForumUrl
    ? { ...AUCTION_SUMMARY_TIMES, forum_thread_url: forumThreadUrl }
    : AUCTION_SUMMARY_TIMES;
  if (
    !matchesShape(
      auction,
      {
        id: uuid,
        world_id: accountNonempty,
        sequence: positive,
        status: anyValue,
        scheduled_open_at: time,
        lot_count: nonnegative,
        sold_count: nonnegative,
        unsold_count: nonnegative,
        sold_amount: nonnegative,
        state_version: positive,
      },
      optional,
    ) ||
    string(auction.status) !== status ||
    (worldId !== null && string(auction.world_id) !== worldId)
  ) {
    return false;
  }
  const sold = int(auction.sold_count);
  const unsold = int(auction.unsold_count);
  const lotCount = int(auction.lot_count);
  return sold !== null && unsold !== null && lotCount !== null && sold + unsold <= lotCount;
}

function forumThreadUrl(value: unknown): boolean {
  return typeof value === "string" && validForumUrl(value);
}

/** 外部链接只接受无用户信息的 HTTPS URL，避免损坏投影把危险 scheme 注入浏览器。Rust 的
 * `url` 解析会把显式的空密码规范化为没有密码，因此 `password()` 为 `None` 时无需另查原文。 */
export function validForumUrl(value: string): boolean {
  try {
    const url = new URL(value);
    return (
      url.protocol === "https:" && url.hostname !== "" && url.username === "" && url.password === ""
    );
  } catch {
    return false;
  }
}
