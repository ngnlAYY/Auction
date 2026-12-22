// 运行时开关客户端：读取全部开关；写入只开放外部访问暂停与寄售 MM 互动通知总开关。

import {
  type AdminConsignmentMmNotificationsRequest,
  AdminConsignmentMmNotificationsResponseSchema,
  type AdminExternalAccessPauseRequest,
  AdminExternalAccessPauseResponseSchema,
  type RuntimeSwitchIntentDto,
  type RuntimeSwitchListResponse,
  RuntimeSwitchListResponseSchema,
} from "@auction/contracts/dto/admin/runtime-switches";
import { apiResponseSchema } from "@auction/contracts/dto/response";
import { decode } from "@auction/contracts/wire";
import { timestamp } from "@auction/contracts/wire/timestamp";
import type { JsonFieldPolicy } from "@auction/web-shared/net/wire";
import { err, ok, type Result } from "@auction/web-shared/result";
import { rustTrim } from "@auction/web-shared/text";
import type * as v from "valibot";

import {
  type AdminWriteFailure,
  type AdminWriteNotSent,
  decodeAdminReceipt,
  getAdminReceipt,
  invalidResponseError,
  writeNotSent,
  writeOutcomeUnknown,
} from "./failure";
import type { AdminSessionHost } from "./session";
import {
  type PreparedJsonCommand,
  prepareJsonCommandOnce,
  sendPreparedJsonWrite,
} from "./transport";
import { parseRustUuid, rustUuidIsNil } from "./uuid";
import { validSafeText } from "./validation";

const KNOWN_SWITCHES: readonly string[] = [
  "readiness_audit_failure_mode",
  "readiness_cache_enabled",
  "metrics_sli_snapshot_enabled",
  "mooglemail_poll_isolation_enabled",
  "consignment_mm_notifications_enabled",
  "metrics_reject_forwarded_requests",
  "external_access_paused",
  "disposition_read_mode",
];

/** 两个数组里的具型修订号会参与命令围栏；其余自由值可能含浮点数。 */
const RUNTIME_SWITCH_LIST_FIELD_POLICY: JsonFieldPolicy = {
  uniqueKeys: "all",
  integerPaths: [
    ["data", "database_intent", null, "revision"],
    ["data", "admin_applied", null, "revision"],
  ],
};

/** 开关回执里的 `revision` 会决定下一次命令的期望版本。 */
const SWITCH_RECEIPT_FIELD_POLICY: JsonFieldPolicy = {
  uniqueKeys: "all",
  integerPaths: [["data", "accepted", "revision"]],
};

/** 读取全部运行时开关，并核对两个数组都是已知闭集且应用值都有数据库意图。 */
export async function fetchRuntimeSwitches(
  host: AdminSessionHost,
  signal: AbortSignal,
): Promise<Result<RuntimeSwitchListResponse, string>> {
  const payload = await getAdminReceipt(
    host,
    "/api/v1/admin/runtime-switches",
    apiResponseSchema(RuntimeSwitchListResponseSchema),
    RUNTIME_SWITCH_LIST_FIELD_POLICY,
    signal,
  );
  if (!payload.ok) {
    return err(payload.error);
  }
  const runtime = payload.value.data;
  const databaseNames = runtime.database_intent.map((item) => item.name);
  const appliedNames = runtime.admin_applied.map((item) => item.name);
  if (
    !closedSubset(databaseNames) ||
    !closedSubset(appliedNames) ||
    !appliedNames.every((name) => databaseNames.includes(name)) ||
    !databaseNames.includes("external_access_paused")
  ) {
    return err("invalid_response");
  }
  return ok(runtime);
}

function closedSubset(names: readonly string[]): boolean {
  return (
    names.every((name) => KNOWN_SWITCHES.includes(name)) &&
    names.every((name, index) => !names.slice(0, index).includes(name))
  );
}

/**
 * 一次暂停或恢复尝试。结果未知时必须整份原样重试：命令 ID、期望版本、绝对期限与原因
 * 都在首次提交时确定，不能按重试时刻重新计算。
 */
export interface ExternalAccessPauseAttempt {
  readonly commandId: string;
  readonly expectedRevision: number;
  readonly paused: boolean;
  readonly expiresAt: string | null;
  readonly reason: string;
}

/** 与服务端 RuntimeSwitchCommand 共用的 UTF-8 字节边界。 */
export const EXTERNAL_ACCESS_PAUSE_MAX_REASON_BYTES = 1024;

/** 校验将提交的单行原因。表单与发送前检查使用同一口径。 */
export function validExternalAccessPauseReason(value: string): boolean {
  return validSafeText(value, EXTERNAL_ACCESS_PAUSE_MAX_REASON_BYTES);
}

/** 服务端 `Timestamp` 序列化的整秒 UTC 文本：四位年份、无小数、`Z` 结尾。 */
const CANONICAL_EXPIRY_PATTERN = /^[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}Z$/u;

/**
 * 期限只接受规范整秒文本且必须是可表示的合法时刻。服务端按微秒入库、回执按同一序列化规则输出，
 * 这种文本往返后逐字节不变，回执因此可以直接按字符串比对；其他写法冻结时就失败关闭。
 */
function canonicalPauseExpiry(value: string): boolean {
  return CANONICAL_EXPIRY_PATTERN.test(value) && decode(timestamp, value).ok;
}

/** 一次开关命令冻结的输入与序列化正文。 */
export interface PreparedSwitchCommand<Attempt> {
  readonly attempt: Attempt;
  readonly body: PreparedJsonCommand;
}

/** 两个开关命令共有的冻结字段。 */
interface SwitchAttemptHead {
  readonly commandId: string;
  readonly expectedRevision: number;
  readonly reason: string;
}

/**
 * 首次执行时结合 command ID 生成并缓存正文；每次执行前按冻结输入复核命令身份、版本与原因。
 * `valid` 是调用方在冻结时给出的附加条件，不成立时一律不发送。
 */
function prepareSwitchOnce<Attempt extends SwitchAttemptHead>(
  frozen: Attempt,
  valid: boolean,
  build: (commandId: string) => unknown,
): (commandId: string) => Result<PreparedSwitchCommand<Attempt>, AdminWriteNotSent> {
  const prepare = prepareJsonCommandOnce(build);
  return (commandId) => {
    const canonicalCommandId = parseRustUuid(frozen.commandId);
    if (
      !valid ||
      canonicalCommandId === null ||
      rustUuidIsNil(canonicalCommandId) ||
      canonicalCommandId !== commandId ||
      !Number.isSafeInteger(frozen.expectedRevision) ||
      frozen.expectedRevision < 0 ||
      !validExternalAccessPauseReason(rustTrim(frozen.reason))
    ) {
      return err(writeNotSent("invalid_request"));
    }
    const prepared = prepare(commandId);
    if (!prepared.ok) {
      return err(prepared.error);
    }
    return ok(Object.freeze({ attempt: frozen, body: prepared.value }));
  };
}

/** 回执里必须与命令一致的字段；入口固定为 `admin`。 */
type ExpectedSwitchReceipt = Pick<
  RuntimeSwitchIntentDto,
  "name" | "operation" | "revision" | "expires_at" | "value" | "reason"
>;

/** 发送冻结正文；只接受与命令一致的已接受事实，错配保留未决命令供原样重试。 */
async function submitSwitch(
  host: AdminSessionHost,
  url: string,
  schema: v.GenericSchema<unknown, { readonly data: { accepted: RuntimeSwitchIntentDto } }>,
  body: PreparedJsonCommand,
  expected: ExpectedSwitchReceipt,
  label: string,
  signal: AbortSignal,
): Promise<Result<RuntimeSwitchIntentDto, AdminWriteFailure>> {
  const response = await sendPreparedJsonWrite(
    host,
    { url, method: "POST", endpoint: "general" },
    body,
    signal,
  );
  if (!response.ok) {
    return err(response.error);
  }
  const payload = decodeAdminReceipt(response.value, schema, SWITCH_RECEIPT_FIELD_POLICY);
  if (!payload.ok) {
    return err(writeOutcomeUnknown(payload.error));
  }
  const accepted = payload.value.data.accepted;
  if (
    accepted.name !== expected.name ||
    accepted.operation !== expected.operation ||
    accepted.revision !== expected.revision ||
    accepted.expires_at !== expected.expires_at ||
    accepted.value !== expected.value ||
    accepted.reason !== expected.reason ||
    accepted.entrypoint !== "admin"
  ) {
    return err(writeOutcomeUnknown(invalidResponseError(label)));
  }
  return ok(accepted);
}

/** 已冻结的暂停尝试与首次执行时生成的正文。 */
export type PreparedExternalAccessPause = PreparedSwitchCommand<ExternalAccessPauseAttempt>;

/**
 * 冻结暂停或恢复输入；执行体第一次运行时才结合 command ID 生成并缓存正文。
 * 原因在正文里使用 Rust `str::trim` 后的值，重试不再读取表单。
 */
export function prepareExternalAccessPauseOnce(
  attempt: ExternalAccessPauseAttempt,
): (commandId: string) => Result<PreparedExternalAccessPause, AdminWriteNotSent> {
  const validExpiresAt = attempt.expiresAt === null || canonicalPauseExpiry(attempt.expiresAt);
  const frozen = Object.freeze({
    commandId: attempt.commandId,
    expectedRevision: attempt.expectedRevision,
    paused: attempt.paused,
    expiresAt: attempt.expiresAt,
    reason: attempt.reason,
  });
  const valid = validExpiresAt && frozen.paused === (frozen.expiresAt !== null);
  return prepareSwitchOnce(frozen, valid, (commandId) => {
    const command: AdminExternalAccessPauseRequest = {
      command_id: commandId,
      expected_revision: frozen.expectedRevision,
      paused: frozen.paused,
      expires_at: frozen.expiresAt,
      reason: rustTrim(frozen.reason),
    };
    return command;
  });
}

/** 提交外部访问暂停或恢复；账本重放也沿用接受时的修订与期限（规范文本，按字符串比对）。 */
export async function submitExternalAccessPause(
  host: AdminSessionHost,
  prepared: PreparedExternalAccessPause,
  signal: AbortSignal,
): Promise<Result<RuntimeSwitchIntentDto, AdminWriteFailure>> {
  const attempt = prepared.attempt;
  return submitSwitch(
    host,
    "/api/v1/admin/runtime-switches/external-access-paused",
    apiResponseSchema(AdminExternalAccessPauseResponseSchema),
    prepared.body,
    {
      name: "external_access_paused",
      operation: attempt.paused ? "set" : "clear",
      revision: attempt.expectedRevision + 1,
      expires_at: attempt.expiresAt,
      value: attempt.paused ? true : null,
      reason: rustTrim(attempt.reason),
    },
    "external access pause",
    signal,
  );
}

/** 一次寄售 MM 互动通知总开关尝试；结果未知时整份原样重试。 */
export interface ConsignmentMmNotificationsAttempt {
  readonly commandId: string;
  readonly expectedRevision: number;
  readonly enabled: boolean;
  readonly reason: string;
}

/** 已冻结的寄售 MM 互动通知总开关命令与序列化正文。 */
export type PreparedConsignmentMmNotifications =
  PreparedSwitchCommand<ConsignmentMmNotificationsAttempt>;

/** 冻结寄售 MM 互动通知总开关输入；首次执行时结合 command ID 缓存正文。 */
export function prepareConsignmentMmNotificationsOnce(
  attempt: ConsignmentMmNotificationsAttempt,
): (commandId: string) => Result<PreparedConsignmentMmNotifications, AdminWriteNotSent> {
  const frozen = Object.freeze({
    commandId: attempt.commandId,
    expectedRevision: attempt.expectedRevision,
    enabled: attempt.enabled,
    reason: attempt.reason,
  });
  return prepareSwitchOnce(frozen, true, (commandId) => {
    const command: AdminConsignmentMmNotificationsRequest = {
      command_id: commandId,
      expected_revision: frozen.expectedRevision,
      enabled: frozen.enabled,
      reason: rustTrim(frozen.reason),
    };
    return command;
  });
}

/** 提交寄售 MM 互动通知总开关命令；只接受与命令一致的已接受事实。 */
export async function submitConsignmentMmNotifications(
  host: AdminSessionHost,
  prepared: PreparedConsignmentMmNotifications,
  signal: AbortSignal,
): Promise<Result<RuntimeSwitchIntentDto, AdminWriteFailure>> {
  const attempt = prepared.attempt;
  return submitSwitch(
    host,
    "/api/v1/admin/runtime-switches/consignment-mm-notifications",
    apiResponseSchema(AdminConsignmentMmNotificationsResponseSchema),
    prepared.body,
    {
      name: "consignment_mm_notifications_enabled",
      operation: "set",
      revision: attempt.expectedRevision + 1,
      expires_at: null,
      value: attempt.enabled,
      reason: rustTrim(attempt.reason),
    },
    "consignment mm notifications",
    signal,
  );
}
