// 寄售本人读取与卖家写入共用的会话传输、无缓存响应和安全错误投影。

import type { JsonFieldPolicy } from "@auction/web-shared/net/wire";
import { err, ok, type Result } from "@auction/web-shared/result";
import type { GenericSchema } from "valibot";

import type { CommandError } from "./commands";
import {
  type ConsignmentRequest,
  type ConsignmentSuccessStatus,
  requestConsignment,
} from "./consignment-transport";

export { validConsignmentUuid } from "./consignment-transport";

const HTTP_ERRORS = new Set([
  "action_not_allowed",
  "already_open",
  "anonymous_listing_unsupported",
  "body_too_large",
  "bot_party",
  "command_id_conflict",
  "command_not_found",
  "comment_not_allowed",
  "consignment_disabled",
  "consignment_unavailable",
  "custody_unproven",
  "equipment_busy",
  "equipment_committed",
  "fee_changed",
  "funding_unavailable",
  "history_alias_conflict",
  "history_owner_mismatch",
  "history_unproven",
  "invalid_command_id",
  "invalid_equipment_url",
  "invalid_expected_user_id",
  "invalid_listing_id",
  "invalid_listing_request",
  "invalid_price",
  "invalid_query",
  "invalid_reason",
  "listing_limit_reached",
  "listing_not_active",
  "listing_not_found",
  "mail_unavailable",
  "offer_already_open",
  "offer_expired",
  "offer_not_found",
  "offer_not_pending",
  "offers_disabled",
  "operations_hold",
  "origin_forbidden",
  "outcome_unknown",
  "participant_ineligible",
  "price_not_lower",
  "rate_limited",
  "registration_rate_limited",
  "season_closed",
  "self_offer",
  "session_changed",
  "stale_version",
  "storage_unavailable",
  "timeout",
  "unauthenticated",
  "unsupported_media_type",
  "version_conflict",
  "world_unavailable",
]);
/** 只暴露 HTTP 状态及安全的错误分类；保留合同的逐码结果。 */
export type ConsignmentPrivateError = CommandError;

/** 成功的回执与投影必须绑定本次请求；对不上时按结果未知的 `invalid_response` 处理。 */
export function rejectUnbound<T>(
  result: Result<T, ConsignmentPrivateError>,
  status: number,
  unbound: (value: T) => boolean,
): Result<T, ConsignmentPrivateError> {
  return result.ok && unbound(result.value) ? err({ status, code: "invalid_response" }) : result;
}

/** 本人读写：绑定预期身份并观察会话失效；契约见 `requestConsignment`。 */
export async function requestPrivateConsignment<T>(
  userId: string,
  url: string,
  request: ConsignmentRequest,
  status: ConsignmentSuccessStatus,
  schema: GenericSchema<unknown, T>,
  signal: AbortSignal,
  integerPaths: NonNullable<JsonFieldPolicy["integerPaths"]>,
  errorCodes: ReadonlySet<string> = HTTP_ERRORS,
): Promise<Result<T, ConsignmentPrivateError>> {
  const result = await requestConsignment({
    userId,
    url,
    request,
    statuses: [status],
    schema,
    integerPaths,
    errorCodes,
    signal,
  });
  return result.ok ? ok(result.value.value) : result;
}

/** 免会话端点：不带身份头、不观察会话，断流时保留已到达的 HTTP 状态；匿名读取可显式不带 Cookie。 */
export async function requestSessionlessConsignment<T>(
  url: string,
  request: ConsignmentRequest,
  status: ConsignmentSuccessStatus,
  schema: GenericSchema<unknown, T>,
  signal: AbortSignal,
  integerPaths: NonNullable<JsonFieldPolicy["integerPaths"]>,
  omitCredentials = false,
): Promise<Result<T, ConsignmentPrivateError>> {
  const result = await requestConsignment({
    userId: null,
    url,
    request,
    statuses: [status],
    schema,
    integerPaths,
    errorCodes: HTTP_ERRORS,
    signal,
    omitCredentials,
  });
  return result.ok ? ok(result.value.value) : result;
}
