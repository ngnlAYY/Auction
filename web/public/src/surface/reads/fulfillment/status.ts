// 履约状态的译文键与徽标语气映射。

import type { BadgeTone } from "@auction/web-shared/ui/components/badge";

/** 状态闭集到译文键与语气；颜色只是辅助提示，语义始终由状态文字表达。 */
const STATUS: Readonly<Record<string, readonly [key: string, tone: BadgeTone]>> = {
  unsold_return_pending: ["fulfillment-status-unsold-return-pending", "info"],
  unsold_return_sent: ["fulfillment-status-unsold-return-sent", "info"],
  unsold_returned: ["fulfillment-status-unsold-returned", "ok"],
  unsold_return_on_hold: ["fulfillment-status-unsold-return-on-hold", "warn"],
  payment_mail_pending: ["fulfillment-status-payment-mail-pending", "info"],
  awaiting_payment: ["fulfillment-status-awaiting-payment", "info"],
  payment_overdue: ["fulfillment-status-payment-overdue", "warn"],
  payment_defaulted: ["fulfillment-status-payment-defaulted", "warn"],
  payment_on_hold: ["fulfillment-status-payment-on-hold", "warn"],
  returned_by_buyer: ["fulfillment-status-returned-by-buyer", "warn"],
  returned_on_hold: ["fulfillment-status-returned-on-hold", "warn"],
  cod_resend_pending: ["fulfillment-status-cod-resend-pending", "info"],
  cod_resent_awaiting_payment: ["fulfillment-status-cod-resent-awaiting-payment", "info"],
  cod_return_limit_reached: ["fulfillment-status-cod-return-limit-reached", "warn"],
  handoff_pending: ["fulfillment-status-handoff-pending", "info"],
  handoff_sent: ["fulfillment-status-handoff-sent", "info"],
  handoff_on_hold: ["fulfillment-status-handoff-on-hold", "warn"],
  handoff_returned_by_buyer: ["fulfillment-status-handoff-returned-by-buyer", "warn"],
  payout_pending: ["fulfillment-status-payout-pending", "info"],
  payout_sent: ["fulfillment-status-payout-sent", "info"],
  payout_on_hold: ["fulfillment-status-payout-on-hold", "warn"],
  completed: ["fulfillment-status-completed", "ok"],
  equipment_lost: ["fulfillment-status-equipment-lost", "warn"],
  voided_return_pending: ["fulfillment-status-voided-return-pending", "danger"],
  voided_return_sent: ["fulfillment-status-voided-return-sent", "danger"],
  voided_returned: ["fulfillment-status-voided-returned", "danger"],
  voided_on_hold: ["fulfillment-status-voided-on-hold", "danger"],
  voided_refund_pending: ["fulfillment-status-voided-refund-pending", "danger"],
  voided_relisted: ["fulfillment-status-voided-relisted", "danger"],
  voided_relist_pending: ["fulfillment-status-voided-relist-pending", "danger"],
  voided_relist_unavailable: ["fulfillment-status-voided-relist-unavailable", "danger"],
};

/** 解码器已拒绝闭集外的取值，兜底只为不让页面因新状态崩溃。 */
export function statusKey(status: string): string {
  return tableEntry(status)?.[0] ?? "fulfillment-status-unknown";
}

/** 表外的撤销类状态仍按危险色，其余保留中性样式。 */
export function statusTone(status: string): BadgeTone {
  return tableEntry(status)?.[1] ?? (status.startsWith("voided_") ? "danger" : "neutral");
}

function tableEntry(status: string): readonly [key: string, tone: BadgeTone] | undefined {
  return Object.hasOwn(STATUS, status) ? STATUS[status] : undefined;
}
