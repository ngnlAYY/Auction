// 用户反馈的 Public 契约：受理说明、提交请求与回执；与 `auction-contracts` 的 feedback 模块一一对应。

import * as v from "valibot";
import { strictStruct, uint32 } from "../../wire";

/** 反馈类别闭集：`problem` 为问题，`suggestion` 为建议；闭集之外的值由服务端失败关闭。 */
export const PublicFeedbackCategorySchema = v.picklist(["problem", "suggestion"]);
export type PublicFeedbackCategory = v.InferOutput<typeof PublicFeedbackCategorySchema>;

/** 受理说明（deny_unknown_fields）：只含非敏感的启动配置投影。 */
export const PublicFeedbackPolicyResponseSchema = strictStruct({
  /** 是否接受未登录访客提交。 */
  anonymous_enabled: v.boolean(),
  /** 正文的最大字符数（Unicode 标量值）。 */
  max_body_chars: uint32,
  /** 访客称呼的最大 UTF-8 字节数。 */
  max_guest_name_bytes: uint32,
});
export type PublicFeedbackPolicyResponse = v.InferOutput<typeof PublicFeedbackPolicyResponseSchema>;

/** 已受理反馈的回执（deny_unknown_fields）；同一命令重放返回同一份回执。 */
export const PublicFeedbackReceiptResponseSchema = strictStruct({
  feedback_id: v.string(),
  created_at: v.string(),
});
export type PublicFeedbackReceiptResponse = v.InferOutput<
  typeof PublicFeedbackReceiptResponseSchema
>;

/** 提交一条反馈的完整请求；结果未知时必须以同一 `command_id` 与同一请求体原样重试。
 * `guest_name` 仅未登录访客可填，不填就省略该字段。 */
export interface PublicSubmitFeedbackRequest {
  command_id: string;
  category: PublicFeedbackCategory;
  body: string;
  guest_name?: string;
}
