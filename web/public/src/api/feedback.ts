// 用户反馈的同源传输：读取受理说明与提交反馈。
// 提交把结果分成三类：确定受理、确定拒绝（按 HTTP 状态与 code）、结果未知；未知时调用方必须以
// 原 command_id 与原请求体重试，本模块不自行重发。

import { PUBLIC_EXPECTED_USER_ID_HEADER } from "@auction/contracts/dto/public/commands";
import {
  type PublicFeedbackPolicyResponse,
  PublicFeedbackPolicyResponseSchema,
  type PublicFeedbackReceiptResponse,
  PublicFeedbackReceiptResponseSchema,
  type PublicSubmitFeedbackRequest,
} from "@auction/contracts/dto/public/feedback";
import { decode } from "@auction/contracts/wire";
import { isResponseOk, type TransportResponse } from "@auction/web-shared/net/transport";
import { err, ok, type Result } from "@auction/web-shared/result";
import { validUuid } from "@auction/web-shared/ui/validation";
import { sendGet, sendRequest } from "./clock";
import { decodeError, decodeSuccess, object, string } from "./decoder";
import { observePublicSessionFailure, parseStrictRfc3339 } from "./session";
import { publicSessionIdentityRevision } from "./session/revision";

const FEEDBACK_PATH = "/api/v1/feedback";
const POLICY_PATH = "/api/v1/feedback/policy";

/** 提交失败的两种形态：服务端明确拒绝，或结果未知（须原样重试）。 */
export type FeedbackSubmitError =
  | {
      readonly kind: "rejected";
      readonly status: number;
      readonly code: string;
      /** 429 的 `Retry-After` 秒数；缺失或非法为 null。 */
      readonly retryAfterSeconds: number | null;
    }
  | { readonly kind: "unknown" };

/** 读取反馈受理说明；任何失败都以稳定 code 返回，页面只区分“暂不可用”。 */
export async function fetchFeedbackPolicy(
  signal: AbortSignal,
): Promise<Result<PublicFeedbackPolicyResponse, string>> {
  const sent = await sendGet(POLICY_PATH, signal);
  if (!sent.ok || signal.aborted) {
    return err("network_error");
  }
  const response = sent.value;
  if (!isResponseOk(response.status)) {
    const failure = decodeError(response);
    return err(failure.ok ? failure.value[0] : failure.error);
  }
  return decodeSuccess(response, PublicFeedbackPolicyResponseSchema, () => true);
}

/** 提交反馈。已登录时 `userId` 绑定页面用户（`x-auction-expected-user-id`），访客传 null。
 * 请求体字段与顺序只取自传入的 `command`，同一 `command` 的重放字节一致。 */
export async function submitFeedback(
  userId: string | null,
  command: PublicSubmitFeedbackRequest,
  signal: AbortSignal,
): Promise<Result<PublicFeedbackReceiptResponse, FeedbackSubmitError>> {
  const unknown: FeedbackSubmitError = { kind: "unknown" };
  const headers: Record<string, string> = { "content-type": "application/json" };
  if (userId !== null) {
    headers[PUBLIC_EXPECTED_USER_ID_HEADER] = userId;
  }
  const body = JSON.stringify({
    command_id: command.command_id,
    category: command.category,
    body: command.body,
    ...(command.guest_name === undefined ? {} : { guest_name: command.guest_name }),
  });
  const identityAtStart = publicSessionIdentityRevision();
  const sent = await sendRequest(
    () => ok({ url: FEEDBACK_PATH, init: { method: "POST", headers, body } }),
    signal,
    (status) => {
      // 401 一到就复核会话；会话失效沿用外壳的统一处理。
      if (status === 401 && !signal.aborted) {
        observePublicSessionFailure(status, "unauthenticated");
      }
    },
  );
  if (!sent.ok || signal.aborted) {
    return err(unknown);
  }
  const response = sent.value;
  if (response.status >= 500) {
    return err(unknown);
  }
  if (!isResponseOk(response.status)) {
    const failure = decodeError(response);
    // 无法证明被拒绝的错误正文按结果未知处理。
    if (!failure.ok || !validCode(failure.value[0])) {
      return err(unknown);
    }
    const code = failure.value[0];
    // 401 已在收到响应头时复核过会话，这里只补 409 的预期用户否定；迟到的否定不覆盖更新的身份。
    if (response.status === 409) {
      observePublicSessionFailure(response.status, code, userId ?? undefined, identityAtStart);
    }
    return err({
      kind: "rejected",
      status: response.status,
      code,
      retryAfterSeconds: retryAfterSeconds(response),
    });
  }
  const receipt = decodeReceipt(response);
  return receipt === null ? err(unknown) : ok(receipt);
}

function validCode(code: string): boolean {
  return code.length > 0 && code.length <= 64 && /^[a-z0-9_]+$/u.test(code);
}

/** 受理必须是 201 `created` 外壳与严格回执；其他成功形态不能证明已受理，按未知处理。 */
function decodeReceipt(response: TransportResponse): PublicFeedbackReceiptResponse | null {
  if (response.status !== 201) {
    return null;
  }
  const payload = response.json({ uniqueRootKeys: ["code", "message", "data"] });
  if (!payload.ok) {
    return null;
  }
  const envelope = object(payload.value);
  if (
    envelope === null ||
    string(envelope.code) !== "created" ||
    string(envelope.message) === null
  ) {
    return null;
  }
  const decoded = decode(PublicFeedbackReceiptResponseSchema, envelope.data);
  if (
    !decoded.ok ||
    !validUuid(decoded.value.feedback_id) ||
    parseStrictRfc3339(decoded.value.created_at) === null
  ) {
    return null;
  }
  return decoded.value;
}

function retryAfterSeconds(response: TransportResponse): number | null {
  const value = response.headers.get("Retry-After");
  if (value === null || !/^[0-9]{1,9}$/u.test(value)) {
    return null;
  }
  return Number(value);
}
