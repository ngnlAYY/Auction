// 账号统一竞价警告渠道；不修改单件标记，也不重新路由已排队通知。

import * as v from "valibot";
import { integer, struct } from "../../wire";

/** 渠道偏好的 wire 闭集：MM 与 PM 各自独立，与后端 `LotWatchChannels::preference/as_str`
 * 同一张表；闭集之外的值由服务端失败关闭。 */
export const PublicLotWatchChannelSchema = v.picklist(["none", "mm", "pm", "both"]);
/** 账号竞价警告渠道。 */
export type PublicLotWatchChannel = v.InferOutput<typeof PublicLotWatchChannelSchema>;

/** 服务器权威偏好。`channel` 是闭集 `none`/`mm`/`pm`/`both`：MM 与 PM 各自独立，可同时启用
 * （同一被超事件两个渠道各发一条），也可都关闭（标记只作收藏）；version 为正 i64。 */
export const PublicLotWatchPreferenceResponseSchema = struct({
  user_id: v.string(),
  /** 后端字段类型是 `String`，闭集校验在应用层；这里保留字符串，闭集取值见
   * `PublicLotWatchChannelSchema`，消费方不要各自抄写。 */
  channel: v.string(),
  // CAS 版本正数递增；0 或负数不是权威版本。
  version: v.pipe(integer, v.minValue(1)),
  /** PM 渠道当前是否可用（论坛同步已启用且账号已绑定论坛账号）；不可用时启用 PM 的保存被拒绝。 */
  pm_available: v.boolean(),
});

export type PublicLotWatchPreferenceResponse = v.InferOutput<
  typeof PublicLotWatchPreferenceResponseSchema
>;

/** 完整稳定 CAS 请求；未知结果必须原样重试。`channel` 沿用旧接口的 `string` 以便原样重放，
 * 闭集见 `PublicLotWatchChannelSchema`，闭集外的值由服务端拒绝。 */
export interface PublicSetLotWatchPreferenceRequest {
  command_id: string;
  channel: string;
  expected_version: number;
}
