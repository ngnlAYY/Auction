// 通用响应、健康探针、实时事件与错误 DTO 的线上 schema。

import * as v from "valibot";
import { int32, integer, jsonValue, optionalNullable, struct } from "../wire";

/** 统一外壳的公共字段；成功与带数据的错误外壳共用同一份 entries。 */
const ENVELOPE_ENTRIES = {
  code: v.string(),
  message: v.string(),
} as const;

/** 已发布的统一响应外壳的成功形式；HTTP 状态与 `code` 的组合见路由契约。 */
export function apiResponseSchema<const TSchema extends v.GenericSchema>(dataSchema: TSchema) {
  return struct({
    ...ENVELOPE_ENTRIES,
    data: dataSchema,
  });
}

/** 成功外壳；公共字段与 `apiResponseSchema` 同源，`data` 由泛型给定。 */
export type ApiResponse<T> = v.InferOutput<v.ObjectSchema<typeof ENVELOPE_ENTRIES, undefined>> & {
  data: T;
};

/** 进程就绪探针数据。 */
export const HealthReadyDataSchema = struct({
  ready: v.boolean(),
});

export type HealthReadyData = v.InferOutput<typeof HealthReadyDataSchema>;

/** Public 持久化实时事件的安全信封；负载已由应用层事件注册表校验。
 * 不暴露数据库内部状态版本列或 origin 字段。 */
export const PublicRealtimeEventResponseSchema = struct({
  event_id: v.string(),
  stream_sequence: integer,
  kind: v.string(),
  schema_version: int32,
  payload: jsonValue,
  created_at: v.string(),
});

export type PublicRealtimeEventResponse = v.InferOutput<typeof PublicRealtimeEventResponseSchema>;

export const PublicRealtimeResponseSchema = struct({
  auction_id: v.string(),
  events: v.array(PublicRealtimeEventResponseSchema),
  next_after: integer,
  has_more: v.boolean(),
  refetch_required: v.boolean(),
});

export type PublicRealtimeResponse = v.InferOutput<typeof PublicRealtimeResponseSchema>;

/** 统一错误响应；可选数据缺省时仍固定输出 `data: null`。 */
export const ApiErrorResponseSchema = struct({
  code: v.string(),
  message: v.string(),
  data: optionalNullable(jsonValue),
  request_id: optionalNullable(v.string()),
});

export type ApiErrorResponse = v.InferOutput<typeof ApiErrorResponseSchema>;
