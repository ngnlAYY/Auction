// Admin 拍卖生命周期命令 API 客户端。
// 浏览器为一次动作输入生成并复用 `command_id`，再提交到版本化 REST 端点；状态迁移、权限、
// 幂等和审计仍由服务端应用端口负责。

import {
  ADMIN_AUCTION_LIFECYCLE_RESPONSE_FIELD_POLICY,
  type AdminAuctionLifecycleResponse,
  AdminAuctionLifecycleResponseSchema,
} from "@auction/contracts/dto/admin/auction";
import type { AdminAuctionLifecycleRequest } from "@auction/contracts/dto/admin/commands";
import { apiResponseSchema } from "@auction/contracts/dto/response";
import { err, ok, type Result, unreachable } from "@auction/web-shared/result";
import { validUuid } from "@auction/web-shared/ui/validation";
import {
  type AdminAuctionCommandPreparation,
  decodeAuctionCommandResponse,
  sendAuctionEdit,
} from "./auctions";
import { type AdminWriteFailure, writeNotSent, writeOutcomeUnknown } from "./failure";
import type { AdminSessionHost } from "./session";
import {
  type PreparedJsonCommand,
  preparedCommandFields,
  prepareJsonCommandOnce,
} from "./transport";
import { MAX_JSON_SAFE_INTEGER } from "./validation";

export type AdminAuctionLifecycleResult = AdminAuctionLifecycleResponse;

export type AdminAuctionLifecycleAction =
  | "preview"
  | "open"
  | "cancel"
  | "final-phase"
  | "early-settlement";

/** 冻结生命周期命令的版本与原因；动作只决定 URL，不进入正文。 */
export function prepareAdminAuctionLifecycleOnce(
  expectedStateVersion: number,
  reason: string | null,
): AdminAuctionCommandPreparation {
  // 非法版本会被序列化成 `null`/小数，只有发送后才能发现；这里按未发送失败关闭。
  const invalid =
    !Number.isSafeInteger(expectedStateVersion) ||
    expectedStateVersion < 1 ||
    expectedStateVersion >= MAX_JSON_SAFE_INTEGER;
  const prepare = prepareJsonCommandOnce((commandId) => {
    const command: AdminAuctionLifecycleRequest = {
      command_id: commandId,
      expected_state_version: expectedStateVersion,
    };
    if (reason !== null) {
      command.reason = reason;
    }
    return command;
  });
  return (commandId) =>
    invalid || !validUuid(commandId) ? err(writeNotSent("invalid_request")) : prepare(commandId);
}

export async function executeAdminAuctionLifecycle(
  host: AdminSessionHost,
  commandId: string,
  auctionId: string,
  action: AdminAuctionLifecycleAction,
  prepare: AdminAuctionCommandPreparation,
  signal: AbortSignal,
): Promise<Result<AdminAuctionLifecycleResult, AdminWriteFailure>> {
  if (!validUuid(auctionId)) {
    return err(writeNotSent("invalid_request"));
  }
  const prepared = prepare(commandId);
  if (!prepared.ok) {
    return err(prepared.error);
  }
  // 版本断言以实际发送的冻结正文为准；入参与正文不一致时不能把成功写入判成未知。
  const expectedStateVersion = frozenStateVersion(prepared.value);
  if (expectedStateVersion === null) {
    return err(writeNotSent("invalid_request"));
  }
  const url = `/api/v1/admin/auctions/${auctionId}/${lifecycleActionPath(action)}`;
  const payload = await sendAuctionEdit(
    host,
    "POST",
    url,
    prepared.value,
    apiResponseSchema(AdminAuctionLifecycleResponseSchema),
    ADMIN_AUCTION_LIFECYCLE_RESPONSE_FIELD_POLICY,
    signal,
  );
  if (!payload.ok) {
    return err(payload.error);
  }
  const auction = decodeAuctionCommandResponse(payload.value);
  if (!auction.ok) {
    return err(writeOutcomeUnknown(auction.error));
  }
  // 与 Rust 一致：200 必须描述一次真实推进，同一拍卖且版本越过请求的 fence；
  // 陈旧或幂等重放的快照不能报告动作已完成。
  if (auction.value.id !== auctionId || auction.value.state_version <= expectedStateVersion) {
    return err(writeOutcomeUnknown("invalid_response"));
  }
  return ok({ auction: auction.value });
}

/** 读取冻结正文里的期望版本；非安全正整数按未发送拒绝。 */
function frozenStateVersion(prepared: PreparedJsonCommand): number | null {
  const fields = preparedCommandFields(prepared);
  const value = fields?.["expected_state_version"];
  return typeof value === "number" &&
    Number.isSafeInteger(value) &&
    value >= 1 &&
    value < MAX_JSON_SAFE_INTEGER
    ? value
    : null;
}

function lifecycleActionPath(action: AdminAuctionLifecycleAction): string {
  switch (action) {
    case "preview":
      return "preview";
    case "open":
      return "open";
    case "cancel":
      return "cancel";
    case "final-phase":
      return "final-phase";
    case "early-settlement":
      return "early-settlement";
    default:
      return unreachable(action);
  }
}
