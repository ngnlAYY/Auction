// Admin 订单 recheck 与 resolve：未知写只能以原命令 ID 与原正文重放。
// 退款金额只由资金写端按冻结成交额决定，请求里没有任何金额、收件人或装备字段。

import {
  type OrderResolveAction,
  RecheckOrderReceiptSchema,
  RecheckOrderRequestSchema,
  RedispatchQueuedReceiptSchema,
  ResolutionRecordedReceiptSchema,
  ResolveOrderRequestSchema,
} from "@auction/contracts/dto/admin/consignment/order-resolve";
import { ConsignmentUuidSchema } from "@auction/contracts/dto/public/consignment/scalar";
import type { JsonFieldPolicy } from "@auction/web-shared/net/wire";
import { err, ok, type Result } from "@auction/web-shared/result";
import { type InferOutput, is } from "valibot";

import { type AdminWriteFailure, invalidResponseError, writeOutcomeUnknown } from "../failure";
import type { AdminSessionHost } from "../session";
import {
  type CommandOperation,
  consignmentCommand,
  matchedReceipt,
  receiptData,
} from "./command";

const ORDERS = "/api/v2/admin/consignment/orders";

const RECEIPT_POLICY: JsonFieldPolicy = {
  uniqueKeys: "all",
  integerPaths: [
    ["data", "schema_version"],
    ["data", "contract_version"],
  ],
};

/** resolve 的成功回执：处置已记录（200），或补寄已排队（202）。 */
export type ResolveReceipt =
  | { readonly status: 200; readonly receipt: InferOutput<typeof ResolutionRecordedReceiptSchema> }
  | { readonly status: 202; readonly receipt: InferOutput<typeof RedispatchQueuedReceiptSchema> };

/** 排入订单复核；同一命令 ID 的重试复用同一正文，回执与请求不符按结果未知处理。 */
export function prepareAdminOrderRecheck(
  host: AdminSessionHost,
  contractId: string,
  expectedVersion: number,
): CommandOperation<InferOutput<typeof RecheckOrderReceiptSchema>> {
  const body = (commandId: string) => ({
    command_id: commandId,
    expected_version: expectedVersion,
  });
  return consignmentCommand(
    host,
    `${ORDERS}/${contractId}/recheck`,
    body,
    (commandId) =>
      !is(ConsignmentUuidSchema, contractId) || !is(RecheckOrderRequestSchema, body(commandId))
        ? "invalid_request"
        : null,
    (response, commandId) =>
      matchedReceipt(
        response,
        {
          status: 202,
          code: "accepted",
          data: RecheckOrderReceiptSchema,
          policy: RECEIPT_POLICY,
          what: "admin order recheck",
        },
        (receipt) =>
          receipt.contract_version === expectedVersion &&
          receipt.command_id === commandId &&
          receipt.contract_id === contractId,
      ),
  );
}

/** 订单处置表单提交的字段；命令 ID 由会话宿主在提交时分配。 */
export interface ResolveOrderInput {
  readonly expectedVersion: number;
  readonly action: OrderResolveAction;
  readonly evidenceId: string;
}

/** 订单处置；同一命令 ID 的重试复用同一正文，回执与请求不符按结果未知处理。 */
export function prepareAdminOrderResolve(
  host: AdminSessionHost,
  contractId: string,
  input: ResolveOrderInput,
): CommandOperation<ResolveReceipt> {
  const body = (commandId: string) => ({
    command_id: commandId,
    expected_version: input.expectedVersion,
    action: input.action,
    evidence_id: input.evidenceId,
  });
  return consignmentCommand(
    host,
    `${ORDERS}/${contractId}/resolve`,
    body,
    (commandId) =>
      !is(ConsignmentUuidSchema, contractId) || !is(ResolveOrderRequestSchema, body(commandId))
        ? "invalid_request"
        : null,
    (response, commandId) => readResolveReceipt(response, commandId, contractId, input),
  );
}

/** 补寄是 202 accepted，其余处置是 200 ok；状态、处置与请求动作必须逐项一致。 */
function readResolveReceipt(
  response: Parameters<typeof receiptData>[0],
  commandId: string,
  contractId: string,
  input: ResolveOrderInput,
): Result<ResolveReceipt, AdminWriteFailure> {
  const unknown = (cause: string) =>
    err(writeOutcomeUnknown(invalidResponseError(cause), response.status));
  if (response.status === 202) {
    const decoded = receiptData(
      response,
      "accepted",
      RedispatchQueuedReceiptSchema,
      RECEIPT_POLICY,
    );
    if (!decoded.ok) return decoded;
    const receipt = decoded.value;
    return input.action === "redispatch_original" &&
      receipt.contract_version === input.expectedVersion &&
      receipt.command_id === commandId &&
      receipt.contract_id === contractId
      ? ok({ status: 202, receipt })
      : unknown("admin order redispatch");
  }
  const decoded = receiptData(response, "ok", ResolutionRecordedReceiptSchema, RECEIPT_POLICY);
  if (!decoded.ok) return decoded;
  const receipt = decoded.value;
  const nextVersion =
    input.expectedVersion < Number.MAX_SAFE_INTEGER ? input.expectedVersion + 1 : null;
  return response.status === 200 &&
    receipt.contract_version === nextVersion &&
    receipt.command_id === commandId &&
    receipt.contract_id === contractId &&
    receipt.action === input.action
    ? ok({ status: 200, receipt })
    : unknown("admin order resolve");
}
