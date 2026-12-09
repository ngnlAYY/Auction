// Admin 隔离详情的闭集译文键映射、布尔展示、回执字段提取与安全错误文案。

import type {
  QuarantineDecisionKind,
  QuarantineObservationItemKind,
  QuarantineReason,
  QuarantineReleaseReceipt,
  QuarantineState,
} from "@auction/contracts/dto/admin/consignment/quarantine";
import { unreachable } from "@auction/web-shared/result";
import { t } from "@auction/web-shared/ui/i18n";

/** 隔离解除的六种决定选项。 */
export const DECISION_KINDS = [
  "accept",
  "return",
  "archive_empty",
  "acquire_return",
  "auction_return_case",
  "auction_recovery_return",
] as const satisfies readonly QuarantineDecisionKind[];

/** 校验选择器值是否属于隔离解除的六种决定。 */
export function isDecisionKind(value: string): value is QuarantineDecisionKind {
  return (DECISION_KINDS as readonly string[]).includes(value);
}

/** 隔离状态的译文键。 */
export const STATE_KEYS = {
  active: "consignment-quarantine-state-active",
  released: "consignment-quarantine-state-released",
} satisfies Record<QuarantineState, string>;

/** 隔离原因的译文键。 */
export const REASON_KEYS = {
  duplicate_raw_eid: "consignment-quarantine-reason-duplicate_raw_eid",
  canonical_alias_ambiguous: "consignment-quarantine-reason-canonical_alias_ambiguous",
  unknown_attachment: "consignment-quarantine-reason-unknown_attachment",
  list_detail_conflict: "consignment-quarantine-reason-list_detail_conflict",
  asset_count_unknown: "consignment-quarantine-reason-asset_count_unknown",
  same_name_changed_uid: "consignment-quarantine-reason-same_name_changed_uid",
  identity_unproven: "consignment-quarantine-reason-identity_unproven",
  amount_unproven: "consignment-quarantine-reason-amount_unproven",
  return_unproven: "consignment-quarantine-reason-return_unproven",
  take_unproven: "consignment-quarantine-reason-take_unproven",
  unsafe_return_shape: "consignment-quarantine-reason-unsafe_return_shape",
  suspected_system_rts: "consignment-quarantine-reason-suspected_system_rts",
} satisfies Record<QuarantineReason, string>;

/** 观察附件种类的译文键。 */
export const ITEM_KEYS = {
  equipment: "consignment-quarantine-item-equipment",
  credits: "consignment-quarantine-item-credits",
  cod: "consignment-quarantine-item-cod",
  unknown: "consignment-quarantine-item-unknown",
} satisfies Record<QuarantineObservationItemKind, string>;

/** 解除决定的译文键。 */
export const DECISION_KEYS = {
  accept: "consignment-quarantine-decision-accept",
  return: "consignment-quarantine-decision-return",
  archive_empty: "consignment-quarantine-decision-archive_empty",
  acquire_return: "consignment-quarantine-decision-acquire_return",
  auction_return_case: "consignment-quarantine-decision-auction_return_case",
  auction_recovery_return: "consignment-quarantine-decision-auction_recovery_return",
} satisfies Record<QuarantineDecisionKind, string>;

/** 解除隔离回执按分支平铺的标量字段。 */
export interface ReleaseReceiptField {
  readonly labelKey: string;
  readonly value: string;
  readonly code: boolean;
}

/** 观察记录的可空布尔字段显示文案。 */
export function boolLabel(value: boolean | null): string {
  if (value === null) return "—";
  return value ? t("delivery-detail-yes") : t("delivery-detail-no");
}

/** 提取解除回执在各自决定分支下的附加事实字段（`accept` 的列表由组件单独渲染）。 */
export function releaseReceiptFields(
  receipt: QuarantineReleaseReceipt,
): readonly ReleaseReceiptField[] {
  switch (receipt.decision_kind) {
    case "accept":
    case "return":
    case "archive_empty":
      return [];
    case "acquire_return":
      return [
        { labelKey: "consignment-quarantine-intake", value: receipt.return_intake_id, code: true },
        {
          labelKey: "consignment-quarantine-round",
          value: String(receipt.original_round),
          code: false,
        },
        { labelKey: "consignment-quarantine-take-work", value: receipt.take_work_id, code: true },
        {
          labelKey: "consignment-quarantine-take-delivery",
          value: receipt.take_delivery_id,
          code: true,
        },
      ];
    case "auction_return_case":
      return [
        {
          labelKey: "consignment-quarantine-return-mail",
          value: receipt.return_mail_id,
          code: true,
        },
        {
          labelKey: "consignment-quarantine-obligation",
          value: receipt.obligation_id ?? "—",
          code: true,
        },
        {
          labelKey: "consignment-quarantine-evidence",
          value: receipt.return_evidence_id,
          code: true,
        },
      ];
    case "auction_recovery_return":
      return [
        {
          labelKey: "consignment-quarantine-return-mail",
          value: receipt.return_mail_id,
          code: true,
        },
        {
          labelKey: "consignment-quarantine-obligation",
          value: receipt.obligation_id,
          code: true,
        },
        { labelKey: "consignment-quarantine-recovery", value: receipt.recovery_id, code: true },
        {
          labelKey: "consignment-quarantine-handoff",
          value: receipt.recovery_handoff_id,
          code: true,
        },
      ];
    default:
      return unreachable(receipt);
  }
}

/** 将隔离读写错误码映射为安全中文/多语提示，未专设的错误交由寄售通用提示兜底。 */
export function quarantineErrorMessage(code: string, fallback: (code: string) => string): string {
  switch (code) {
    case "listing_not_found":
      return t("consignment-quarantine-not-found");
    case "invalid_request":
      return t("consignment-quarantine-invalid-request");
    case "stale_version":
      return t("consignment-stale-version");
    case "source_mismatch":
      return t("consignment-quarantine-source-mismatch");
    case "evidence_unproven":
      return t("consignment-quarantine-evidence-unproven");
    case "evidence_conflict":
      return t("consignment-quarantine-evidence-conflict");
    case "disposition_conflict":
      return t("consignment-quarantine-disposition-conflict");
    case "action_not_allowed":
      return t("consignment-quarantine-action-not-allowed");
    case "hold_mismatch":
      return t("consignment-quarantine-hold-mismatch");
    case "outcome_unknown":
      return t("consignment-quarantine-outcome-unknown");
    case "command_id_conflict":
      return t("consignment-command-conflict");
    case "season_closed":
      return t("consignment-season-closed");
    default:
      return fallback(code);
  }
}
