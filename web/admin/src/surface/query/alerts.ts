// 告警台的 query 状态：状态筛选（闭集，默认 `active`）与页码。
// 备注与静默时长是提交前草稿，不入 URL。

import type { AdminAlertStatus } from "../../api/alerts";
import { type StatusPageQuery, statusPageQuery } from "./primitives";

/** 状态筛选闭集与服务端 `status` 参数一致；缺省只看活动告警。 */
const ALERTS = statusPageQuery<AdminAlertStatus>(["active", "resolved", "all"], "active");

export type AlertsQuery = StatusPageQuery<AdminAlertStatus>;

export const alertsQueryFiltered = ALERTS.filtered;
export const alertsQueryCleared = ALERTS.cleared;
export const alertStatusChoice = ALERTS.choice;
export const useAlertsQueryState = ALERTS.useState;
