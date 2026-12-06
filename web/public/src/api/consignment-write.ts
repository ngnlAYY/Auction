// 寄售登记、改价与取消的请求，用原命令字段核对成功回执。

import {
  type CommandReceipt,
  CommandReceiptSchema,
  type RegisterListing,
  RegisterListingSchema,
  type RepriceListing,
  RepriceListingSchema,
  type WithdrawListing,
  WithdrawListingSchema,
} from "@auction/contracts/dto/public/consignment";
import { LISTING_PRICE_MAX } from "@auction/contracts/dto/public/consignment/scalar";
import { decode } from "@auction/contracts/wire";
import { err, type Result } from "@auction/web-shared/result";
import { utf8ByteLength } from "@auction/web-shared/text";

import { commandNotSent } from "./commands";
import { CONSIGNMENT_NOTE_MAX_BYTES, normalizeSafeNote } from "./consignment-note";
import {
  type ConsignmentPrivateError,
  requestPrivateConsignment,
  validConsignmentUuid,
} from "./consignment-private";

const LISTINGS = "/api/v1/consignment/listings";
/** 装备链接的 UTF-8 字节上限，与 Rust 登记校验的 `valid_text(.., 2048)` 同一数值；
 * 表单预检、本人登记与免登录登记共用，避免三处各写一份而漂移。 */
export const EQUIPMENT_URL_MAX_BYTES = 2048;
const RECEIPT_INTEGERS = [
  ["data", "listing_version"],
  ["data", "price"],
] as const;

const GUARD_REJECTIONS: Readonly<Record<string, number>> = {
  invalid_expected_user_id: 400,
  unauthenticated: 401,
  // mutation guard 与正文解码都在任何写入之前：其确定拒绝可了结首次提交。
  origin_forbidden: 403,
  body_too_large: 413,
  unsupported_media_type: 415,
  session_changed: 409,
  rate_limited: 429,
};

const COMMAND_REJECTIONS = {
  invalid_listing_request: 400,
  invalid_command_id: 400,
  consignment_disabled: 404,
  command_id_conflict: 409,
};
const MANAGE_REJECTIONS = {
  ...COMMAND_REJECTIONS,
  invalid_listing_id: 400,
  invalid_query: 400,
  listing_not_found: 404,
  stale_version: 409,
  listing_not_active: 409,
};
// 只有本路由认可的状态码与协议码组合，才能证明首次写入已被拒绝。
const WRITE_REJECTIONS: Readonly<
  Record<"register" | "reprice" | "withdraw", Readonly<Record<string, number>>>
> = {
  register: {
    ...COMMAND_REJECTIONS,
    invalid_equipment_url: 400,
    invalid_price: 400,
    participant_ineligible: 403,
    already_open: 409,
    equipment_busy: 409,
    history_unproven: 409,
    history_owner_mismatch: 409,
    history_alias_conflict: 409,
    fee_changed: 409,
    world_unavailable: 409,
    registration_rate_limited: 429,
    listing_limit_reached: 429,
  },
  reprice: { ...MANAGE_REJECTIONS, invalid_price: 400 },
  withdraw: MANAGE_REJECTIONS,
};

/** 不变量 1、6：本地未发送或完整外壳中的可信拒绝才可结束首次提交。 */
export function consignmentWriteRejected(
  operation: keyof typeof WRITE_REJECTIONS,
  error: ConsignmentPrivateError,
): boolean {
  return (
    commandNotSent(error) ||
    GUARD_REJECTIONS[error.code] === error.status ||
    WRITE_REJECTIONS[operation][error.code] === error.status
  );
}

/** 成功回执必须绑定原操作、目标、金额和版本，不变量 1、6。 */
export function consignmentReceiptMatches(
  receipt: CommandReceipt,
  commandId: string,
  input:
    | { readonly operation: "register"; readonly price: number }
    | {
        readonly operation: "reprice";
        readonly listing_id: string;
        readonly expected_version: number;
        readonly price: number;
      }
    | {
        readonly operation: "withdraw";
        readonly listing_id: string;
        readonly expected_version: number;
      },
): boolean {
  if (receipt.command_id !== commandId || receipt.operation !== input.operation) return false;
  if (input.operation === "register") return receipt.price === input.price;
  if (receipt.listing_id !== input.listing_id) return false;
  const version = input.expected_version + (receipt.disposition === "unchanged" ? 0 : 1);
  return (
    receipt.listing_version === version &&
    (input.operation === "withdraw" || receipt.price === input.price)
  );
}

type WriteResult = Result<CommandReceipt, ConsignmentPrivateError>;

function invalidCommand(command: { command_id: string; price?: number }): ConsignmentPrivateError {
  if (!validConsignmentUuid(command.command_id)) return { status: 400, code: "invalid_command_id" };
  if (
    "price" in command &&
    (!Number.isSafeInteger(command.price) ||
      (command.price ?? 0) < 1 ||
      (command.price ?? 0) > LISTING_PRICE_MAX)
  ) {
    return { status: 400, code: "invalid_price" };
  }
  return { status: 400, code: "invalid_listing_request" };
}

/** 不变量 1、6、7：登记携带固定命令 ID，链接只进入这一次的请求正文。 */
export async function registerConsignmentListing(
  userId: string,
  command: RegisterListing,
  signal: AbortSignal,
  onSessionGuardRejected?: () => void,
): Promise<WriteResult> {
  const decoded = decode(RegisterListingSchema, command);
  if (!decoded.ok) return err(invalidCommand(command));
  if (utf8ByteLength(decoded.value.equipment_url) > EQUIPMENT_URL_MAX_BYTES) {
    return err({ status: 400, code: "invalid_equipment_url" });
  }
  if (
    typeof decoded.value.note === "string" &&
    !normalizeSafeNote(decoded.value.note, CONSIGNMENT_NOTE_MAX_BYTES).ok
  ) {
    return err({ status: 400, code: "invalid_listing_request" });
  }
  const result = await requestPrivateConsignment(
    userId,
    LISTINGS,
    { method: "POST", body: decoded.value, onSessionGuardRejected },
    202,
    CommandReceiptSchema,
    signal,
    RECEIPT_INTEGERS,
  );
  return result.ok &&
    !consignmentReceiptMatches(result.value, decoded.value.command_id, {
      operation: "register",
      price: decoded.value.price,
    })
    ? err({ status: 202, code: "invalid_response" })
    : result;
}

/** 不变量 1、6：改价使用原版本与原标价。 */
export async function repriceConsignmentListing(
  userId: string,
  listingId: string,
  command: RepriceListing,
  signal: AbortSignal,
  onSessionGuardRejected?: () => void,
): Promise<WriteResult> {
  if (!validConsignmentUuid(listingId)) return err({ status: 400, code: "invalid_listing_id" });
  const decoded = decode(RepriceListingSchema, command);
  if (!decoded.ok) return err(invalidCommand(command));
  const result = await requestPrivateConsignment(
    userId,
    `${LISTINGS}/${listingId}/price`,
    { method: "PATCH", body: decoded.value, onSessionGuardRejected },
    200,
    CommandReceiptSchema,
    signal,
    RECEIPT_INTEGERS,
  );
  return result.ok &&
    !consignmentReceiptMatches(result.value, decoded.value.command_id, {
      operation: "reprice",
      listing_id: listingId,
      expected_version: decoded.value.expected_version,
      price: decoded.value.price,
    })
    ? err({ status: 200, code: "invalid_response" })
    : result;
}

/** 不变量 1、6：取消固定目标、版本与命令 ID。 */
export async function withdrawConsignmentListing(
  userId: string,
  listingId: string,
  command: WithdrawListing,
  signal: AbortSignal,
  onSessionGuardRejected?: () => void,
): Promise<WriteResult> {
  if (!validConsignmentUuid(listingId)) return err({ status: 400, code: "invalid_listing_id" });
  const decoded = decode(WithdrawListingSchema, command);
  if (!decoded.ok) return err(invalidCommand(command));
  const result = await requestPrivateConsignment(
    userId,
    `${LISTINGS}/${listingId}/withdraw`,
    { method: "POST", body: decoded.value, onSessionGuardRejected },
    200,
    CommandReceiptSchema,
    signal,
    RECEIPT_INTEGERS,
  );
  return result.ok &&
    !consignmentReceiptMatches(result.value, decoded.value.command_id, {
      operation: "withdraw",
      listing_id: listingId,
      expected_version: decoded.value.expected_version,
    })
    ? err({ status: 200, code: "invalid_response" })
    : result;
}
