// 竞价命令结果与代理授权命令结果的字段闭集、生命周期和转换历史校验。

import type { JsonObject } from "@auction/web-shared/net/wire";

import {
  anyValue,
  boolValue,
  int,
  isBool,
  matchesShape,
  object,
  positive,
  proxyMode,
  string,
  time,
  uuid,
} from "..";
import { validQuota, validTransitions } from "../account";

export function validBidCommand(value: unknown): boolean {
  const decoded = object(value);
  return decoded !== null && matchesShape(decoded, { bid: validBidResult });
}

function validBidResult(value: unknown): boolean {
  const decoded = object(value);
  if (decoded === null) return false;
  return matchesShape(decoded, {
    lot_id: uuid,
    current_price: positive,
    effective_end_at: time,
    state_version: positive,
    leading: isBool,
  });
}

/** 校验代理授权命令成功响应，并绑定 lot、上限、模式与降低上限后的形态。 */
export function validProxyCommand(
  value: unknown,
  lotId: string,
  expectedMaximum: number | null,
  expectedMode: string | null,
  lowered: boolean,
): boolean {
  const decoded = object(value);
  if (
    decoded === null ||
    !matchesShape(decoded, { authorization: anyValue }) ||
    !validCommandAuthorization(decoded.authorization ?? null)
  ) {
    return false;
  }
  const authorization = object(decoded.authorization ?? null);
  if (authorization === null) return false;
  const status = string(authorization.status);
  const bid = object(authorization.bid);
  return (
    string(authorization.lot_id) === lotId &&
    uuid(lotId) &&
    (expectedMaximum === null || int(authorization.maximum_amount) === expectedMaximum) &&
    (expectedMode === null || string(authorization.mode) === expectedMode) &&
    (lowered
      ? status === "active" && !Object.hasOwn(authorization, "bid")
      : (status === "active" || status === "exhausted") &&
        Object.hasOwn(authorization, "bid") &&
        bid !== null &&
        string(bid.lot_id) === lotId &&
        boolValue(bid.leading) === (status === "active"))
  );
}

function validCommandAuthorization(value: unknown): boolean {
  const decoded = object(value);
  if (decoded === null) return false;
  return (
    matchesShape(
      decoded,
      {
        authorization_id: uuid,
        lot_id: uuid,
        authorization_sequence: positive,
        usage_number: positive,
        mode: proxyMode,
        maximum_amount: positive,
        quota: anyValue,
        transitions: anyValue,
        status: anyValue,
        state_version: positive,
      },
      { terminal_reason: anyValue, bid: validBidResult },
    ) &&
    validQuota(decoded.quota, int(decoded.usage_number)) &&
    validLifecycle(decoded) &&
    validTransitions(decoded.transitions, decoded)
  );
}

function validLifecycle(value: JsonObject): boolean {
  const status = string(value.status);
  const reason = string(value.terminal_reason);
  switch (status) {
    case "active":
      return !Object.hasOwn(value, "terminal_reason");
    case "exhausted":
      return reason === "strictly_defeated" || reason === "ranked_below";
    case "frozen":
      return reason === "eligibility_lost";
    case "closed":
      return reason === "competition_closed";
    default:
      return false;
  }
}
