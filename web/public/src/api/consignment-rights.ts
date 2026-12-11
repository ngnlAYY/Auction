// 受限权利的 Public 请求：找回、挑战、核验、当前权利与续办。
//
// 权利人没有登录会话，请求不带预期身份头；会话令牌只在 HttpOnly 的 `hv_right` Cookie 里，
// 脚本既读不到也不转发。定位符与挑战码只进这一次请求正文，不进地址、存储或错误。

import {
  type ChallengeRightRequest,
  ChallengeRightRequestSchema,
  type ClaimRightRequest,
  ClaimRightRequestSchema,
  type LocateRightRequest,
  LocateRightRequestSchema,
  type RightChallengeAccepted,
  RightChallengeAcceptedSchema,
  type RightClaimReceipt,
  RightClaimReceiptSchema,
  type RightVerifiedGrant,
  RightVerifiedGrantSchema,
  type RightView,
  RightViewSchema,
  type VerifyRightRequest,
  VerifyRightRequestSchema,
} from "@auction/contracts/dto/public/consignment/rights";
import { ConsignmentUuidSchema } from "@auction/contracts/dto/public/consignment/scalar";
import { decode } from "@auction/contracts/wire";
import type { JsonFieldPolicy } from "@auction/web-shared/net/wire";
import { err, ok, type Result } from "@auction/web-shared/result";
import type { GenericSchema } from "valibot";

import { type CommandError, commandNotSent } from "./commands";
import {
  type ConsignmentReply,
  type ConsignmentSuccessStatus,
  requestConsignment,
} from "./consignment-transport";

const RIGHTS = "/api/v2/consignment/rights";
const VERSION_PATHS = [["data", "right_version"]] as const;

// 前置守卫与输入解码在查账本之前拒绝本次请求：重放期间不能据此否定原提交（不变量 1、6）。
const PRE_LEDGER_COMMON_REJECTIONS: Readonly<Record<string, number>> = {
  invalid_request: 400,
  origin_forbidden: 403,
  body_too_large: 413,
  unsupported_media_type: 415,
  rate_limited: 429,
};
const GUARD_REJECTIONS: Readonly<Record<string, number>> = {
  ...PRE_LEDGER_COMMON_REJECTIONS,
  unauthenticated: 401,
};
const COMMON_REJECTIONS: Readonly<Record<string, number>> = {
  ...PRE_LEDGER_COMMON_REJECTIONS,
  command_id_conflict: 409,
};
/** 权利写操作的种类。 */
export type RightWrite = "locate" | "challenge" | "verify" | "claim";
const REJECTIONS: Readonly<Record<RightWrite, Readonly<Record<string, number>>>> = {
  locate: COMMON_REJECTIONS,
  challenge: COMMON_REJECTIONS,
  verify: { ...COMMON_REJECTIONS, challenge_invalid: 403 },
  claim: {
    ...COMMON_REJECTIONS,
    unauthenticated: 401,
    action_not_allowed: 403,
    stale_version: 409,
    right_expired: 409,
  },
};

const ERROR_CODES = new Set([
  ...Object.keys(REJECTIONS.claim),
  ...Object.keys(REJECTIONS.verify),
  "command_not_found",
  "outcome_unknown",
  "rights_unavailable",
  "timeout",
]);

/** 只暴露 HTTP 状态与安全分类；不回显服务端说明正文。 */
export type RightsError = CommandError;

/**
 * 不变量 1、6：本地未发送或首次提交在完整外壳中的可信拒绝才可结案；
 * 重放期间的前置守卫拒绝（429/401/403/413/415/command_not_sent 等）未查账本，保留原命令。
 */
export function rightWriteRejected(
  operation: RightWrite,
  error: RightsError,
  replay = false,
): boolean {
  if (commandNotSent(error)) return !replay;
  if (replay && GUARD_REJECTIONS[error.code] === error.status) return false;
  return REJECTIONS[operation][error.code] === error.status;
}

function requestRights<T>(
  path: string,
  body: object | null,
  statuses: readonly ConsignmentSuccessStatus[],
  schema: GenericSchema<unknown, T>,
  signal: AbortSignal,
  integerPaths: NonNullable<JsonFieldPolicy["integerPaths"]> = [],
): Promise<Result<ConsignmentReply<T>, RightsError>> {
  // 权利人没有登录会话：无身份头、不观察会话；正文断流时状态归零，页面按状态分支不能据此认定已拒绝。
  return requestConsignment({
    userId: null,
    url: `${RIGHTS}${path}`,
    request: body === null ? { method: "GET" } : { method: "POST", body },
    statuses,
    schema,
    integerPaths,
    errorCodes: ERROR_CODES,
    signal,
    zeroStalledStatus: true,
  });
}

async function accepted<T>(
  request: Promise<Result<ConsignmentReply<T>, RightsError>>,
): Promise<Result<T, RightsError>> {
  const result = await request;
  return result.ok ? ok(result.value.value) : result;
}

/** 按游戏身份找回定位符指引；真实、虚拟与未匹配目标同形。 */
export function locateRight(
  command: LocateRightRequest,
  signal: AbortSignal,
): Promise<Result<RightChallengeAccepted, RightsError>> {
  const decoded = decode(LocateRightRequestSchema, command);
  if (!decoded.ok) return Promise.resolve(err({ status: 400, code: "invalid_request" }));
  return accepted(
    requestRights("/locators", decoded.value, [202], RightChallengeAcceptedSchema, signal),
  );
}

/** 按权利定位符请求挑战码；定位符只进请求正文。 */
export function challengeRight(
  command: ChallengeRightRequest,
  signal: AbortSignal,
): Promise<Result<RightChallengeAccepted, RightsError>> {
  const decoded = decode(ChallengeRightRequestSchema, command);
  if (!decoded.ok) return Promise.resolve(err({ status: 400, code: "invalid_request" }));
  return accepted(
    requestRights("/challenges", decoded.value, [202], RightChallengeAcceptedSchema, signal),
  );
}

/** 用挑战码换取单权利会话；令牌只在 Cookie 里，本函数只返回截止与版本。 */
export function verifyRight(
  command: VerifyRightRequest,
  signal: AbortSignal,
): Promise<Result<RightVerifiedGrant, RightsError>> {
  const decoded = decode(VerifyRightRequestSchema, command);
  if (!decoded.ok) return Promise.resolve(err({ status: 400, code: "invalid_request" }));
  return accepted(
    requestRights("/verify", decoded.value, [200], RightVerifiedGrantSchema, signal, VERSION_PATHS),
  );
}

/** 读取当前会话的权利视图；无会话为 401。 */
export function fetchCurrentRight(signal: AbortSignal): Promise<Result<RightView, RightsError>> {
  return accepted(requestRights("/current", null, [200], RightViewSchema, signal, VERSION_PATHS));
}

/** 续办：同一命令 ID 重放得到同一回执；处置必须与状态码一致。 */
export async function claimRight(
  command: ClaimRightRequest,
  signal: AbortSignal,
): Promise<Result<RightClaimReceipt, RightsError>> {
  const decoded = decode(ClaimRightRequestSchema, command);
  if (!decoded.ok) return err({ status: 400, code: "invalid_request" });
  const result = await requestRights(
    "/current/claim",
    decoded.value,
    [200, 202],
    RightClaimReceiptSchema,
    signal,
  );
  if (!result.ok) return result;
  const { status, value } = result.value;
  const acceptedNow = value.disposition === "claim_accepted";
  return value.command_id !== command.command_id || acceptedNow !== (status === 202)
    ? err({ status, code: "invalid_response" })
    : ok(value);
}

/** 重新验权后查询原续办命令的回执；404 才授权原样重送。 */
export function fetchRightCommandReceipt(
  commandId: string,
  signal: AbortSignal,
): Promise<Result<RightClaimReceipt, RightsError>> {
  if (!decode(ConsignmentUuidSchema, commandId).ok) {
    return Promise.resolve(err({ status: 400, code: "invalid_request" }));
  }
  return accepted(
    requestRights(`/current/commands/${commandId}`, null, [200], RightClaimReceiptSchema, signal),
  );
}
