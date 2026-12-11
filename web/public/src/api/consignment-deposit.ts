// 本人 v2 寄件指引、预约签发与代管件撤回意愿；v2 decoder 只经动态导入加载。

import type {
  DepositInstructions,
  DepositReservationReceipt,
  IssueDepositReservation,
} from "@auction/contracts/dto/public/consignment/deposit";
import type { WithdrawReceiptV2 } from "@auction/contracts/dto/public/consignment/listing-v2";
import { decode } from "@auction/contracts/wire";
import { err, ok, type Result } from "@auction/web-shared/result";

import { type CommandError, commandNotSent } from "./commands";
import { requestConsignment, validConsignmentUuid } from "./consignment-transport";

const INSTRUCTIONS = "/api/v2/me/consignment/listings";
const WITHDRAW = "/api/v2/consignment/listings";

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

/** 只暴露 HTTP 状态及安全分类；未知协议码保留为 unknown_error。 */
export type ConsignmentDepositError = CommandError;

/** 读取本人当前寄件指引；`none` 不含秘密。 */
export async function fetchDepositInstructions(
  userId: string,
  listingId: string,
  signal: AbortSignal,
): Promise<Result<DepositInstructions, ConsignmentDepositError>> {
  if (!validConsignmentUuid(listingId)) return err({ status: 400, code: "invalid_request" });
  const loaded = await schemas();
  if (!loaded.ok) return loaded;
  const [{ DepositInstructionsSchema }] = loaded.value;
  const result = await requestConsignment({
    userId,
    url: `${INSTRUCTIONS}/${listingId}/deposit-instructions`,
    request: { method: "GET" },
    statuses: [200],
    schema: DepositInstructionsSchema,
    integerPaths: [],
    errorCodes: ERROR_CODES,
    signal,
  });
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
  if (!validConsignmentUuid(listingId)) return err({ status: 400, code: "invalid_request" });
  const loaded = await schemas();
  if (!loaded.ok) return loaded;
  const [{ IssueDepositReservationSchema, DepositReservationReceiptSchema }] = loaded.value;
  const decoded = decode(IssueDepositReservationSchema, command);
  if (!decoded.ok) return err({ status: 400, code: "invalid_request" });
  const result = await requestConsignment({
    userId,
    url: `${INSTRUCTIONS}/${listingId}/deposit-reservations`,
    request: { method: "POST", body: decoded.value, onSessionGuardRejected },
    statuses: [201],
    schema: DepositReservationReceiptSchema,
    integerPaths: [["data", "listing_version"]],
    errorCodes: ERROR_CODES,
    signal,
  });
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
  if (!validConsignmentUuid(listingId)) return err({ status: 400, code: "invalid_request" });
  const loaded = await schemas();
  if (!loaded.ok) return loaded;
  const [, { WithdrawListingV2Schema, WithdrawReceiptV2Schema }] = loaded.value;
  const decoded = decode(WithdrawListingV2Schema, command);
  if (!decoded.ok) return err({ status: 400, code: "invalid_request" });
  const result = await requestConsignment({
    userId,
    url: `${WITHDRAW}/${listingId}/withdraw`,
    request: { method: "POST", body: decoded.value, onSessionGuardRejected },
    statuses: [200, 202],
    schema: WithdrawReceiptV2Schema,
    integerPaths: [["data", "listing_version"]],
    errorCodes: ERROR_CODES,
    signal,
  });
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
