// 反馈提交的状态转移：结果未知时保留原命令，确定受理或确定拒绝才结束该命令。

import type {
  PublicFeedbackReceiptResponse,
  PublicSubmitFeedbackRequest,
} from "@auction/contracts/dto/public/feedback";
import type { Result } from "@auction/web-shared/result";

import type { FeedbackSubmitError } from "../../api/feedback";

/** 已冻结的待发送命令；重试必须原样发送同一份 `request`，包含 `command_id` 与请求体。 */
export interface PendingFeedback {
  /** 提交时的登录身份；访客为 null。重试沿用，不随当前会话改写。 */
  readonly userId: string | null;
  readonly request: PublicSubmitFeedbackRequest;
}

/** 确定拒绝的展示分类；只按 HTTP 状态与 code 判断，不解析服务端 message。 */
export type FeedbackFailure =
  | { readonly kind: "unauthenticated" }
  | { readonly kind: "invalid" }
  | { readonly kind: "conflict" }
  | { readonly kind: "rate_limited"; readonly retryAfterSeconds: number | null }
  | { readonly kind: "rejected" };

/** 提交流程的互斥状态。 */
export type FeedbackSubmission =
  | { readonly kind: "editing"; readonly failure: FeedbackFailure | null }
  | { readonly kind: "sending"; readonly pending: PendingFeedback }
  | { readonly kind: "unknown"; readonly pending: PendingFeedback }
  | { readonly kind: "accepted"; readonly receipt: PublicFeedbackReceiptResponse };

/** 初始状态：可编辑、无失败提示。 */
export const FEEDBACK_EDITING: FeedbackSubmission = { kind: "editing", failure: null };

/** 把确定拒绝映射为展示分类；未登记的拒绝统一为 `rejected`。 */
export function classifyFeedbackRejection(
  status: number,
  code: string,
  retryAfterSeconds: number | null,
): FeedbackFailure {
  if (status === 401 || code === "unauthenticated") {
    return { kind: "unauthenticated" };
  }
  if (status === 409 && code === "command_conflict") {
    return { kind: "conflict" };
  }
  if (status === 429) {
    return { kind: "rate_limited", retryAfterSeconds };
  }
  if (status === 413 || status === 422) {
    return { kind: "invalid" };
  }
  return { kind: "rejected" };
}

/** 一次发送落定后的下一状态：受理结束命令；确定拒绝回到可编辑（下次提交换新 command_id）；
 * 结果未知保留原命令，只允许原样重试或显式放弃。 */
export function settleFeedbackSubmission(
  pending: PendingFeedback,
  result: Result<PublicFeedbackReceiptResponse, FeedbackSubmitError>,
): FeedbackSubmission {
  if (result.ok) {
    return { kind: "accepted", receipt: result.value };
  }
  if (result.error.kind === "unknown") {
    return { kind: "unknown", pending };
  }
  return {
    kind: "editing",
    failure: classifyFeedbackRejection(
      result.error.status,
      result.error.code,
      result.error.retryAfterSeconds,
    ),
  };
}
