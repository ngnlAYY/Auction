// 审计地址与表单的九项筛选状态。
// 草稿只在提交时写入 URL；无效历史值保留原样，直到操作员明确更正。

import type { QueryPair } from "@auction/web-shared/net/query";
import { err, ok, type Result, unreachable } from "@auction/web-shared/result";

import {
  type AdminAuditFilter,
  adminAuditFilterAbsoluteTime,
  adminAuditFilterDefault,
  adminAuditFilterNormalizeText,
} from "../../api/audit";
import { parseStrictRfc3339 } from "../../api/session-time";
import { datetimeLocalValue } from "../../api/validation";
import {
  type FilterValue,
  filterValueAppendPairs,
  filterValueFromText,
  filterValueRestore,
  filterValueText,
  normalizeFilterInput,
  normalizeFilterText,
} from "../realtime/filter-field";

/** 审计筛选字段；顺序与 Rust 的 `AuditField::ALL` 一致。 */
export type AuditField =
  | "actor"
  | "entity"
  | "action"
  | "request_id"
  | "actor_type"
  | "source"
  | "result"
  | "from"
  | "to";

/** 审计表单与地址栏共用的字段顺序。 */
const AUDIT_FIELDS = [
  "actor",
  "entity",
  "action",
  "request_id",
  "actor_type",
  "source",
  "result",
  "from",
  "to",
] as const satisfies readonly AuditField[];

/** 始终展示的四个主字段；其余字段进入高级筛选。 */
export const AUDIT_PRIMARY_FIELDS = ["actor", "entity", "action", "request_id"] as const;

export const AUDIT_ADVANCED_FIELDS = [
  "actor_type",
  "source",
  "result",
  "from",
  "to",
] as const satisfies readonly AuditField[];

/** 审计地址与表单的筛选状态，只有每个字段都有效时才构造 API 筛选。 */
export interface AuditFilterState {
  readonly values: Readonly<Record<AuditField, FilterValue>>;
}

/** 闭集字段的允许值；自由文本字段返回 `null`。 */
export function auditFieldChoices(field: AuditField): readonly string[] | null {
  switch (field) {
    case "actor_type":
      return ["public_user", "admin", "worker", "system"];
    case "source":
      return ["public", "admin", "cli", "worker", "system"];
    case "result":
      return ["success", "rejected", "failure"];
    case "actor":
    case "entity":
    case "action":
    case "request_id":
    case "from":
    case "to":
      return null;
    default:
      return unreachable(field);
  }
}

export function auditFieldNames(field: AuditField): readonly [string, string] {
  switch (field) {
    case "actor":
      return ["actor", "audit-actor"];
    case "entity":
      return ["entity", "audit-entity"];
    case "action":
      return ["action", "audit-action"];
    case "request_id":
      return ["request_id", "audit-request-id"];
    case "actor_type":
      return ["actor_type", "audit-actor-type"];
    case "source":
      return ["source", "audit-source"];
    case "result":
      return ["result", "audit-result"];
    case "from":
      return ["from", "audit-from"];
    case "to":
      return ["to", "audit-to"];
    default:
      return unreachable(field);
  }
}

/** 按字段规则裁剪并校验；返回 `null` 表示该值不能用于请求。 */
export function auditFieldNormalize(field: AuditField, value: string): string | null {
  switch (field) {
    case "actor":
      return normalizeFilterText(value, 256);
    case "entity":
      return normalizeFilterText(value, 385);
    case "action":
    case "request_id":
      return normalizeFilterText(value, 128);
    case "from":
    case "to": {
      const normalized = normalizeFilterInput(value);
      return normalized === null ? null : adminAuditFilterAbsoluteTime(normalized);
    }
    case "actor_type":
    case "source":
    case "result": {
      const normalized = normalizeFilterInput(value);
      if (normalized === null) {
        return null;
      }
      return normalized === "" || auditFieldChoices(field)?.includes(normalized) === true
        ? normalized
        : null;
    }
    default:
      return unreachable(field);
  }
}

/** 字段在 API 筛选里的属性名。 */
const FILTER_KEYS: Readonly<Record<AuditField, keyof AdminAuditFilter>> = {
  actor: "actor",
  entity: "entity",
  action: "action",
  request_id: "requestId",
  actor_type: "actorType",
  source: "source",
  result: "result",
  from: "occurredFrom",
  to: "occurredTo",
};

/** 按字段逐项取值生成状态。 */
function stateFrom(value: (field: AuditField) => FilterValue): AuditFilterState {
  return {
    values: {
      actor: value("actor"),
      entity: value("entity"),
      action: value("action"),
      request_id: value("request_id"),
      actor_type: value("actor_type"),
      source: value("source"),
      result: value("result"),
      from: value("from"),
      to: value("to"),
    },
  };
}

/** 默认的九项空筛选。 */
export function auditFilterStateDefault(): AuditFilterState {
  return stateFrom(() => filterValueFromText(""));
}

/** 提交后的 API 筛选转换为地址状态；先按 Rust 的 `From` 实现去掉文本首尾空白。 */
export function auditFilterStateFromFilter(filter: AdminAuditFilter): AuditFilterState {
  const normalized: AdminAuditFilter = { ...filter };
  adminAuditFilterNormalizeText(normalized);
  return stateFrom((field) => filterValueFromText(normalized[FILTER_KEYS[field]]));
}

/** 从地址栏恢复九项筛选；重复键或非法值保留为不可请求的 `invalid`。 */
export function auditFilterStateRestore(pairs: readonly QueryPair[]): AuditFilterState {
  return stateFrom((field) => restoreField(pairs, field));
}

/** 写回地址栏时按九字段顺序追加；非法原值一个都不丢弃。 */
export function auditFilterStateAppendPairs(
  state: AuditFilterState,
  pairs: [string, string][],
): void {
  for (const field of AUDIT_FIELDS) {
    filterValueAppendPairs(state.values[field], pairs, auditFieldNames(field)[0]);
  }
}

/** 只有九项全部有效时才构造 API 筛选；返回按字段顺序遇到的第一个无效项。 */
export function auditFilterStatePrepare(
  state: AuditFilterState,
): Result<AdminAuditFilter, AuditField> {
  const filter = adminAuditFilterDefault();
  for (const field of AUDIT_FIELDS) {
    const prepared = prepareField(state, field);
    if (!prepared.ok) {
      return prepared;
    }
    filter[FILTER_KEYS[field]] = prepared.value;
  }
  return ok(filter);
}

/** 读取请求使用的 API 筛选；任一字段无效时返回 `null`。 */
export function auditFilterStateRequest(state: AuditFilterState): AdminAuditFilter | null {
  const prepared = auditFilterStatePrepare(state);
  return prepared.ok ? prepared.value : null;
}

/** 替换单个字段，其余字段保持原引用。 */
export function auditFilterStateWithValue(
  state: AuditFilterState,
  field: AuditField,
  value: FilterValue,
): AuditFilterState {
  return { values: { ...state.values, [field]: value } };
}

/** 与 Rust 的 `PartialEq` 对应；非法字段比较每个原始值。 */
export function auditFilterStateEquals(left: AuditFilterState, right: AuditFilterState): boolean {
  return AUDIT_FIELDS.every((field) => filterValueEquals(left.values[field], right.values[field]));
}

/** 本地文本只作为输入框显示值；未编辑的时间边界仍按链接里的精确时刻提交。 */
export function auditTimeInput(value: string): string {
  if (parseStrictRfc3339(value) !== null) {
    return datetimeLocalValue(value) ?? "";
  }
  return value;
}

function restoreField(pairs: readonly QueryPair[], field: AuditField): FilterValue {
  const key = auditFieldNames(field)[0];
  return filterValueRestore(pairs, key, (value) => auditFieldNormalize(field, value));
}

function prepareField(state: AuditFilterState, field: AuditField): Result<string, AuditField> {
  const text = filterValueText(state.values[field]);
  if (text === null) {
    return err(field);
  }
  const normalized = auditFieldNormalize(field, text);
  return normalized === null ? err(field) : ok(normalized);
}

function filterValueEquals(left: FilterValue, right: FilterValue): boolean {
  if (left.kind !== right.kind) {
    return false;
  }
  if (left.kind === "text" && right.kind === "text") {
    return left.value === right.value;
  }
  if (left.kind === "invalid" && right.kind === "invalid") {
    return (
      left.values.length === right.values.length &&
      left.values.every((value, index) => value === right.values[index])
    );
  }
  return false;
}
