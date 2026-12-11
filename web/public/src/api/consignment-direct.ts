// 免登录非寄售登记与凭命令 ID 查询首次决定；不带会话身份头，Origin 与来源限流由服务端把关。

import {
  type CommandReceipt,
  CommandReceiptSchema,
  type DirectCommandResult,
  DirectCommandResultSchema,
  type RegisterDirectListing,
  RegisterDirectListingSchema,
} from "@auction/contracts/dto/public/consignment";
import { decode } from "@auction/contracts/wire";
import { err, type Result } from "@auction/web-shared/result";
import { utf8ByteLength } from "@auction/web-shared/text";

import { CONSIGNMENT_NOTE_MAX_BYTES, normalizeSafeNote } from "./consignment-note";
import {
  type ConsignmentPrivateError,
  requestSessionlessConsignment,
  validConsignmentUuid,
} from "./consignment-private";
import {
  consignmentReceiptMatches,
  consignmentWriteRejected,
  EQUIPMENT_URL_MAX_BYTES,
} from "./consignment-write";

const DIRECT_LISTINGS = "/api/v1/consignment/direct-listings";
const DIRECT_COMMANDS = "/api/v1/consignment/direct-commands";
const RECEIPT_INTEGERS = [
  ["data", "listing_version"],
  ["data", "price"],
] as const;
const RESULT_INTEGERS = [
  ["data", "result", "http_status"],
  ["data", "result", "receipt", "listing_version"],
  ["data", "result", "receipt", "price"],
  ["data", "listing", "version"],
] as const;

/** 不变量 1、6：首次提交只有本地未发送、Origin 拒绝或登记路由认可的可信拒绝才算结案。 */
export function directWriteRejected(error: ConsignmentPrivateError): boolean {
  return (
    (error.status === 403 && error.code === "origin_forbidden") ||
    consignmentWriteRejected("register", error)
  );
}

/** 不变量 1、6、7：免登录登记携带固定命令 ID，链接只进入这一次的请求正文。 */
export async function registerDirectListing(
  command: RegisterDirectListing,
  signal: AbortSignal,
): Promise<Result<CommandReceipt, ConsignmentPrivateError>> {
  const decoded = decode(RegisterDirectListingSchema, command);
  if (!decoded.ok) {
    return err(
      validConsignmentUuid(command.command_id)
        ? { status: 400, code: "invalid_listing_request" }
        : { status: 400, code: "invalid_command_id" },
    );
  }
  if (utf8ByteLength(decoded.value.equipment_url) > EQUIPMENT_URL_MAX_BYTES) {
    return err({ status: 400, code: "invalid_equipment_url" });
  }
  if (
    typeof decoded.value.note === "string" &&
    !normalizeSafeNote(decoded.value.note, CONSIGNMENT_NOTE_MAX_BYTES).ok
  ) {
    return err({ status: 400, code: "invalid_listing_request" });
  }
  const result = await requestSessionlessConsignment(
    DIRECT_LISTINGS,
    { method: "POST", body: decoded.value },
    202,
    CommandReceiptSchema,
    signal,
    RECEIPT_INTEGERS,
  );
  return result.ok &&
    !consignmentReceiptMatches(result.value, command.command_id, {
      operation: "register",
      price: command.price,
    })
    ? err({ status: 202, code: "invalid_response" })
    : result;
}

/** 按原命令 ID 读首次决定；回执必须属于所查命令的登记。 */
export async function fetchDirectCommand(
  commandId: string,
  signal: AbortSignal,
): Promise<Result<DirectCommandResult, ConsignmentPrivateError>> {
  if (!validConsignmentUuid(commandId)) return err({ status: 400, code: "invalid_command_id" });
  const result = await requestSessionlessConsignment(
    `${DIRECT_COMMANDS}/${commandId}`,
    { method: "GET" },
    200,
    DirectCommandResultSchema,
    signal,
    RESULT_INTEGERS,
  );
  return result.ok &&
    (result.value.result.receipt.command_id !== commandId ||
      result.value.result.receipt.operation !== "register")
    ? err({ status: 200, code: "invalid_response" })
    : result;
}
