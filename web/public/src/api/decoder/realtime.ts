// 实时路由（`/api/v1/events` catch-up 页与 WebSocket 单事件帧）的 data 校验。
// 两条入口共用同一套事件防腐层；HTTP catch-up 只冻结 auction ID，单事件帧另外核对 world。

import {
  type PublicRealtimeEventResponse,
  PublicRealtimeEventResponseSchema,
  type PublicRealtimeResponse,
  PublicRealtimeResponseSchema,
} from "@auction/contracts/dto/response";
import { decode } from "@auction/contracts/wire";
import type { TransportResponse } from "@auction/web-shared/net/transport";
import { parseJson } from "@auction/web-shared/net/wire";
import { err, ok, type Result } from "@auction/web-shared/result";

import {
  anyValue,
  bidMechanism,
  decodeSuccess,
  int,
  isBool,
  matchesShape,
  nonnegative,
  object,
  positive,
  type Rules,
  string,
  time,
  uuid,
  world,
} from "./index";

/** 只带场次与版本号的状态事件。 */
const STATE_ONLY: Rules = { auction_id: uuid, state_version: positive };

/** 按 `kind@schema_version` 列出 payload 的精确同形键与单字段谓词；表外组合一律拒绝。 */
const PAYLOAD_RULES: Readonly<Record<string, Rules>> = {
  "auction.created@1": {
    auction_id: uuid,
    world_id: world,
    sequence: positive,
    state_version: positive,
  },
  "auction.preview_updated@1": {
    auction_id: uuid,
    preview_revision: nonnegative,
    item_count: nonnegative,
    manual_open: isBool,
    state_version: positive,
  },
  "preview_catalog_changed@1": { world, auction_id: uuid, preview_revision: positive },
  "auction.opened@1": {
    auction_id: uuid,
    world_id: world,
    state_version: positive,
    preview_revision: positive,
  },
  "auction.schedule_updated@1": {
    auction_id: uuid,
    world_id: world,
    scheduled_end_at: time,
    state_version: positive,
  },
  "auction.final_phase_entered@1": STATE_ONLY,
  "auction.early_settlement_requested@1": STATE_ONLY,
  "auction.cancelled@1": STATE_ONLY,
  "auction.settling@1": STATE_ONLY,
  "auction.settled@1": {
    auction_id: uuid,
    sold_count: nonnegative,
    unsold_count: nonnegative,
    state_version: positive,
  },
  "auction.settled@2": {
    auction_id: uuid,
    state_version: positive,
    policy_version: nonnegative,
    sold_count: nonnegative,
    unsold_count: nonnegative,
    obligation_count: positive,
  },
  "lot.bid_accepted@2": {
    auction_id: uuid,
    lot_id: uuid,
    bid_id: uuid,
    amount: positive,
    effective_end: time,
    state_version: positive,
    fact_index: positive,
    mechanism: bidMechanism,
  },
};

/** 解码旧版单拍卖 catch-up 页；共享 envelope 允许扩展，但 data/event/payload 必须精确同形。 */
export function decodeAuctionRealtimePage(
  response: TransportResponse,
  auctionId: string,
): Result<PublicRealtimeResponse, string> {
  return decodeSuccess(response, PublicRealtimeResponseSchema, (value) =>
    validAuctionRealtimePage(value, auctionId),
  );
}

/** 解码 WebSocket 的单事件文本帧，并复用 catch-up 页的严格事件防腐层。 */
export function decodeRealtimeEvent(
  message: string,
  auctionId: string,
  worldId: string,
): Result<PublicRealtimeEventResponse, string> {
  const parsed = parseJson(message);
  if (!parsed.ok) {
    return err("invalid_response");
  }
  const value = parsed.value;
  if (!validRealtimeEvent(value, auctionId) || !validRealtimeEventWorld(value, worldId)) {
    return err("invalid_response");
  }
  // JS 的 1.0 与 1 是同一个数；旧整数规范化在浏览器实现里是空操作。
  const decoded = decode(PublicRealtimeEventResponseSchema, value);
  return decoded.ok ? ok(decoded.value) : err("invalid_response");
}

function validAuctionRealtimePage(value: unknown, auctionId: string): boolean {
  const page = object(value);
  if (page === null) {
    return false;
  }
  return (
    matchesShape(page, {
      auction_id: anyValue,
      events: anyValue,
      next_after: nonnegative,
      has_more: isBool,
      refetch_required: isBool,
    }) &&
    string(page.auction_id) === auctionId &&
    uuid(auctionId) &&
    validRealtimeEvents(page.events, auctionId)
  );
}

function validRealtimeEvents(value: unknown, auctionId: string): boolean {
  return (
    Array.isArray(value) && value.every((event: unknown) => validRealtimeEvent(event, auctionId))
  );
}

function validRealtimeEvent(value: unknown, auctionId: string): boolean {
  const event = object(value);
  if (event === null) {
    return false;
  }
  if (
    !matchesShape(event, {
      event_id: uuid,
      stream_sequence: positive,
      kind: anyValue,
      schema_version: anyValue,
      payload: anyValue,
      created_at: time,
    })
  ) {
    return false;
  }
  const payload = object(event.payload);
  if (payload === null || string(payload.auction_id) !== auctionId) {
    return false;
  }
  const shape = `${string(event.kind)}@${int(event.schema_version)}`;
  const rules = Object.hasOwn(PAYLOAD_RULES, shape) ? PAYLOAD_RULES[shape] : undefined;
  if (rules === undefined || !matchesShape(payload, rules)) {
    return false;
  }
  // 第二版结算事件至少结算一件 lot；两个计数已由形状表保证为非负整数。
  return (
    shape !== "auction.settled@2" ||
    (int(payload.sold_count) ?? 0) + (int(payload.unsold_count) ?? 0) > 0
  );
}

/** 旧版 auction-specific WebSocket 还会把带 world 的事件与当前页面目标核对；HTTP catch-up
 * 只冻结 auction ID，因此该校验只由单事件帧入口调用。 */
function validRealtimeEventWorld(value: unknown, expectedWorld: string): boolean {
  const event = object(value);
  if (event === null) {
    return false;
  }
  const payload = object(event.payload);
  if (payload === null) {
    return false;
  }
  switch (string(event.kind)) {
    case "preview_catalog_changed":
      return string(payload.world) === expectedWorld;
    case "auction.created":
    case "auction.opened":
    case "auction.schedule_updated":
      return string(payload.world_id) === expectedWorld;
    default:
      // 其他已知事件通过上面的 auction_id 绑定；只有带 world 字段的事件需要再核对世界。
      return true;
  }
}
