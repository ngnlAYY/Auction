// 投递 API 与玩家支持共用的常量；单独成模块，避免 `index` 与 `player-support` 互相引用。

/** 与服务端 `MAX_PLAYER_SUPPORT_ROWS` 对齐；超过即视为损坏响应。 */
export const MAX_PLAYER_SUPPORT_ROWS = 50;

/** 列表与玩家支持请求的扩展投影（`include` 取值）。本页面的闭集认识结算退件 Take 来源
 * （`settlement_return_action`）与装备收回处置（`recovery_equipment_recovered`），必须显式请求；
 * 服务端缺省投影只输出升级前页面认识的值。 */
export const DELIVERY_PROJECTION_INCLUDE = "settlement_returns";
