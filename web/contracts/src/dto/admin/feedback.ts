// 用户反馈的 Admin HTTP 契约：反馈列表与处置命令。
// 与 `auction-contracts` 的 `dto/admin/feedback.rs` 逐字段一致；闭集取值由 API 层校验。

import * as v from "valibot";
import { integer, strictStruct } from "../../wire";

/** 一条反馈的处置事实；只追加，一条反馈至多一条。`disposition` 为 `resolved` 或 `declined`。 */
export const AdminFeedbackDispositionFactResponseSchema = strictStruct({
  disposition: v.string(),
  /** 仅运营可见的内部备注；可为空串。 */
  note: v.string(),
  actor_id: v.string(),
  handled_at: v.string(),
});

/** 一条反馈及其当前处置；`disposition` 为 `null` 表示尚未处置。 */
export const AdminFeedbackEntryResponseSchema = strictStruct({
  id: v.string(),
  /** `problem` 或 `suggestion`。 */
  category: v.string(),
  /** 玩家原文，可含换行；只能按纯文本展示。 */
  body: v.string(),
  /** `user` 或 `anonymous`。 */
  submitter_kind: v.string(),
  user_id: v.nullable(v.string()),
  username: v.nullable(v.string()),
  /** 访客自填的称呼，未经核实。 */
  guest_name: v.nullable(v.string()),
  created_at: v.string(),
  disposition: v.nullable(AdminFeedbackDispositionFactResponseSchema),
});

/** 一条反馈及其当前处置。 */
export type AdminFeedbackEntryResponse = v.InferOutput<typeof AdminFeedbackEntryResponseSchema>;

/** 反馈列表页；`total` 是当前筛选下的总数。 */
export const AdminFeedbackListResponseSchema = strictStruct({
  entries: v.pipe(v.array(AdminFeedbackEntryResponseSchema), v.readonly()),
  page: integer,
  page_size: integer,
  total: integer,
  open_total: integer,
  handled_total: integer,
});

/** 反馈列表页。 */
export type AdminFeedbackListResponse = v.InferOutput<typeof AdminFeedbackListResponseSchema>;

/** 处置请求；`note` 必填，允许空串。结果未知时必须以同一 `command_id` 与同一正文原样重试。 */
export interface AdminFeedbackDispositionRequest {
  command_id: string;
  disposition: string;
  note: string;
}

/** 处置回执；`replayed` 表示同 ID 同请求的重放。 */
export const AdminFeedbackDispositionResultResponseSchema = strictStruct({
  id: v.string(),
  disposition: v.string(),
  handled_at: v.string(),
  replayed: v.boolean(),
});

/** 处置回执。 */
export type AdminFeedbackDispositionResultResponse = v.InferOutput<
  typeof AdminFeedbackDispositionResultResponseSchema
>;

/** 处置命令的响应信封。 */
export const AdminFeedbackDispositionResponseSchema = strictStruct({
  feedback: AdminFeedbackDispositionResultResponseSchema,
});

/** 解析处置回执必须传入的字段策略：重复键或非整数词法即失败；回执本身没有数字字段。 */
export const ADMIN_FEEDBACK_RESPONSE_FIELD_POLICY = {
  uniqueKeys: "all",
  numbers: "integers",
} as const;
