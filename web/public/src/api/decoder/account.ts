// 账户路由（`/api/v1/me/*` 与代理授权投影）的 data 校验。
// `validQuota` / `validTransitions` 同时服务 lot 路由的命令授权投影，以导出符号共享，
// 避免同一代理生命周期谓词出现两份实现。

import {
  type PublicMyBidsResponse,
  PublicMyBidsResponseSchema,
  type PublicMyProxyResponse,
  PublicMyProxyResponseSchema,
} from "@auction/contracts/dto/public/account";
import type { TransportResponse } from "@auction/web-shared/net/transport";
import type { JsonObject } from "@auction/web-shared/net/wire";
import type { Result } from "@auction/web-shared/result";

import {
  anyValue,
  bidMechanism,
  boolValue,
  decodeSuccess,
  int,
  isBool,
  matchesShape,
  nonemptyMode,
  nonnegative,
  object,
  optionalInt,
  optionalString,
  positive,
  proxyMode,
  proxyStatus,
  string,
  time,
  timeValue,
  uuid,
} from ".";

/** 解码当前用户的竞价与代理历史页。 */
export function decodeMyBids(response: TransportResponse): Result<PublicMyBidsResponse, string> {
  return decodeSuccess(response, PublicMyBidsResponseSchema, validMyBids);
}

/** 解码当前用户对指定 lot 的代理授权投影。 */
export function decodeMyProxy(
  response: TransportResponse,
  lotId: string,
): Result<PublicMyProxyResponse, string> {
  return decodeSuccess(response, PublicMyProxyResponseSchema, (value) =>
    validMyProxy(value, lotId),
  );
}

function validMyBids(value: unknown): boolean {
  const decoded = object(value);
  if (decoded === null) {
    return false;
  }
  const bids = decoded.bids;
  const proxies = decoded.proxies;
  return (
    matchesShape(decoded, {
      bids: anyValue,
      proxies: anyValue,
      bid_total: nonnegative,
      proxy_total: nonnegative,
      page: positive,
      bid_page: positive,
      proxy_page: positive,
      page_size: positive,
    }) &&
    Array.isArray(bids) &&
    bids.every(validAccountBid) &&
    Array.isArray(proxies) &&
    proxies.every((proxy) => validOwnedProxy(proxy, null, false)) &&
    // 服务端保证每页条数不超过页长与总数；客户端同样失败关闭。
    bids.length <= (int(decoded.page_size) ?? 0) &&
    proxies.length <= (int(decoded.page_size) ?? 0) &&
    bids.length <= (int(decoded.bid_total) ?? 0) &&
    proxies.length <= (int(decoded.proxy_total) ?? 0)
  );
}

function validMyProxy(value: unknown, lotId: string): boolean {
  const decoded = object(value);
  if (decoded === null || !matchesShape(decoded, { authorization: anyValue })) {
    return false;
  }
  const authorization = decoded.authorization;
  return authorization === null || validOwnedProxy(authorization, lotId, true);
}

function validOwnedBid(value: unknown): boolean {
  return validOwnedBidWithEquipment(value, true);
}

function validAccountBid(value: unknown): boolean {
  return validOwnedBidWithEquipment(value, false);
}

function validOwnedBidWithEquipment(value: unknown, trimmedEquipment: boolean): boolean {
  const decoded = object(value);
  if (decoded === null) {
    return false;
  }
  return (
    matchesShape(decoded, {
      id: uuid,
      auction_id: uuid,
      lot_id: uuid,
      lot_number: positive,
      amount: positive,
      accepted_state_version: positive,
      fact_index: positive,
      mechanism: bidMechanism,
      created_at: time,
      leading: isBool,
      equipment: anyValue,
    }) && validOwnedEquipment(decoded.equipment, trimmedEquipment)
  );
}

function validOwnedProxy(value: unknown, lotId: string | null, trimmedEquipment: boolean): boolean {
  const decoded = object(value);
  if (decoded === null) {
    return false;
  }
  const bidPresent = Object.hasOwn(decoded, "bid");
  const bid = object(decoded.bid);
  if (
    !matchesShape(
      decoded,
      {
        authorization_id: uuid,
        auction_id: uuid,
        lot_id: uuid,
        lot_number: positive,
        authorization_sequence: positive,
        usage_number: positive,
        mode: proxyMode,
        maximum_amount: positive,
        quota: anyValue,
        transitions: anyValue,
        status: anyValue,
        state_version: positive,
        created_at: time,
        updated_at: time,
        equipment: anyValue,
        capabilities: validCapabilities,
      },
      { bid: validOwnedBid, invalid_reason: anyValue, terminal_reason: anyValue },
    ) ||
    (lotId !== null && string(decoded.lot_id) !== lotId) ||
    !validQuota(decoded.quota, int(decoded.usage_number)) ||
    !validOwnedLifecycle(decoded) ||
    !validTransitions(decoded.transitions, decoded) ||
    // 服务端投影拒绝晚于创建时间的更新时间；浏览器信任边界保持同一顺序。
    (timeValue(decoded.created_at) ?? 0) > (timeValue(decoded.updated_at) ?? 0) ||
    !validOwnedEquipment(decoded.equipment, trimmedEquipment) ||
    (bidPresent && string(bid?.mechanism) !== "proxy") ||
    (bidPresent &&
      (string(bid?.auction_id) !== string(decoded.auction_id) ||
        string(bid?.lot_id) !== string(decoded.lot_id) ||
        int(bid?.lot_number) !== int(decoded.lot_number)))
  ) {
    return false;
  }
  const status = string(decoded.status);
  const capabilities = object(decoded.capabilities);
  if (status !== "active") {
    return (
      capabilities !== null &&
      boolValue(capabilities.can_lower) === false &&
      boolValue(capabilities.waiting) === false &&
      boolValue(capabilities.at_maximum) === false
    );
  }
  const activeBid = object(decoded.bid);
  if (activeBid === null) {
    return false;
  }
  return (
    capabilities !== null &&
    boolValue(activeBid.leading) !== boolValue(capabilities.waiting) &&
    (boolValue(capabilities.waiting) !== true || string(decoded.mode) === "slow")
  );
}

/** 转换历史必须覆盖完整的版本链，且末项与当前授权一致。 */
export function validTransitions(value: unknown, authorization: JsonObject): boolean {
  if (!Array.isArray(value)) {
    return false;
  }
  const transitions = value;
  const stateVersion = int(authorization.state_version);
  if (stateVersion === null) {
    return false;
  }
  if (transitions.length !== stateVersion || transitions.length === 0) {
    return false;
  }
  let previous: JsonObject | null = null;
  for (let index = 0; index < transitions.length; index += 1) {
    const transition = object(transitions[index]);
    if (transition === null || !validTransition(transition, index + 1)) {
      return false;
    }
    // 生命周期只能从 created 开始：state_version == 1 时没有前驱可供对照，
    // 与服务端解码器同一信任边界，防止伪造的历史链通过。
    if (index === 0 && string(transition.kind) !== "created") {
      return false;
    }
    if (previous !== null) {
      const currentTime = timeValue(transition.created_at);
      const previousTime = timeValue(previous.created_at);
      if (
        optionalInt(transition, "old_maximum_amount") !==
          optionalInt(previous, "new_maximum_amount") ||
        optionalString(transition, "old_mode") !== optionalString(previous, "new_mode") ||
        optionalString(transition, "old_status") !== optionalString(previous, "new_status") ||
        (currentTime !== null && previousTime !== null && currentTime < previousTime)
      ) {
        return false;
      }
    }
    previous = transition;
  }
  if (previous === null) {
    return false;
  }
  return (
    optionalInt(previous, "new_maximum_amount") === int(authorization.maximum_amount) &&
    optionalString(previous, "new_mode") === string(authorization.mode) &&
    optionalString(previous, "new_status") === string(authorization.status) &&
    optionalString(previous, "reason") === optionalString(authorization, "terminal_reason") &&
    int(previous.resulting_state_version) === stateVersion
  );
}

function validTransition(value: JsonObject, number: number): boolean {
  if (
    !matchesShape(value, {
      transition_number: anyValue,
      kind: anyValue,
      old_maximum_amount: anyValue,
      new_maximum_amount: positive,
      old_mode: anyValue,
      new_mode: proxyMode,
      old_status: anyValue,
      new_status: proxyStatus,
      reason: anyValue,
      resulting_state_version: anyValue,
      created_at: time,
    }) ||
    int(value.transition_number) !== number ||
    int(value.resulting_state_version) !== number
  ) {
    return false;
  }
  const oldState =
    positive(value.old_maximum_amount) &&
    proxyMode(value.old_mode) &&
    proxyStatus(value.old_status);
  switch (string(value.kind)) {
    case "created":
      return (
        number === 1 &&
        value.old_maximum_amount === null &&
        value.old_mode === null &&
        value.old_status === null &&
        string(value.new_status) === "active" &&
        value.reason === null
      );
    case "lowered": {
      const newMaximum = int(value.new_maximum_amount);
      const oldMaximum = optionalInt(value, "old_maximum_amount");
      return (
        oldState &&
        newMaximum !== null &&
        oldMaximum !== null &&
        newMaximum < oldMaximum &&
        string(value.old_mode) === string(value.new_mode) &&
        string(value.old_status) === "active" &&
        string(value.new_status) === "active" &&
        value.reason === null
      );
    }
    case "final_fast":
      return (
        oldState &&
        int(value.new_maximum_amount) === optionalInt(value, "old_maximum_amount") &&
        string(value.old_mode) === "slow" &&
        string(value.new_mode) === "fast" &&
        string(value.old_status) === "active" &&
        string(value.new_status) === "active" &&
        value.reason === null
      );
    case "exhausted": {
      const reason = string(value.reason);
      return (
        unchangedActive(value) &&
        string(value.new_status) === "exhausted" &&
        (reason === "strictly_defeated" || reason === "ranked_below")
      );
    }
    case "frozen":
      return (
        unchangedActive(value) &&
        string(value.new_status) === "frozen" &&
        string(value.reason) === "eligibility_lost"
      );
    case "closed":
      return (
        unchangedActive(value) &&
        string(value.new_status) === "closed" &&
        string(value.reason) === "competition_closed"
      );
    default:
      return false;
  }
}

function unchangedActive(value: JsonObject): boolean {
  return (
    positive(value.old_maximum_amount) &&
    int(value.new_maximum_amount) === optionalInt(value, "old_maximum_amount") &&
    proxyMode(value.old_mode) &&
    string(value.old_mode) === string(value.new_mode) &&
    string(value.old_status) === "active"
  );
}

function validOwnedLifecycle(value: JsonObject): boolean {
  switch (string(value.status)) {
    case "active":
      return !Object.hasOwn(value, "terminal_reason") && !Object.hasOwn(value, "invalid_reason");
    case "exhausted": {
      const terminalReason = string(value.terminal_reason);
      return (
        (terminalReason === "strictly_defeated" || terminalReason === "ranked_below") &&
        string(value.invalid_reason) === "outbid"
      );
    }
    case "frozen":
      return (
        string(value.terminal_reason) === "eligibility_lost" &&
        string(value.invalid_reason) === "frozen"
      );
    case "closed":
      return (
        string(value.terminal_reason) === "competition_closed" &&
        string(value.invalid_reason) === "closed"
      );
    default:
      return false;
  }
}

function validOwnedEquipment(value: unknown, trimmed: boolean): boolean {
  const decoded = object(value);
  return (
    decoded !== null &&
    matchesShape(decoded, { name: anyValue, category: anyValue }) &&
    nonemptyMode(decoded.name, trimmed) &&
    nonemptyMode(decoded.category, trimmed)
  );
}

/** quota 的 `limit = 0` 表示无限；非零时用量不得超过上限，且不小于授权的使用序号。 */
export function validQuota(value: unknown, usageNumber: number | null): boolean {
  const decoded = object(value);
  if (decoded === null) {
    return false;
  }
  const used = int(decoded.used);
  const limit = int(decoded.limit);
  return (
    matchesShape(decoded, { used: positive, limit: nonnegative }) &&
    (limit === 0 || (used !== null && limit !== null && used <= limit)) &&
    (usageNumber === null || (used !== null && used >= usageNumber))
  );
}

function validCapabilities(value: unknown): boolean {
  const decoded = object(value);
  if (decoded === null) {
    return false;
  }
  const canLower = boolValue(decoded.can_lower);
  const waiting = boolValue(decoded.waiting);
  const atMaximum = boolValue(decoded.at_maximum);
  return (
    matchesShape(decoded, { can_lower: isBool, waiting: isBool, at_maximum: isBool }) &&
    !(atMaximum === true && (canLower === true || waiting === true))
  );
}
