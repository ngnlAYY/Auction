// 运行参数响应的字段闭集、枚举及安全整数校验。

import { isWorld } from "@auction/contracts/dto/world";
import { jsonExactObject } from "@auction/web-shared/net/wire";

import { safeU64 } from "../validation";
import {
  fieldValue,
  hasField,
  validScalars,
  validScalarsWithSigned,
  validStringArray,
} from "./fields";

/** 单个子区块的闭集字段，按值类型分列。 */
interface OperationsBlockShape {
  readonly bool?: readonly string[];
  readonly text?: readonly string[];
  readonly unsigned?: readonly string[];
  readonly signed?: readonly string[];
  readonly nested?: readonly string[];
}

type OperationsBlock =
  | "mail.send_intervals"
  | "mail.send_classes"
  | "mail"
  | "economics"
  | "schedule"
  | "forum"
  | "alerts"
  | "worker"
  | "worker.delivery"
  | "worker.fulfillment"
  | "worker.recovery";

/**
 * `operations` 各子区块的字段清单；响应校验与表单的标量路径共用。
 * 区块与字段的声明顺序即表单写回与报告首个错误的顺序。可省略的早鸟区块不在表内。
 */
export const OPERATIONS_SHAPE: Readonly<Record<OperationsBlock, OperationsBlockShape>> = {
  "mail.send_intervals": {
    unsigned: [
      "outbid_seconds",
      "account_seconds",
      "intake_seconds",
      "settlement_seconds",
      "equipment_seconds",
      "operations_seconds",
      "manual_seconds",
    ],
  },
  "mail.send_classes": {
    bool: [
      "account_reply",
      "intake_reply",
      "settlement_notice",
      "outbid_reminder",
      "player_summary",
      "operations_alert",
    ],
  },
  mail: {
    bool: ["managed", "rekey_enabled"],
    text: ["schedule"],
    unsigned: [
      "maximum_response_bytes",
      "minimum_request_interval_millis",
      "request_timeout_seconds",
      "batch_size",
      "maximum_pages",
      "jitter_seconds",
      "lease_duration_seconds",
      "renew_interval_seconds",
      "fetch_attempts",
      "fetch_timeout_seconds",
      "process_attempts",
      "item_timeout_seconds",
      "batch_timeout_seconds",
      "retry_base_seconds",
      "retry_maximum_seconds",
      "account_reply_window_seconds",
      "explanation_mail_window_seconds",
      "explanation_mail_limit",
    ],
    nested: ["send_intervals", "send_classes"],
  },
  economics: {
    bool: ["managed", "proxy_enabled"],
    text: ["proxy_default_mode"],
    unsigned: ["proxy_max_outbid_uses"],
    signed: [
      "start_price",
      "bid_increment_ppm",
      "soft_close_window_seconds",
      "soft_close_extension_seconds",
      "cancel_cutoff_seconds",
      "proxy_slow_interval_seconds",
      "final_phase_lead_seconds",
    ],
  },
  schedule: {
    bool: ["managed", "enabled"],
    text: [
      "timezone",
      "preview_day",
      "preview_time",
      "open_day",
      "open_time",
      "nominal_end_day",
      "nominal_end_time",
    ],
    nested: ["worlds"],
  },
  forum: {
    bool: ["managed", "enabled"],
    unsigned: [
      "batch_size",
      "poll_interval_seconds",
      "jitter_seconds",
      "maximum_response_bytes",
      "maximum_topic_pages",
      "minimum_request_interval_millis",
      "request_timeout_seconds",
      "item_timeout_seconds",
      "lease_duration_seconds",
    ],
  },
  alerts: {
    bool: ["managed", "enabled"],
    text: ["world_id", "recipient"],
    unsigned: [
      "scan_interval_seconds",
      "jitter_seconds",
      "source_timeout_seconds",
      "batch_window_seconds",
      "cooldown_seconds",
      "claim_lease_seconds",
      "retry_delay_seconds",
      "max_signals_per_scan",
      "max_batch_items",
      "max_body_bytes",
      "delivery_pending_age_seconds",
      "fulfillment_backlog_age_seconds",
      "fulfillment_collection_overdue_age_seconds",
      "recovery_overdue_age_seconds",
    ],
    signed: [
      "delivery_pending_count_threshold",
      "delivery_manual_reconcile_count_threshold",
      "fulfillment_backlog_count_threshold",
      "recovery_overdue_count_threshold",
    ],
  },
  worker: {
    bool: ["managed"],
    unsigned: [
      "concurrency",
      "poll_interval_seconds",
      "batch_limit",
      "jitter_seconds",
      "item_timeout_seconds",
      "recovery_retry_delay_seconds",
    ],
    nested: ["delivery", "fulfillment", "recovery"],
  },
  "worker.delivery": {
    unsigned: [
      "batch_limit",
      "poll_interval_seconds",
      "jitter_seconds",
      "lease_duration_seconds",
      "renew_interval_seconds",
      "sending_grace_seconds",
      "request_timeout_seconds",
      "finalize_timeout_seconds",
    ],
  },
  "worker.fulfillment": {
    unsigned: [
      "batch_limit",
      "concurrency",
      "poll_interval_seconds",
      "jitter_seconds",
      "lease_duration_seconds",
      "item_timeout_seconds",
      "retry_delay_seconds",
    ],
  },
  "worker.recovery": {
    unsigned: [
      "batch_limit",
      "concurrency",
      "poll_interval_seconds",
      "jitter_seconds",
      "lease_duration_seconds",
      "item_timeout_seconds",
      "health_refresh_interval_seconds",
      "evidence_stale_after_seconds",
    ],
    signed: ["low_balance_threshold"],
  },
};

function validBlock(
  value: unknown,
  block: OperationsBlock,
  optionalNested: readonly string[] = [],
): boolean {
  const { bool = [], text = [], unsigned = [], signed = [], nested = [] } = OPERATIONS_SHAPE[block];
  const declaredNested = [...nested, ...optionalNested];
  return validScalarsWithSigned(value, bool, text, unsigned, signed, declaredNested);
}

/** 校验 `operations` 区块的闭集结构与各子区块字段。 */
export function validOperations(value: unknown): boolean {
  const document = jsonExactObject(value, [
    "economics",
    "schedule",
    "forum",
    "alerts",
    "worker",
    "mail",
  ]);
  if (document === null) {
    return false;
  }
  return (
    requiredField(document, "economics", validEconomics) &&
    requiredField(document, "schedule", validSchedule) &&
    requiredField(document, "forum", validForum) &&
    requiredField(document, "alerts", validAlerts) &&
    requiredField(document, "worker", validWorker) &&
    requiredField(document, "mail", validMail)
  );
}

/** 服务端已补齐邮件区块的默认值。缺键即视为响应结构损坏。 */
function validMail(value: unknown): boolean {
  return (
    validBlock(value, "mail") &&
    validBlock(fieldValue(value, "send_intervals"), "mail.send_intervals") &&
    validBlock(fieldValue(value, "send_classes"), "mail.send_classes")
  );
}

function validEconomics(value: unknown): boolean {
  if (!validBlock(value, "economics")) {
    return false;
  }
  const mode = fieldValue(value, "proxy_default_mode");
  return mode === "fast" || mode === "slow";
}

function validSchedule(value: unknown): boolean {
  // 早鸟区块可省略；直接校验借用字段，不复制整份排期后递归移除可选区块。
  let optional: readonly string[] = [];
  // 用 `hasField` 区分缺键与显式 `null`；显式 `null` 仍交给早鸟校验并拒绝。
  if (hasField(value, "early_bird")) {
    const earlyBird = fieldValue(value, "early_bird");
    if (!validEarlyBird(earlyBird)) {
      return false;
    }
    optional = ["early_bird"];
  }
  if (!validBlock(value, "schedule", optional)) {
    return false;
  }
  return (
    validWorldList(fieldValue(value, "worlds")) &&
    ["preview_day", "open_day", "nominal_end_day"].every((name) =>
      isWeekday(fieldValue(value, name)),
    )
  );
}

function validWorldList(value: unknown): boolean {
  return Array.isArray(value) && value.every(isWorld);
}

function validEarlyBird(value: unknown): boolean {
  const booleans = ["enabled", "pause_intake_before_season"];
  const numbers = ["window_days", "preview_lead_minutes", "live_minutes"];
  // 赛季前场次的两项默认值由后端各自省略。
  if (hasField(value, "pre_season_session")) {
    booleans.push("pre_season_session");
  }
  if (hasField(value, "pre_season_days_before")) {
    numbers.push("pre_season_days_before");
  }
  return (
    validScalars(value, booleans, ["timezone", "season_start_time", "open_time"], numbers, [
      "worlds",
      "season_starts",
      "session_days",
      "qualities",
    ]) &&
    validWorldList(fieldValue(value, "worlds")) &&
    validStringArray(fieldValue(value, "season_starts")) &&
    isSafeU64Array(fieldValue(value, "session_days")) &&
    validStringArray(fieldValue(value, "qualities"))
  );
}

function validForum(value: unknown): boolean {
  return validBlock(value, "forum");
}

function validAlerts(value: unknown): boolean {
  if (!validBlock(value, "alerts")) {
    return false;
  }
  const worldId = fieldValue(value, "world_id");
  return isWorld(worldId);
}

function validWorker(value: unknown): boolean {
  return (
    validBlock(value, "worker") &&
    requiredField(value, "delivery", (block) => validBlock(block, "worker.delivery")) &&
    requiredField(value, "fulfillment", (block) => validBlock(block, "worker.fulfillment")) &&
    requiredField(value, "recovery", (block) => validBlock(block, "worker.recovery"))
  );
}

function isWeekday(value: unknown): boolean {
  return (
    value === "Monday" ||
    value === "Tuesday" ||
    value === "Wednesday" ||
    value === "Thursday" ||
    value === "Friday" ||
    value === "Saturday" ||
    value === "Sunday"
  );
}

function isSafeU64Array(value: unknown): boolean {
  return Array.isArray(value) && value.every((item) => safeU64(item) !== null);
}

/** Rust `Option::is_some_and`：键必须出现且通过谓词。 */
function requiredField(value: unknown, key: string, predicate: (value: unknown) => boolean) {
  return hasField(value, key) && predicate(fieldValue(value, key));
}
