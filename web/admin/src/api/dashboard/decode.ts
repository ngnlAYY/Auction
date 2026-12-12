// Admin dashboard 分区外壳与整份快照的解码。
// 每个可空字段的显式出现由 `types` 中的严格 schema 负责；这里只保留分区外壳规则与
// `valid` 子模块的跨字段语义。整份响应的外壳（health、worker、分区键集）不符时整份失败关闭；
// 单个分区的形状或语义不符时只把该分区降级为 unknown（data 为空，显示“不可用”），其余分区照常显示。

import {
  AdminDashboardResponseSchema,
  type AdminDashboardSectionResponse,
} from "@auction/contracts/dto/admin/audit";
import { decode } from "@auction/contracts/wire";
import { err, ok, type Result } from "@auction/web-shared/result";
import type * as v from "valibot";

import { invalidResponseError } from "../failure";
import {
  AdminAlertingDataSchema,
  AdminCredentialDataSchema,
  type AdminDashboardSection,
  type AdminDashboardSnapshot,
  AdminDeliveryDataSchema,
  AdminExternalAccountsDataSchema,
  AdminFulfillmentDataSchema,
  AdminMailDataSchema,
  type AdminProcessSectionData,
  AdminProcessSectionDataSchema,
  AdminRealtimeDataSchema,
  AdminReconciliationDataSchema,
  AdminRecoveryDataSchema,
} from "./types";
import {
  validAlerting,
  validExternalAccounts,
  validFulfillment,
  validMail,
  validRealtime,
  validReconciliation,
} from "./valid";

/** 分区形状或语义不合法时的降级结果：没有数据，错误码固定为 `section_invalid`。 */
function invalidSection<T>(): AdminDashboardSection<T> {
  return { status: "unknown", observed_at: null, error_code: "section_invalid", data: null };
}

/** 解码一个分区，并按分区语义校验；任一不符只降级该分区，不影响整份快照。 */
function section<TSchema extends v.GenericSchema>(
  raw: AdminDashboardSectionResponse,
  schema: TSchema,
  observedAtRequired: boolean,
  semantic: (section: AdminDashboardSection<v.InferOutput<TSchema>>) => boolean,
): AdminDashboardSection<v.InferOutput<TSchema>> {
  const decoded = decodeSection(raw, schema, observedAtRequired);
  if (!decoded.ok || !semantic(decoded.value)) {
    return invalidSection();
  }
  return decoded.value;
}

function always(): boolean {
  return true;
}

/** 解码整份 dashboard 投影；整份外壳不符失败关闭，单个分区不符只降级该分区。 */
export function decodeDashboardResponse(value: unknown): Result<AdminDashboardSnapshot, string> {
  const decoded = decode(AdminDashboardResponseSchema, value);
  if (!decoded.ok) {
    return err(invalidResponseError(decoded));
  }
  const snapshot = decoded.value;
  return ok({
    health: snapshot.health,
    worker: snapshot.worker,
    process: section(snapshot.process, AdminProcessSectionDataSchema, false, validProcess),
    mail: section(
      snapshot.mail,
      AdminMailDataSchema,
      true,
      (s) => s.data === null || validMail(s.data),
    ),
    realtime: section(
      snapshot.realtime,
      AdminRealtimeDataSchema,
      true,
      (s) => s.data === null || validRealtime(s.data),
    ),
    credentials: section(snapshot.credentials, AdminCredentialDataSchema, true, always),
    external_accounts: section(
      snapshot.external_accounts,
      AdminExternalAccountsDataSchema,
      true,
      (s) => s.data === null || validExternalAccounts(s.data),
    ),
    delivery: section(snapshot.delivery, AdminDeliveryDataSchema, true, always),
    fulfillment: section(
      snapshot.fulfillment,
      AdminFulfillmentDataSchema,
      true,
      (s) => s.data === null || validFulfillment(s.data),
    ),
    recovery: section(snapshot.recovery, AdminRecoveryDataSchema, true, always),
    alerting: section(snapshot.alerting, AdminAlertingDataSchema, false, validAlerting),
    reconciliation: section(
      snapshot.reconciliation,
      AdminReconciliationDataSchema,
      true,
      (s) => s.data === null || validReconciliation(s.data),
    ),
  });
}

/** 心跳读取成功但没有存活进程时，后端返回降级分区，此时没有可报告的观测时刻。 */
function validProcess(section: AdminDashboardSection<AdminProcessSectionData>): boolean {
  return !(
    section.observed_at === null &&
    section.data !== null &&
    (section.status !== "degraded" || section.data.processes.length > 0)
  );
}

/**
 * 解码一个分区外壳。后端的合法组合：`unknown` 必带非空错误码，可带 data 与 observed_at
 * （报告陈旧时数据仍有参考价值）；`degraded` 可带错误码（如 `mailbox_scope_mismatch`）；
 * `ok`/`degraded` 必须有数据。
 */
function decodeSection<TSchema extends v.GenericSchema>(
  section: AdminDashboardSectionResponse,
  schema: TSchema,
  observedAtRequired: boolean,
): Result<AdminDashboardSection<v.InferOutput<TSchema>>, string> {
  let data: v.InferOutput<TSchema> | null = null;
  if (section.data !== null) {
    const decoded = decode(schema, section.data);
    if (!decoded.ok) {
      return err(invalidResponseError(decoded));
    }
    data = decoded.value;
  }
  const codePresent = section.error_code !== null && section.error_code !== "";
  let valid = false;
  switch (section.status) {
    case "unknown":
      valid = codePresent && (data !== null || section.observed_at === null);
      break;
    case "ok":
      valid =
        section.error_code === null &&
        data !== null &&
        (!observedAtRequired || section.observed_at !== null);
      break;
    case "degraded":
      valid =
        (section.error_code === null || codePresent) &&
        data !== null &&
        (!observedAtRequired || section.observed_at !== null);
      break;
    default:
      valid = false;
      break;
  }
  if (!valid) {
    return err(invalidResponseError("dashboard_section"));
  }
  return ok({
    status: section.status,
    observed_at: section.observed_at,
    error_code: section.error_code,
    data,
  });
}
