// 寄售请求的唯一传输与响应外壳解码：本人读写、订单、寄件指引、权利、重列与免会话端点共用。
//
// 各端点只在错误码闭集、成功状态、身份绑定与断流口径上不同，全部经 `ConsignmentCall` 显式传入。

import { PUBLIC_EXPECTED_USER_ID_HEADER } from "@auction/contracts/dto/public/commands";
import { ConsignmentUuidSchema } from "@auction/contracts/dto/public/consignment/scalar";
import { ApiErrorResponseSchema, apiResponseSchema } from "@auction/contracts/dto/response";
import { decode } from "@auction/contracts/wire";
import { type TransportResponse, transportErrorCode } from "@auction/web-shared/net/transport";
import { type JsonFieldPolicy, jsonHasExactKeys } from "@auction/web-shared/net/wire";
import { err, ok, type Result } from "@auction/web-shared/result";
import type { GenericSchema } from "valibot";

import { sendRequest } from "./clock";
import { COMMAND_NOT_SENT, type CommandError } from "./commands";
import { observePublicSessionFailure } from "./session";
import { publicSessionIdentityRevision } from "./session/revision";

const ERROR_KEYS = ["code", "message", "data", "request_id"];
const SUCCESS_KEYS = ["code", "message", "data"];
const SUCCESS_CODES = { 200: "ok", 201: "created", 202: "accepted" } as const;

/** 寄售路径和命令使用同一规范 UUID 校验。 */
export function validConsignmentUuid(value: string): boolean {
  return decode(ConsignmentUuidSchema, value).ok;
}

/** 成功状态；与外壳 `code` 一一对应。 */
export type ConsignmentSuccessStatus = keyof typeof SUCCESS_CODES;

/** GET 或带正文的写请求；写请求的会话守卫回调只在完整守卫外壳时同步调用。 */
export type ConsignmentRequest =
  | { readonly method: "GET" }
  | {
      readonly method: "POST" | "PATCH" | "PUT";
      readonly body: object;
      readonly onSessionGuardRejected?: (() => void) | undefined;
    };

/** 成功响应保留实际状态码：同一路由可接受多个成功状态，回执错误必须报告观察到的那个。 */
export interface ConsignmentReply<T> {
  readonly status: ConsignmentSuccessStatus;
  readonly value: T;
}

/** 一次寄售请求；其余传输口径各端点一致。 */
export interface ConsignmentCall<T> {
  /** 预期身份；`null` 为免会话端点：不带身份头，也不观察会话失效。 */
  readonly userId: string | null;
  readonly url: string;
  readonly request: ConsignmentRequest;
  readonly statuses: readonly ConsignmentSuccessStatus[];
  readonly schema: GenericSchema<unknown, T>;
  readonly integerPaths: NonNullable<JsonFieldPolicy["integerPaths"]>;
  /** 本端点认识的协议错误码；其余折成 unknown_error。 */
  readonly errorCodes: ReadonlySet<string>;
  readonly signal: AbortSignal;
  /** 匿名端点显式不带 Cookie，防止过期会话让服务端 fail-closed。 */
  readonly omitCredentials?: boolean;
  /** 响应头已到而正文断流时状态归零：页面按状态 0 判“结果未知”。 */
  readonly zeroStalledStatus?: boolean;
  /** 401 延后到结果分类后观察；缺省仅在带守卫回调的写请求上延后。 */
  readonly deferUnauthorized?: boolean;
}

/** 不变量 1、6、7：绑定预期身份，只发同源请求，不暴露正文或底层异常。 */
export async function requestConsignment<T>(
  call: ConsignmentCall<T>,
): Promise<Result<ConsignmentReply<T>, CommandError>> {
  const { userId, request, signal } = call;
  if (userId !== null && !validConsignmentUuid(userId)) {
    return err({ status: 400, code: "invalid_expected_user_id" });
  }
  const identityAtStart = publicSessionIdentityRevision();
  let dispatched = false;
  let unauthorized = false;
  const onGuardRejected = request.method === "GET" ? undefined : request.onSessionGuardRejected;
  const deferUnauthorized = call.deferUnauthorized ?? onGuardRejected !== undefined;
  const sent = await sendRequest(
    (requestSignal) => {
      if (requestSignal.aborted) return err({ kind: "network", status: null });
      // 先序列化再置位：序列化失败时请求根本没机会到达 fetch，命令仍是未发送。
      const body = request.method === "GET" ? null : JSON.stringify(request.body);
      // 共享传输在构建成功后同步调用 fetch；此后任何异常都不能证明命令未到达。
      dispatched = true;
      const headers = {
        ...(userId === null ? {} : { [PUBLIC_EXPECTED_USER_ID_HEADER]: userId }),
        Accept: "application/json",
      };
      return ok({
        url: call.url,
        init: {
          method: request.method,
          credentials: call.omitCredentials ? "omit" : "same-origin",
          cache: "no-store",
          redirect: "error",
          ...(body === null
            ? { headers }
            : { headers: { ...headers, "content-type": "application/json" }, body }),
        },
      });
    },
    signal,
    userId === null
      ? undefined
      : (received) => {
          if (received === 401 && !signal.aborted) {
            unauthorized = true;
            if (!deferUnauthorized)
              observePublicSessionFailure(received, "unauthenticated", userId);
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
    if (deferUnauthorized && unauthorized && userId !== null) {
      observePublicSessionFailure(401, "unauthenticated", userId);
    }
    return err({ status: 0, code: "network_error" });
  }
  if (unauthorized && request.method === "GET") {
    return err({ status: 401, code: "unauthenticated" });
  }
  const result = sent.ok
    ? decodeConsignmentResponse(sent.value, call)
    : err({
        // 响应头已到但正文断流时没有可信错误外壳：命令结果保持不确定。
        status:
          sent.error.kind === "network" && !call.zeroStalledStatus ? (sent.error.status ?? 0) : 0,
        code: transportErrorCode(sent.error),
      });
  if (!result.ok) {
    const { status, code } = result.error;
    const sessionChanged = status === 409 && code === "session_changed";
    // 不变量 1：只有完整守卫外壳可了结首次写入；通知会话前同步完成，避免宿主卸载取消清理。
    if (sessionChanged || (status === 401 && code === "unauthenticated")) onGuardRejected?.();
    if (userId !== null) {
      if (deferUnauthorized && unauthorized) {
        observePublicSessionFailure(401, "unauthenticated", userId);
      } else if (sessionChanged) {
        observePublicSessionFailure(status, code, userId, identityAtStart);
      }
    }
  }
  return result;
}

/** 不变量 1、6：成功外壳按约定状态解码，错误只在完整外壳里取安全码。
 * 读与写同一口径：GET 也要求顶层键与外壳完全一致，严格边界不随 HTTP 方法放宽。 */
function decodeConsignmentResponse<T>(
  response: TransportResponse,
  call: ConsignmentCall<T>,
): Result<ConsignmentReply<T>, CommandError> {
  const invalid = { status: response.status, code: "invalid_response" };
  const json = response.json({ uniqueKeys: "all", integerPaths: call.integerPaths });
  if (!json.ok) return err(invalid);
  const accepted = call.statuses.find((status) => status === response.status);
  if (accepted !== undefined) {
    if (!jsonHasExactKeys(json.value, SUCCESS_KEYS)) return err(invalid);
    const decoded = decode(apiResponseSchema(call.schema), json.value);
    return decoded.ok && decoded.value.code === SUCCESS_CODES[accepted]
      ? ok({ status: accepted, value: decoded.value.data })
      : err(invalid);
  }
  if (response.status < 400) return err(invalid);
  // 不变量 1：写入只有收到完整错误外壳，才可据状态码和协议码判定原命令。
  if (!jsonHasExactKeys(json.value, ERROR_KEYS)) return err(invalid);
  const decoded = decode(ApiErrorResponseSchema, json.value);
  if (!decoded.ok || decoded.value.data !== null) return err(invalid);
  const code = call.errorCodes.has(decoded.value.code) ? decoded.value.code : "unknown_error";
  return err({ status: response.status, code });
}
