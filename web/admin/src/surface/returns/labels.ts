// 结算退件页的闭集取值到译文键的映射与安全细节文本。
//
// 每个闭集取值都有固定的 Fluent 键；解码已拒绝闭集外的值，这里只兜底原样显示。键映射与
// 取译文分开，单元测试据此核对契约闭集逐项有译文、五种语言键集合一致。

import type {
  ADMIN_SETTLEMENT_RETURN_STATUSES,
  AdminSettlementReturnSummaryResponse,
} from "@auction/contracts/dto/admin/returns";
import { compareText } from "@auction/web-shared/text";
import { type BadgeTone, badgeClass } from "@auction/web-shared/ui/components/badge";
import { t } from "@auction/web-shared/ui/i18n";
import { validUuid } from "@auction/web-shared/ui/validation";
import { tableValue } from "../label-table";

const STATUS_KEYS = {
  quarantined: "settlement-return-status-quarantined",
  recheck_pending: "settlement-return-status-recheck-pending",
  awaiting_decision: "settlement-return-status-awaiting-decision",
  take_pending: "settlement-return-status-take-pending",
  take_unknown: "settlement-return-status-take-unknown",
  resend_pending: "settlement-return-status-resend-pending",
  held: "settlement-return-status-held",
  resent: "settlement-return-status-resent",
  inbox_closed: "settlement-return-status-inbox-closed",
  reviewed: "settlement-return-status-reviewed",
};

/** 闭集取值到译文键的查表函数；闭集外的值返回 null，不命中原型键。 */
function keyTable(table: Readonly<Record<string, string>>): (value: string) => string | null {
  return (value) => tableValue(table, value) ?? null;
}

export const statusKey = keyTable(STATUS_KEYS);

// 退件状态的语气：需要人工核对的 danger，等待中的 warn，已结案中性。
const STATUS_TONES = {
  quarantined: "danger",
  take_unknown: "danger",
  awaiting_decision: "warn",
  recheck_pending: "warn",
  take_pending: "warn",
  resend_pending: "warn",
  held: "neutral",
  resent: "neutral",
  inbox_closed: "neutral",
  reviewed: "neutral",
} satisfies Record<(typeof ADMIN_SETTLEMENT_RETURN_STATUSES)[number], BadgeTone>;

/** 退件状态的徽标语气；闭集外的值按中性显示。 */
export function returnStatusTone(status: string): BadgeTone {
  return tableValue<BadgeTone>(STATUS_TONES, status) ?? "neutral";
}

/** 退件状态徽标的类名。 */
export function returnStatusBadgeClass(status: string): string {
  return badgeClass(returnStatusTone(status));
}

const MATCH_KEYS = {
  untrusted: "settlement-return-match-untrusted",
  unbound: "settlement-return-match-unbound",
  fulfillment_terminal: "settlement-return-match-fulfillment-terminal",
  manual_reconcile: "settlement-return-match-manual-reconcile",
};

export const matchKey = keyTable(MATCH_KEYS);

const REASON_KEYS = {
  source_unproven: "settlement-return-reason-source-unproven",
  evidence_invalid: "settlement-return-reason-evidence-invalid",
  obligation_unknown: "settlement-return-reason-obligation-unknown",
  subject_kind_mismatch: "settlement-return-reason-subject-kind-mismatch",
  delivery_unsent: "settlement-return-reason-delivery-unsent",
  world_mismatch: "settlement-return-reason-world-mismatch",
  dispatch_unknown: "settlement-return-reason-dispatch-unknown",
  dispatch_ambiguous: "settlement-return-reason-dispatch-ambiguous",
  dispatch_already_returned: "settlement-return-reason-dispatch-already-returned",
  dispatch_superseded: "settlement-return-reason-dispatch-superseded",
  body_unproven: "settlement-return-reason-body-unproven",
  returned_assets_match: "settlement-return-reason-returned-assets-match",
  returned_assets_mismatch: "settlement-return-reason-returned-assets-mismatch",
  received_before_send: "settlement-return-reason-received-before-send",
};

export const reasonKey = keyTable(REASON_KEYS);

const ACTION_KEYS = {
  reclaim_and_resend: "settlement-return-action-reclaim-and-resend",
  reclaim_and_hold: "settlement-return-action-reclaim-and-hold",
  resend_from_custody: "settlement-return-action-resend-from-custody",
  close_inbox: "settlement-return-action-close-inbox",
  acknowledge: "settlement-return-action-acknowledge",
  recheck: "settlement-return-action-recheck",
  retry_take: "settlement-return-action-retry-take",
};

export const actionKey = keyTable(ACTION_KEYS);

const ACTION_EFFECT_KEYS = {
  reclaim_and_resend: "settlement-return-effect-reclaim-and-resend",
  reclaim_and_hold: "settlement-return-effect-reclaim-and-hold",
  resend_from_custody: "settlement-return-effect-resend-from-custody",
  close_inbox: "settlement-return-effect-close-inbox",
  acknowledge: "settlement-return-effect-acknowledge",
  recheck: "settlement-return-effect-recheck",
  retry_take: "settlement-return-effect-retry-take",
};

/** 处理动作在确认框中的后果说明键；说明只描述服务端冻结的后果，不提供可编辑的资产或收件人。 */
export const actionEffectKey = keyTable(ACTION_EFFECT_KEYS);

const BLOCKER_KEYS = {
  untrusted: "settlement-return-blocker-untrusted",
  unbound: "settlement-return-blocker-unbound",
  assets_mismatch: "settlement-return-blocker-assets-mismatch",
  state_conflict: "settlement-return-blocker-state-conflict",
  resend_limit: "settlement-return-blocker-resend-limit",
  obligation_ineligible: "settlement-return-blocker-obligation-ineligible",
  proof_required: "settlement-return-blocker-proof-required",
  send_unresolved: "settlement-return-blocker-send-unresolved",
  observation_required: "settlement-return-blocker-observation-required",
};

export const blockerKey = keyTable(BLOCKER_KEYS);

const LOCATION_KEYS = {
  unverified: "settlement-return-location-unverified",
  returned_in_inbox: "settlement-return-location-returned-in-inbox",
  take_in_progress: "settlement-return-location-take-in-progress",
  location_unknown: "settlement-return-location-location-unknown",
  taken_awaiting_resend: "settlement-return-location-taken-awaiting-resend",
  taken_in_custody: "settlement-return-location-taken-in-custody",
  resent_in_transit: "settlement-return-location-resent-in-transit",
};

/** 资产位置的译文键；文案明确区分“已寄出”“仍在 Bot 收件箱”“已领回”与“代管”。 */
export const locationKey = keyTable(LOCATION_KEYS);

/** 补寄案的结案证据只证明寄出；案件不再跟踪后续持有人或领取状态。 */
export function showsAssetLocation(status: string): boolean {
  return status !== "resent";
}

const PLAN_KEYS = {
  resend: "settlement-return-plan-resend",
  hold: "settlement-return-plan-hold",
};

export const planKey = keyTable(PLAN_KEYS);

const EVENT_KEYS = {
  opened: "settlement-return-event-opened",
  acknowledged: "settlement-return-event-acknowledged",
  recheck_requested: "settlement-return-event-recheck-requested",
  recheck_rebound: "settlement-return-event-recheck-rebound",
  recheck_unchanged: "settlement-return-event-recheck-unchanged",
  take_requested: "settlement-return-event-take-requested",
  take_activated: "settlement-return-event-take-activated",
  take_proven: "settlement-return-event-take-proven",
  take_unknown: "settlement-return-event-take-unknown",
  take_observed: "settlement-return-event-take-observed",
  take_retry_requested: "settlement-return-event-take-retry-requested",
  held: "settlement-return-event-held",
  resend_authorized: "settlement-return-event-resend-authorized",
  resent: "settlement-return-event-resent",
  inbox_closed: "settlement-return-event-inbox-closed",
};

export const eventKey = keyTable(EVENT_KEYS);

const KIND_KEYS = {
  winner_equipment_cod: "settlement-return-kind-winner-equipment-cod",
  winner_payment_carrier_cod: "settlement-return-kind-winner-payment-carrier-cod",
  winner_equipment_handoff: "settlement-return-kind-winner-equipment-handoff",
  seller_payout: "settlement-return-kind-seller-payout",
  buyer_refund: "settlement-return-kind-buyer-refund",
  unsold_return: "settlement-return-kind-unsold-return",
  withdrawn_return: "settlement-return-kind-withdrawn-return",
};

export const kindKey = keyTable(KIND_KEYS);

const TAKE_UNKNOWN_REASON_KEYS = {
  assets_claimable: "settlement-return-take-unknown-reason-assets-claimable",
  assets_unclaimable: "settlement-return-take-unknown-reason-assets-unclaimable",
  assets_changed: "settlement-return-take-unknown-reason-assets-changed",
  mail_missing: "settlement-return-take-unknown-reason-mail-missing",
  receipt_unproven: "settlement-return-take-unknown-reason-receipt-unproven",
  session_changed: "settlement-return-take-unknown-reason-session-changed",
  take_unverifiable: "settlement-return-take-unknown-reason-take-unverifiable",
  disposition_conflict: "settlement-return-take-unknown-reason-disposition-conflict",
  awaiting_observation: "settlement-return-take-unknown-reason-awaiting-observation",
};

/** Take 结果未知原因的译文键（原因名称）。 */
export const takeUnknownReasonKey = keyTable(TAKE_UNKNOWN_REASON_KEYS);

const TAKE_UNKNOWN_GUIDANCE_KEYS = {
  assets_claimable: "settlement-return-take-unknown-guidance-assets-claimable",
  assets_unclaimable: "settlement-return-take-unknown-guidance-assets-unclaimable",
  assets_changed: "settlement-return-take-unknown-guidance-assets-changed",
  mail_missing: "settlement-return-take-unknown-guidance-mail-missing",
  receipt_unproven: "settlement-return-take-unknown-guidance-receipt-unproven",
  session_changed: "settlement-return-take-unknown-guidance-session-changed",
  take_unverifiable: "settlement-return-take-unknown-guidance-take-unverifiable",
  disposition_conflict: "settlement-return-take-unknown-guidance-disposition-conflict",
  awaiting_observation: "settlement-return-take-unknown-guidance-awaiting-observation",
};

/** Take 结果未知原因的运维指引译文键；与告警通知的指引同一口径。 */
export const takeUnknownGuidanceKey = keyTable(TAKE_UNKNOWN_GUIDANCE_KEYS);

const TAKE_STATE_KEYS = {
  pending: "settlement-return-take-state-pending",
  enqueued: "settlement-return-take-state-enqueued",
  satisfied: "settlement-return-take-state-satisfied",
  manual_reconcile: "settlement-return-take-state-manual-reconcile",
};

/** 持久 Take 执行状态的译文键。 */
export const takeStateKey = keyTable(TAKE_STATE_KEYS);

/** 取闭集译文；键缺失（解码已拒绝，理论上不会发生）时原样显示。 */
export function label(key: (value: string) => string | null, value: string): string {
  const messageId = key(value);
  return messageId === null ? value : t(messageId);
}

/** 事件安全细节的单行文本：按键名排序，只展示标量；嵌套值以省略号代替，不展开任意结构。 */
export function eventDetailsText(details: unknown): string {
  if (typeof details !== "object" || details === null || Array.isArray(details)) {
    return "";
  }
  const entries = Object.entries(details);
  entries.sort((left, right) => compareText(left[0], right[0]));
  return entries
    .map(([key, value]) => {
      const text = scalarText(value);
      return `${key}=${text}`;
    })
    .join(" · ");
}

function scalarText(value: unknown): string {
  if (value === null) {
    return "-";
  }
  if (typeof value === "boolean") {
    return value ? "true" : "false";
  }
  if (typeof value === "number") {
    return String(value);
  }
  if (typeof value === "string") {
    return value;
  }
  return "…";
}

/** 投递来源为结算退件 Take 时，取出其案件 ID（`settlement_return:<案件 ID>`）；只接受规范 UUID。 */
export function settlementReturnCase(originKind: string, originId: string): string | null {
  if (originKind !== "settlement_return_action") {
    return null;
  }
  const prefix = "settlement_return:";
  if (!originId.startsWith(prefix)) {
    return null;
  }
  const caseId = originId.slice(prefix.length);
  return validUuid(caseId) ? caseId : null;
}

/** 退回资产摘要：Credits、COD 与附件件数，全部来自服务端冻结证据。 */
export function assetsText(item: AdminSettlementReturnSummaryResponse): string {
  return t("settlement-return-assets-value", {
    credits: String(item.credits),
    cod: String(item.cod),
    attachments: String(item.attachment_count),
  });
}
