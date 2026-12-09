// 将寄售契约的安全取值映射到本站译文键。

import type {
  ListingMode,
  LookupReason,
  StoredCommandCode,
} from "@auction/contracts/dto/public/consignment";
import type {
  ListingReasonV2,
  ListingStateV2,
  ListingViewV2,
} from "@auction/contracts/dto/public/consignment/listing-v2";
import { unreachable } from "@auction/web-shared/result";

const MODE_KEYS = {
  direct: "consignment-direct",
  consigned: "consignment-consigned",
} satisfies Record<ListingMode, string>;

const STATE_KEYS = {
  resolving: "consignment-resolving",
  displayed: "consignment-displayed",
  awaiting_deposit: "consignment-awaiting-deposit",
  deposit_accepted: "consignment-deposit-accepted",
  available: "consignment-available",
  sale_pending: "consignment-sale-pending",
  held_off_market: "consignment-held-off-market",
  withdrawal_pending: "consignment-withdrawal-pending",
  rejected: "consignment-rejected",
  expired: "consignment-expired",
  closed: "consignment-closed",
} satisfies Record<ListingStateV2, string>;

const VIEW_KEYS = {
  resolving: "consignment-resolving",
  lookup_failed: "consignment-lookup-failed",
  ineligible: "consignment-ineligible",
  displayed: "consignment-displayed",
  awaiting_deposit: "consignment-awaiting-deposit",
  deposit_accepted: "consignment-deposit-accepted",
  available: "consignment-available",
  sale_pending: "consignment-sale-pending",
  held_off_market: "consignment-held-off-market",
  withdrawal_pending: "consignment-withdrawal-pending",
  expired: "consignment-expired",
  closed: "consignment-closed",
} satisfies Record<ListingViewV2["kind"], string>;

const LISTING_REASON_KEYS = {
  not_tradeable: "consignment-not-tradeable",
  owner_missing: "consignment-owner-missing",
  owner_mismatch: "consignment-owner-mismatch",
  history_owner_mismatch: "consignment-history-owner-mismatch",
  history_alias_conflict: "consignment-history-alias-conflict",
  history_unproven: "consignment-history-unproven",
  equipment_busy: "consignment-equipment-busy",
  equipment_not_found: "consignment-equipment-not-found",
  source_request_rejected: "consignment-source-request-rejected",
  source_http_invalid: "consignment-source-http-invalid",
  source_schema_invalid: "consignment-source-schema-invalid",
  source_shape_unconfirmed: "consignment-source-shape-unconfirmed",
  source_identity_mismatch: "consignment-source-identity-mismatch",
  source_too_large: "consignment-source-too-large",
  lookup_exhausted: "consignment-lookup-exhausted",
  credential_unavailable: "consignment-credential-unavailable",
  auction_lot_created: "consignment-auction-lot-created",
  seller_ineligible: "consignment-seller-ineligible",
  service_disabled: "consignment-service-disabled",
  seller_cancelled: "consignment-seller-cancelled",
  admin_delisted: "consignment-admin-delisted",
  lookup_deadline: "consignment-lookup-deadline",
  display_expired: "consignment-display-expired",
  deposit_expired: "consignment-deposit-expired",
  unpaid_recovered: "consignment-unpaid-recovered",
  paid_returned: "consignment-paid-returned",
  quota_blocked: "consignment-quota-blocked",
  operations_hold: "consignment-operations-hold",
  review: "consignment-review",
  sold: "consignment-sold",
  withdrawn_delivered: "consignment-withdrawn-delivered",
  season_closed: "consignment-season-closed",
  loss_confirmed: "consignment-loss-confirmed",
} satisfies Record<ListingReasonV2, string>;

const LOOKUP_REASON_KEYS = {
  source_unavailable: "consignment-source-unavailable",
  source_timeout: "consignment-source-timeout",
  source_rate_limited: "consignment-source-rate-limited",
} satisfies Record<LookupReason, string>;

// 契约闭集只含已落账结果。下架的即时冲突见 `docs/contracts/routes.md`；其余拒绝走 Admin 通用提示。
// 新增 HTTP 错误码时要同步这张表。
type WriteErrorKey = StoredCommandCode | "command_id_conflict";

const WRITE_ERROR_KEYS = {
  ok: null,
  accepted: null,
  participant_ineligible: null,
  listing_not_found: null,
  already_open: null,
  equipment_busy: null,
  history_unproven: null,
  history_owner_mismatch: null,
  history_alias_conflict: null,
  fee_changed: null,
  stale_version: "consignment-stale-version",
  listing_not_active: "consignment-listing-not-active",
  world_unavailable: null,
  registration_rate_limited: null,
  listing_limit_reached: null,
  command_id_conflict: "consignment-command-conflict",
} satisfies Record<WriteErrorKey, string | null>;

function isMappedWriteCode(code: string): code is keyof typeof WRITE_ERROR_KEYS {
  return Object.hasOwn(WRITE_ERROR_KEYS, code);
}

/** 挂单模式的译文键。 */
export function listingModeKey(mode: ListingMode): string {
  return MODE_KEYS[mode];
}

/** 持久态或有效态的译文键。 */
export function listingStateKey(state: ListingStateV2): string {
  return STATE_KEYS[state];
}

/** 挂单视图的译文键。 */
export function listingViewKey(kind: ListingViewV2["kind"]): string {
  return VIEW_KEYS[kind];
}

/** 挂单的资格、解析终止、关闭与到期原因的译文键。 */
export function listingReasonKey(reason: ListingReasonV2): string {
  return LISTING_REASON_KEYS[reason];
}

/** 解析进度或解析失败视图中最近一次暂时失败的译文键。 */
export function listingLookupReasonKey(reason: LookupReason): string {
  return LOOKUP_REASON_KEYS[reason];
}

/** 已知写入错误的专用译文键；返回 null 时沿用调用方的通用提示。 */
export function listingWriteErrorKey(code: string): string | null {
  return isMappedWriteCode(code) ? WRITE_ERROR_KEYS[code] : null;
}

/** 挂单有效状态对应的徽章语义修饰类。 */
export function listingStateBadgeClass(state: ListingStateV2): string {
  switch (state) {
    case "available":
    case "deposit_accepted":
    case "displayed":
      return "admin-dashboard-badge admin-dashboard-badge--ok";
    case "awaiting_deposit":
    case "sale_pending":
    case "held_off_market":
    case "withdrawal_pending":
      return "admin-dashboard-badge admin-dashboard-badge--warn";
    case "rejected":
      return "admin-dashboard-badge admin-dashboard-badge--error";
    case "resolving":
    case "expired":
    case "closed":
      return "admin-dashboard-badge admin-dashboard-badge--neutral";
    default:
      return unreachable(state);
  }
}
