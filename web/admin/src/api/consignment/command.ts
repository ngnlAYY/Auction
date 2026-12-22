// 寄售写命令的共同流程：固定正文、发送前校验、发送，再按严格回执判定结果是否已知。

import { strictStruct } from "@auction/contracts/wire";
import type { JsonFieldPolicy } from "@auction/web-shared/net/wire";
import { err, ok, type Result } from "@auction/web-shared/result";
import { type GenericSchema, type InferOutput, literal, string } from "valibot";

import {
  type AdminWriteFailure,
  decodeAdminReceipt,
  invalidResponseError,
  writeNotSent,
  writeOutcomeUnknown,
} from "../failure";
import type { AdminSessionHost } from "../session";
import { prepareJsonCommandOnce, sendPreparedJsonWrite } from "../transport";

/** 已固定正文的写命令；同一命令 ID 的重试复用同一正文。 */
export type CommandOperation<T> = (
  commandId: string,
  signal: AbortSignal,
) => Promise<Result<T, AdminWriteFailure>>;

type CommandResponse = Parameters<typeof decodeAdminReceipt>[0];

/**
 * 组装一条寄售写命令。
 *
 * 不变量：`precheck` 给出错误码时请求不发出；正文只固定一次，未知写只能原样重放。
 */
export function consignmentCommand<T>(
  host: AdminSessionHost,
  url: string,
  body: (commandId: string) => unknown,
  precheck: (commandId: string) => string | null,
  read: (response: CommandResponse, commandId: string) => Result<T, AdminWriteFailure>,
): CommandOperation<T> {
  const prepare = prepareJsonCommandOnce(body);
  return async (commandId, signal) => {
    const invalid = precheck(commandId);
    if (invalid !== null) return err(writeNotSent(invalid));
    const prepared = prepare(commandId);
    if (!prepared.ok) return err(prepared.error);
    const sent = await sendPreparedJsonWrite(
      host,
      { url, method: "POST", endpoint: "consignment-delist" },
      prepared.value,
      signal,
    );
    if (!sent.ok) return err(sent.error);
    return read(sent.value, commandId);
  };
}

/** 严格解码成功信封并取出回执；解码失败按结果未知处理。 */
export function receiptData<Schema extends GenericSchema>(
  response: CommandResponse,
  code: "ok" | "accepted",
  data: Schema,
  policy: JsonFieldPolicy,
): Result<InferOutput<Schema>, AdminWriteFailure> {
  const decoded = decodeAdminReceipt(
    response,
    strictStruct({ code: literal(code), message: string(), data }),
    policy,
  );
  return decoded.ok
    ? ok(decoded.value.data)
    : err(writeOutcomeUnknown(decoded.error, response.status));
}

/** 只有一种成功状态的回执：状态或请求身份不符按结果未知处理。 */
export function matchedReceipt<Schema extends GenericSchema>(
  response: CommandResponse,
  expected: {
    readonly status: 200 | 202;
    readonly code: "ok" | "accepted";
    readonly data: Schema;
    readonly policy: JsonFieldPolicy;
    /** 回执不符时上报的原因。 */
    readonly what: string;
  },
  matches: (receipt: InferOutput<Schema>) => boolean,
): Result<InferOutput<Schema>, AdminWriteFailure> {
  const receipt = receiptData(response, expected.code, expected.data, expected.policy);
  if (!receipt.ok) return receipt;
  return response.status === expected.status && matches(receipt.value)
    ? receipt
    : err(writeOutcomeUnknown(invalidResponseError(expected.what), response.status));
}
