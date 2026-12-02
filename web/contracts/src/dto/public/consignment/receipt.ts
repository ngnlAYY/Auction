// v2 共同回执字段与可重放的写操作拒绝码。

import * as v from "valibot";

/**
 * 写操作初次提交时记录的公开处置。
 *
 * `observation_appended`、`reservation_retired`、`accepted` 等内部处置只进持久命令账本，
 * 不出现在公开回执 DTO。
 */
export const ConsignmentDispositionV2Schema = v.picklist([
  "reservation_issued",
  "withdrawal_requested",
  "closed",
  "hold_set",
  "hold_released",
  "recheck_queued",
  "quarantine_released",
]);
/** v2 首次成功处置。 */
export type ConsignmentDispositionV2 = v.InferOutput<typeof ConsignmentDispositionV2Schema>;

/**
 * 写操作可返回的确定拒绝码与结果未知码。
 *
 * `command_id_conflict` 不写任何事实，因此不入命令账本。
 */
export const WriteRejectionCodeV2Schema = v.picklist([
  "command_id_conflict",
  "stale_version",
  "listing_not_active",
  "equipment_busy",
  "equipment_committed",
  "custody_unproven",
  "operations_hold",
  "season_closed",
  "hold_mismatch",
  "source_mismatch",
  "fence_mismatch",
  "evidence_unproven",
  "evidence_conflict",
  "disposition_conflict",
  "participant_ineligible",
  "bot_party",
  "action_not_allowed",
  "listing_limit_reached",
  "consignment_disabled",
  "mail_unavailable",
  "outcome_unknown",
]);
/** 写操作的拒绝码。 */
export type WriteRejectionCodeV2 = v.InferOutput<typeof WriteRejectionCodeV2Schema>;

/**
 * 写请求在进入命令账本前就被拒绝的请求错误码。
 *
 * 这些码表示请求形状、命令 ID、目标或查询本身无效，均可确定没有写入任何事实，客户端
 * 不得以“结果未知”重放业务命令。`503 consignment_unavailable` 不在本闭集内：它可能是
 * 提交前的能力不可用，也可能是提交结果未知，客户端只能按“结果未知，原样重放”处理。
 * 数据库的 v2 命令账本不记录本闭集。
 */
export const RequestErrorCodeV2Schema = v.picklist([
  "invalid_request",
  "invalid_command_id",
  "invalid_listing_id",
  "invalid_listing_request",
  "invalid_equipment_url",
  "invalid_price",
  "invalid_reason",
  "invalid_query",
  "command_not_found",
]);
/** 确定未写入的请求错误码。 */
export type RequestErrorCodeV2 = v.InferOutput<typeof RequestErrorCodeV2Schema>;
