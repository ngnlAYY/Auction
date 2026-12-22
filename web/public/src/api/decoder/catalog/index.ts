// 首屏外壳需要的公开解码入口（世界、当前场次、拍卖目录）。只给按需页面用的解码器与各自的校验
// 放在同一模块，避免经本门面进入入口分块。

import { type WorldsResponse, WorldsResponseSchema } from "@auction/contracts/dto/public/account";
import {
  type AuctionListResponse,
  type AuctionSummaryV2Response,
  type CurrentAuctionResponse,
  CurrentAuctionResponseSchema,
  type SettledAuctionSummaryResponse,
  SettledAuctionSummaryResponseSchema,
} from "@auction/contracts/dto/public/catalog/auction";
import type { TransportResponse } from "@auction/web-shared/net/transport";
import type { Result } from "@auction/web-shared/result";

import { decodeSuccess } from "..";
import {
  AUCTION_LIST_SCHEMA,
  AUCTION_LIST_V2_SCHEMA,
  validAuctionList,
  validCurrentAuctionResponse,
  validSettledAuctionSummary,
  validWorlds,
} from "./auction";

/** 解码世界目录；世界 ID 是动态 key，但每个 value 的字段闭集固定。 */
export function decodeWorlds(response: TransportResponse): Result<WorldsResponse, string> {
  return decodeSuccess(response, WorldsResponseSchema, validWorlds);
}

/** 解码指定世界的当前拍卖，并把响应中的 world 与请求目标绑定。请求总是带
 * `include=proxy_default_mode`，因此条目必须含冻结策略的代理默认模式。 */
export function decodeCurrentAuction(
  response: TransportResponse,
  worldId: string,
): Result<CurrentAuctionResponse, string> {
  return decodeSuccess(response, CurrentAuctionResponseSchema, (value) =>
    validCurrentAuctionResponse(value, worldId),
  );
}

/** 解码按 ID 请求的已结算场次摘要，并拒绝错场响应。 */
export function decodeSettledAuctionSummary(
  response: TransportResponse,
  auctionId: string,
): Result<SettledAuctionSummaryResponse, string> {
  return decodeSuccess(response, SettledAuctionSummaryResponseSchema, (value) =>
    validSettledAuctionSummary(value, auctionId),
  );
}

/** 解码拍卖目录编号页，并恢复旧浏览器对 status/world 查询条件的响应绑定。 */
export function decodeAuctionList(
  response: TransportResponse,
  worldId: string | null,
  status: string,
): Result<AuctionListResponse, string> {
  return decodeSuccess(response, AUCTION_LIST_SCHEMA, (value) =>
    validAuctionList(value, worldId, status, false),
  );
}

/** v2 独立扩展摘要字段闭集；v1 仍拒绝论坛地址字段。 */
export function decodeAuctionListV2(
  response: TransportResponse,
  worldId: string | null,
  status: string,
): Result<AuctionListResponse<AuctionSummaryV2Response>, string> {
  return decodeSuccess(response, AUCTION_LIST_V2_SCHEMA, (value) =>
    validAuctionList(value, worldId, status, true),
  );
}
