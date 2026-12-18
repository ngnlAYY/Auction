// Admin 用户反馈 HTTP 客户端：分页读取与处置命令。
// 处置命令携带稳定 `command_id`；结果未知时只能以同一 ID 与同一冻结正文原样重试，
// 一条反馈只能处置一次，没有撤销。浏览器只展示服务端的安全投影，不推断处置状态。

import {
  ADMIN_FEEDBACK_RESPONSE_FIELD_POLICY,
  type AdminFeedbackDispositionRequest,
  AdminFeedbackDispositionResponseSchema,
  type AdminFeedbackDispositionResultResponse,
  type AdminFeedbackEntryResponse,
  type AdminFeedbackListResponse,
  AdminFeedbackListResponseSchema,
} from "@auction/contracts/dto/admin/feedback";
import { apiResponseSchema } from "@auction/contracts/dto/response";
import { decode } from "@auction/contracts/wire";
import { isResponseOk } from "@auction/web-shared/net/transport";
import { type JsonFieldPolicy, parseJson } from "@auction/web-shared/net/wire";
import { err, ok, type Result } from "@auction/web-shared/result";

import { parseRustUuid, rustUuidIsNil } from "./credentials/decode";
import {
  type AdminWriteFailure,
  type AdminWriteNotSent,
  decodeAdminReceipt,
  invalidResponseError,
  responseFailure,
  writeNotSent,
  writeOutcomeUnknown,
} from "./failure";
import { validate as validatePagination, validPageEcho } from "./pagination";
import type { AdminSessionHost } from "./session";
import {
  type PreparedJsonCommand,
  prepareJsonCommandOnce,
  sendGet,
  sendPreparedJsonWrite,
} from "./transport";
import { validAdminTime, validCount, validSafeText } from "./validation";

/** 反馈条目的 wire 投影别名，与 Rust 的 `AdminFeedbackEntry` 对应。 */
export type AdminFeedbackEntry = AdminFeedbackEntryResponse;

/** 反馈列表的 wire 投影别名。 */
export type AdminFeedbackPage = AdminFeedbackListResponse;

/** 处置回执别名。 */
export type AdminFeedbackDispositionResult = AdminFeedbackDispositionResultResponse;

/** 反馈状态筛选的线上闭集。 */
export type AdminFeedbackStatus = "open" | "handled" | "all";

/** 处置结果的线上闭集：已处理或不采纳。 */
export type AdminFeedbackDispositionKind = "resolved" | "declined";

/** 冻结后的处置提交；页面提交时生成一次，首次发送与未决重试共用同一份。 */
export interface AdminFeedbackDispositionSubmission {
  readonly feedbackId: string;
  readonly disposition: AdminFeedbackDispositionKind;
  readonly note: string;
  readonly prepare: (commandId: string) => Result<PreparedJsonCommand, AdminWriteNotSent>;
}

/** 内部备注的服务端字节上限。 */
export const MAX_FEEDBACK_NOTE_BYTES = 1_024;

const FEEDBACK_STATUSES: readonly AdminFeedbackStatus[] = ["open", "handled", "all"];
const FEEDBACK_CATEGORIES: ReadonlySet<string> = new Set(["problem", "suggestion"]);
const FEEDBACK_DISPOSITIONS: ReadonlySet<string> = new Set(["resolved", "declined"]);

// 反馈投影只有计数与分页整数；整份文档都可用整数词法收口。
const ADMIN_FEEDBACK_LIST_FIELD_POLICY: JsonFieldPolicy = {
  uniqueKeys: "all",
  numbers: "integers",
};

/** 备注发送前的失败关闭校验：空串合法，非空时单行、无首尾空白、无控制字符、UTF-8 不超过上限。 */
export function validFeedbackNote(note: string): boolean {
  return note === "" || validSafeText(note, MAX_FEEDBACK_NOTE_BYTES);
}

/** 读取一页反馈；`status` 为 open/handled/all，按提交时间从新到旧。 */
export async function fetchAdminFeedback(
  host: AdminSessionHost,
  status: string,
  page: number,
  pageSize: number,
  signal: AbortSignal,
): Promise<Result<AdminFeedbackPage, string>> {
  const pagination = validatePagination(page, pageSize, 100, 100_000);
  if (!pagination.ok) {
    return err(pagination.error);
  }
  const filter = FEEDBACK_STATUSES.find((candidate) => candidate === status);
  if (filter === undefined) {
    return err("invalid_request");
  }
  const response = await sendGet(
    host,
    `/api/v1/admin/feedback?status=${filter}&page=${page}&page_size=${pageSize}`,
    signal,
  );
  if (!response.ok) {
    return err(response.error);
  }
  if (!isResponseOk(response.value.status)) {
    return err((await responseFailure(response.value, signal, host)).code);
  }
  return decodeFeedbackPage(response.value.text(), filter, page, pageSize);
}

function decodeFeedbackPage(
  body: string,
  status: AdminFeedbackStatus,
  page: number,
  pageSize: number,
): Result<AdminFeedbackPage, string> {
  const parsed = parseJson(body, ADMIN_FEEDBACK_LIST_FIELD_POLICY);
  if (!parsed.ok) {
    return err(invalidResponseError(parsed.error));
  }
  const decoded = decode(apiResponseSchema(AdminFeedbackListResponseSchema), parsed.value);
  if (!decoded.ok) {
    return err(invalidResponseError(decoded));
  }
  const data = decoded.value.data;
  if (!validFeedbackPage(status, page, pageSize, data)) {
    return err(invalidResponseError("feedback page"));
  }
  return ok(data);
}

/**
 * 反馈分页的失败关闭校验。`total` 是所选筛选下的条数：open 取 `open_total`，handled 取
 * `handled_total`，all 取两者之和；条目也必须落在所选筛选内，已处置的反馈不能混进未处置视图。
 */
function validFeedbackPage(
  status: AdminFeedbackStatus,
  page: number,
  pageSize: number,
  data: AdminFeedbackPage,
): boolean {
  if (!validCount(data.open_total) || !validCount(data.handled_total)) {
    return false;
  }
  let expectedTotal: number;
  switch (status) {
    case "open":
      expectedTotal = data.open_total;
      break;
    case "handled":
      expectedTotal = data.handled_total;
      break;
    case "all":
      expectedTotal = data.open_total + data.handled_total;
      break;
    default:
      return false;
  }
  return (
    Number.isSafeInteger(expectedTotal) &&
    expectedTotal === data.total &&
    validPageEcho(page, pageSize, data.page, data.page_size, data.total, data.entries.length) &&
    data.entries.every(
      (entry) =>
        validFeedbackEntry(entry) &&
        (status === "all" || (status === "open") === (entry.disposition === null)),
    )
  );
}

/** 单条反馈的失败关闭谓词：闭集取值、提交者字段互相一致、时间可解析。 */
function validFeedbackEntry(entry: AdminFeedbackEntry): boolean {
  const submitterOk =
    entry.submitter_kind === "user"
      ? entry.user_id !== null &&
        parseRustUuid(entry.user_id) !== null &&
        entry.username !== null &&
        entry.guest_name === null
      : entry.submitter_kind === "anonymous" && entry.user_id === null && entry.username === null;
  const disposition = entry.disposition;
  return (
    parseRustUuid(entry.id) !== null &&
    FEEDBACK_CATEGORIES.has(entry.category) &&
    entry.body !== "" &&
    submitterOk &&
    validAdminTime(entry.created_at) &&
    (disposition === null ||
      (FEEDBACK_DISPOSITIONS.has(disposition.disposition) &&
        disposition.actor_id !== "" &&
        validAdminTime(disposition.handled_at)))
  );
}

/**
 * 冻结处置提交：备注越界在发送前失败关闭，返回确定的“未发送”而不是交给服务端裁剪。
 * 正文在第一次运行时结合 `command_id` 生成并缓存，重试只能发送同一份文本。
 */
export function prepareAdminFeedbackDisposition(
  feedbackId: string,
  disposition: AdminFeedbackDispositionKind,
  note: string,
): AdminFeedbackDispositionSubmission {
  const prepare: AdminFeedbackDispositionSubmission["prepare"] = validFeedbackNote(note)
    ? prepareJsonCommandOnce(
        (commandId): AdminFeedbackDispositionRequest => ({
          command_id: commandId,
          disposition,
          note,
        }),
      )
    : () => err(writeNotSent("invalid_feedback"));
  return Object.freeze({ feedbackId, disposition, note, prepare });
}

/** 提交处置；成功回执必须回显同一反馈与同一处置结果。 */
export async function submitAdminFeedbackDisposition(
  host: AdminSessionHost,
  commandId: string,
  submission: AdminFeedbackDispositionSubmission,
  signal: AbortSignal,
): Promise<Result<AdminFeedbackDispositionResult, AdminWriteFailure>> {
  const canonicalFeedbackId = parseRustUuid(submission.feedbackId);
  const canonicalCommandId = parseRustUuid(commandId);
  if (
    canonicalFeedbackId === null ||
    canonicalCommandId === null ||
    rustUuidIsNil(canonicalCommandId)
  ) {
    return err(writeNotSent("invalid_request"));
  }
  const prepared = submission.prepare(canonicalCommandId);
  if (!prepared.ok) {
    return err(prepared.error);
  }
  const response = await sendPreparedJsonWrite(
    host,
    {
      url: `/api/v1/admin/feedback/${canonicalFeedbackId}/disposition`,
      method: "POST",
      endpoint: "general",
    },
    prepared.value,
    signal,
  );
  if (!response.ok) {
    return err(response.error);
  }
  const decoded = decodeAdminReceipt(
    response.value,
    apiResponseSchema(AdminFeedbackDispositionResponseSchema),
    ADMIN_FEEDBACK_RESPONSE_FIELD_POLICY,
  );
  if (!decoded.ok) {
    return err(writeOutcomeUnknown(decoded.error));
  }
  const result = decoded.value.data.feedback;
  if (
    parseRustUuid(result.id) !== canonicalFeedbackId ||
    result.disposition !== submission.disposition ||
    !validAdminTime(result.handled_at)
  ) {
    return err(writeOutcomeUnknown(invalidResponseError("feedback disposition")));
  }
  return ok(result);
}
