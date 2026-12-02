// 寄售命令回执的读取和请求目标核对；本人列表与详情读取见 consignment-owned-v2。

import {
  type StoredCommandResult,
  StoredCommandResultSchema,
} from "@auction/contracts/dto/public/consignment";
import { err, type Result } from "@auction/web-shared/result";

import {
  type ConsignmentPrivateError,
  requestPrivateConsignment,
  validConsignmentUuid,
} from "./consignment-private";

const OWNED = "/api/v1/me/consignment";
/** 管理员代发的下架命令不是本人命令，账本条目不能交给恢复界面。 */
const ADMIN_DELIST_OPERATION = "admin_delist";
const STORED_RECEIPT_INTEGERS = [
  ["data", "http_status"],
  ["data", "receipt", "listing_version"],
  ["data", "receipt", "price"],
] as const;

/** 账本查询的 GET 200 只包裹原写入结果；不变量 1、6：回执必须绑定路径里的命令 ID，
 * 且不是管理员代发命令。操作种类与未决记录的比对由调用方完成（surface/consignment/pending.ts
 * 要求 `receipt.operation === record.operation`），这一层只拒绝明显不属于该命令的条目。 */
export async function fetchConsignmentCommand(
  userId: string,
  commandId: string,
  signal: AbortSignal,
): Promise<Result<StoredCommandResult, ConsignmentPrivateError>> {
  if (!validConsignmentUuid(commandId)) return err({ status: 400, code: "invalid_command_id" });
  const result = await requestPrivateConsignment(
    userId,
    `${OWNED}/commands/${commandId}`,
    { method: "GET" },
    200,
    StoredCommandResultSchema,
    signal,
    STORED_RECEIPT_INTEGERS,
  );
  if (!result.ok) return result;
  if (
    result.value.receipt.command_id !== commandId ||
    result.value.receipt.operation === ADMIN_DELIST_OPERATION
  ) {
    return err({ status: 200, code: "invalid_response" });
  }
  return result;
}
