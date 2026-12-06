// 个人寄售 MoogleMail 互动通知偏好的读取与更新 DTO。

import * as v from "valibot";

import { strictStruct } from "../../../wire";
import { CommandUuidV4Schema } from "./command";
import { ListingVersionSchema } from "./scalar";

/** 个人寄售 MM 互动通知偏好响应 schema；`global_enabled` 反映管理员总开关状态。 */
export const ConsignmentNotificationPreferenceResponseSchema = strictStruct({
  global_enabled: v.boolean(),
  offers: v.boolean(),
  comments: v.boolean(),
  sales: v.boolean(),
  version: ListingVersionSchema,
});
/** 个人寄售 MM 互动通知偏好。 */
export type ConsignmentNotificationPreferenceResponse = v.InferOutput<
  typeof ConsignmentNotificationPreferenceResponseSchema
>;

/** 更新个人寄售 MM 通知偏好请求（乐观锁版本与三类开关全部必填）。 */
export interface UpdateConsignmentNotificationPreferenceRequest {
  command_id: string;
  expected_version: number;
  offers: boolean;
  comments: boolean;
  sales: boolean;
}

/** 更新个人寄售 MM 通知偏好请求 schema。 */
export const UpdateConsignmentNotificationPreferenceRequestSchema = strictStruct({
  command_id: CommandUuidV4Schema,
  expected_version: ListingVersionSchema,
  offers: v.boolean(),
  comments: v.boolean(),
  sales: v.boolean(),
});
