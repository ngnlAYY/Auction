// 本人 v2 寄件指引、预约签发与代管件撤回意愿；v2 decoder 只经动态导入加载。

import { PUBLIC_EXPECTED_USER_ID_HEADER } from "@auction/contracts/dto/public/commands";
import type {
  DepositInstructions,
  DepositReservationReceipt,
  IssueDepositReservation,
} from "@auction/contracts/dto/public/consignment/deposit";
import type { WithdrawReceiptV2 } from "@auction/contracts/dto/public/consignment/listing-v2";
import { ConsignmentUuidSchema } from "@auction/contracts/dto/public/consignment/scalar";
import { ApiErrorResponseSchema, apiResponseSchema } from "@auction/contracts/dto/response";
import { decode } from "@auction/contracts/wire";
import type { TransportResponse } from "@auction/web-shared/net/transport";
import { type JsonFieldPolicy, jsonHasExactKeys } from "@auction/web-shared/net/wire";
import { err, ok, type Result } from "@auction/web-shared/result";
import type { GenericSchema } from "valibot";

import { sendRequest } from "./clock";
import { COMMAND_NOT_SENT, type CommandError, commandNotSent } from "./commands";
import { observePublicSessionFailure } from "./session";
import { publicSessionIdentityRevision } from "./session/revision";

const INSTRUCTIONS = "/api/v2/me/consignment/listings";
const WITHDRAW = "/api/v2/consignment/listings";
const ERROR_KEYS = ["code", "message", "data", "request_id"];
const SUCCESS_KEYS = ["code", "message", "data"];

const GUARD_REJECTIONS: Readonly<Record<string, number>> = {
  invalid_expected_user_id: 400,
  invalid_listing_id: 400,
  invalid_command_id: 400,
  invalid_listing_request: 400,
  invalid_request: 400,
  unauthenticated: 401,
  origin_forbidden: 403,
  session_changed: 409,
  body_too_large: 413,
  unsupported_media_type: 415,
  rate_limited: 429,
};

const RESERVATION_REJECTIONS: Readonly<Record<string, number>> = {
  ...GUARD_REJECTIONS,
  consignment_disabled: 404,
  participant_ineligible: 403,
  bot_party: 403,
  action_not_allowed: 403,
  command_id_conflict: 409,
  stale_version: 409,
  listing_not_active: 409,
  equipment_busy: 409,
  season_closed: 409,
  listing_limit_reached: 429,
  mail_unavailable: 503,
};

const WITHDRAW_REJECTIONS: Readonly<Record<string, number>> = {
  ...GUARD_REJECTIONS,
  participant_ineligible: 403,
  bot_party: 403,
  action_not_allowed: 403,
  command_id_conflict: 409,
  stale_version: 409,
  listing_not_active: 409,
  equipment_committed: 409,
  custody_unproven: 409,
  season_closed: 409,
};

const ERROR_CODES = new Set([
  ...Object.keys(RESERVATION_REJECTIONS),
  ...Object.keys(WITHDRAW_REJECTIONS),
  "outcome_unknown",
  "consignment_unavailable",
  "storage_unavailable",
  "listing_not_found",
  "unknown_error",
]);

type DepositSchemas = typeof import("@auction/contracts/dto/public/consignment/deposit");
type ListingSchemas = typeof import("@auction/contracts/dto/public/consignment/listing-v2");
let depositSchemas: Promise<DepositSchemas> | undefined;
let listingSchemas: Promise<ListingSchemas> | undefined;

/** 分块加载失败不缓存：下一次进入寄售页可重新拉取同一批契约。 */
async function schemas(): Promise<
  Result<[DepositSchemas, ListingSchemas], ConsignmentDepositError>
> {
  depositSchemas ??= import("@auction/contracts/dto/public/consignment/deposit");
  listingSchemas ??= import("@auction/contracts/dto/public/consignment/listing-v2");
  try {
    return ok(await Promise.all([depositSchemas, listingSchemas]));
  } catch {
    depositSchemas = undefined;
    listingSchemas = undefined;
    return err({ status: 0, code: "consignment_unavailable" });
  }
}

type Request =
  | { readonly method: "GET" }
  | {
      readonly method: "POST";
      readonly body: object;
      readonly onSessionGuardRejected: (() => void) | undefined;
    };

type SuccessStatus = 200 | 201 | 202;

/** 只暴露 HTTP 状态及安全分类；未知协议码保留为 unknown_error。 */
export type ConsignmentDepositError = CommandError;

/** 寄售路径和命令使用同一规范 UUID 校验。 */
function validDepositUuid(value: string): boolean {
  return decode(ConsignmentUuidSchema, value).ok;
}

/** 成功响应保留实际状态码：同一路由可接受多个成功状态，回执错误必须报告观察到的那个。 */
interface DepositReply<T> {
  readonly status: SuccessStatus;
  readonly value: T;
}

async function requestDeposit<T>(
  userId: string,
  url: string,
  request: Request,
  statuses: readonly SuccessStatus[],
  schema: GenericSchema<unknown, T>,
  signal: AbortSignal,
  integerPaths: NonNullable<JsonFieldPolicy["integerPaths"]>,
): Promise<Result<DepositReply<T>, ConsignmentDepositError>> {
  if (!validDepositUuid(userId)) return err({ status: 400, code: "invalid_expected_user_id" });
  const identityAtStart = publicSessionIdentityRevision();
  let dispatched = false;
  let unauthorized = false;
  const deferUnauthorized =
    request.method !== "GET" && request.onSessionGuardRejected !== undefined;
  // 传输层在构建请求或观测响应头时可能抛异常；是否已派发决定命令能否结案。
  const sent = await sendRequest(
    (requestSignal) => {
      if (requestSignal.aborted) return err({ kind: "network", status: null });
      // 先序列化再置位：序列化失败时请求没机会到达 fetch，命令仍是未发送。
      const body = request.method === "GET" ? null : JSON.stringify(request.body);
      // 共享传输在构建成功后同步调用 fetch；此后任何异常都不能证明命令未到达。
      dispatched = true;
      const headers = {
        [PUBLIC_EXPECTED_USER_ID_HEADER]: userId,
        Accept: "application/json",
      };
      return ok({
        url,
        init: {
          method: request.method,
          credentials: "same-origin",
          cache: "no-store",
          redirect: "error",
          ...(body === null
            ? { headers }
            : {
                headers: { ...headers, "content-type": "application/json" },
                body,
              }),
        },
      });
    },
    signal,
    (received) => {
      if (received === 401 && !signal.aborted) {
        unauthorized = true;
        if (!deferUnauthorized) observePublicSessionFailure(received, "unauthenticated", userId);
      }
    },
  ).catch(() => null);
  if (sent === null) {
    // 构建或观测回调抛出异常时没有可信外壳：已派发的写入保持结果不确定，未派发的仍是未发送。
    return dispatched ? err({ status: 0, code: "invalid_response" }) : err(COMMAND_NOT_SENT);
  }
  if (!dispatched) return err(COMMAND_NOT_SENT);
  if (signal.aborted) {
    // 已收到的 401 是权威证据，即使调用方随后取消也必须补发这次观察。
    if (deferUnauthorized && unauthorized) {
      observePublicSessionFailure(401, "unauthenticated", userId);
    }
    return err({ status: 0, code: "network_error" });
  }
  if (unauthorized && request.method === "GET") {
    return err({ status: 401, code: "unauthenticated" });
  }
  const result = sent.ok
    ? decodeResponse(sent.value, statuses, schema, integerPaths)
    : err({
        status: sent.error.kind === "network" ? (sent.error.status ?? 0) : 0,
        code: sent.error.kind === "network" ? "network_error" : "request_timeout",
      });
  if (!result.ok) {
    const { status: rejectedStatus, code } = result.error;
    const sessionChanged = rejectedStatus === 409 && code === "session_changed";
    if (
      request.method !== "GET" &&
      (sessionChanged || (rejectedStatus === 401 && code === "unauthenticated"))
    ) {
      request.onSessionGuardRejected?.();
    }
    if (deferUnauthorized && unauthorized) {
      observePublicSessionFailure(401, "unauthenticated", userId);
    } else if (sessionChanged) {
      observePublicSessionFailure(rejectedStatus, code, userId, identityAtStart);
    }
  }
  return result;
}

function decodeResponse<T>(
  response: TransportResponse,
  statuses: readonly SuccessStatus[],
  schema: GenericSchema<unknown, T>,
  integerPaths: NonNullable<JsonFieldPolicy["integerPaths"]>,
): Result<DepositReply<T>, ConsignmentDepositError> {
  const invalid = { status: response.status, code: "invalid_response" };
  const json = response.json({ uniqueKeys: "all", integerPaths });
  if (!json.ok) return err(invalid);
  if (statuses.includes(response.status as SuccessStatus)) {
    const accepted = response.status as SuccessStatus;
    // 严格边界不随 HTTP 方法放宽：GET 与 POST 一样要求顶层键与外壳完全一致。
    if (!jsonHasExactKeys(json.value, SUCCESS_KEYS)) return err(invalid);
    const decoded = decode(apiResponseSchema(schema), json.value);
    const expectedCode = accepted === 200 ? "ok" : accepted === 201 ? "created" : "accepted";
    return decoded.ok && decoded.value.code === expectedCode
      ? ok({ status: accepted, value: decoded.value.data })
      : err(invalid);
  }
  if (response.status < 400) return err(invalid);
  if (!jsonHasExactKeys(json.value, ERROR_KEYS)) return err(invalid);
  const decoded = decode(ApiErrorResponseSchema, json.value);
  if (!decoded.ok || decoded.value.data !== null) return err(invalid);
  const code = ERROR_CODES.has(decoded.value.code) ? decoded.value.code : "unknown_error";
  return err({ status: response.status, code });
}

/** 读取本人当前寄件指引；`none` 不含秘密。 */
export async function fetchDepositInstructions(
  userId: string,
  listingId: string,
  signal: AbortSignal,
): Promise<Result<DepositInstructions, ConsignmentDepositError>> {
  if (!validDepositUuid(listingId)) return err({ status: 400, code: "invalid_request" });
  const loaded = await schemas();
  if (!loaded.ok) return loaded;
  const [{ DepositInstructionsSchema }] = loaded.value;
  const result = await requestDeposit(
    userId,
    `${INSTRUCTIONS}/${listingId}/deposit-instructions`,
    { method: "GET" },
    [200],
    DepositInstructionsSchema,
    signal,
    [],
  );
  return result.ok ? ok(result.value.value) : result;
}

/** 签发或换发预约；重放必须复用同一命令 ID 与预期版本。 */
export async function issueDepositReservation(
  userId: string,
  listingId: string,
  command: IssueDepositReservation,
  signal: AbortSignal,
  onSessionGuardRejected?: () => void,
): Promise<Result<DepositReservationReceipt, ConsignmentDepositError>> {
  if (!validDepositUuid(listingId)) return err({ status: 400, code: "invalid_request" });
  const loaded = await schemas();
  if (!loaded.ok) return loaded;
  const [{ IssueDepositReservationSchema, DepositReservationReceiptSchema }] = loaded.value;
  const decoded = decode(IssueDepositReservationSchema, command);
  if (!decoded.ok) return err({ status: 400, code: "invalid_request" });
  const result = await requestDeposit(
    userId,
    `${INSTRUCTIONS}/${listingId}/deposit-reservations`,
    { method: "POST", body: decoded.value, onSessionGuardRejected },
    [201],
    DepositReservationReceiptSchema,
    signal,
    [["data", "listing_version"]],
  );
  if (!result.ok) return result;
  const receipt = result.value.value;
  return receipt.command_id !== decoded.value.command_id ||
    receipt.listing_id !== listingId ||
    receipt.listing_version !== command.expected_version + 1
    ? err({ status: result.value.status, code: "invalid_response" })
    : ok(receipt);
}

/** 代管件登记撤回意愿；未代管件由同一 v2 命令返回 200 closed。 */
export async function withdrawDepositListing(
  userId: string,
  listingId: string,
  command: { readonly command_id: string; readonly expected_version: number },
  signal: AbortSignal,
  onSessionGuardRejected?: () => void,
): Promise<Result<WithdrawReceiptV2, ConsignmentDepositError>> {
  if (!validDepositUuid(listingId)) return err({ status: 400, code: "invalid_request" });
  const loaded = await schemas();
  if (!loaded.ok) return loaded;
  const [, { WithdrawListingV2Schema, WithdrawReceiptV2Schema }] = loaded.value;
  const decoded = decode(WithdrawListingV2Schema, command);
  if (!decoded.ok) return err({ status: 400, code: "invalid_request" });
  const result = await requestDeposit(
    userId,
    `${WITHDRAW}/${listingId}/withdraw`,
    { method: "POST", body: decoded.value, onSessionGuardRejected },
    [200, 202],
    WithdrawReceiptV2Schema,
    signal,
    [["data", "listing_version"]],
  );
  if (!result.ok) return result;
  const receipt = result.value.value;
  return receipt.command_id !== decoded.value.command_id ||
    receipt.listing_id !== listingId ||
    // 已有撤回意愿时服务端复用当前版本并返回新命令的意愿回执，不再推进版本。
    !(
      receipt.listing_version === command.expected_version + 1 ||
      (receipt.disposition === "withdrawal_requested" &&
        receipt.listing_version === command.expected_version)
    )
    ? err({ status: result.value.status, code: "invalid_response" })
    : ok(receipt);
}

/**
 * 不变量 1、6：只有本地未发送或首次提交的完整外壳可信拒绝才可结束命令；
 * 重放时前置守卫拒绝（429/401/409/403/413/415/command_not_sent 等）未查账本，保留原命令。
 */
export function depositWriteRejected(
  operation: "issue_reservation" | "withdraw_deposit",
  error: ConsignmentDepositError,
  replay = false,
): boolean {
  if (commandNotSent(error)) return !replay;
  if (replay && GUARD_REJECTIONS[error.code] === error.status) return false;
  const table = operation === "issue_reservation" ? RESERVATION_REJECTIONS : WITHDRAW_REJECTIONS;
  return table[error.code] === error.status;
}
