// 出站通知模板客户端：读取全部模板，逐个保存正文或恢复内置默认正文。

import {
  ADMIN_MAIL_TEMPLATE_LIST_FIELD_POLICY,
  ADMIN_MAIL_TEMPLATE_UPDATE_FIELD_POLICY,
  type AdminMailTemplateDto,
  AdminMailTemplateListResponseSchema,
  type AdminMailTemplateUpdateRequest,
  AdminMailTemplateUpdateResponseSchema,
} from "@auction/contracts/dto/admin/mail-templates";
import { apiResponseSchema } from "@auction/contracts/dto/response";
import { isResponseOk } from "@auction/web-shared/net/transport";
import { err, ok, type Result } from "@auction/web-shared/result";
import { rustTrim, utf8ByteLength } from "@auction/web-shared/text";

import { parseRustUuid, rustUuidIsNil } from "./credentials/decode";
import {
  type AdminWriteFailure,
  type AdminWriteNotSent,
  decodeAdminReceipt,
  invalidRequestError,
  invalidResponseError,
  responseError,
  writeNotSent,
  writeOutcomeUnknown,
} from "./failure";
import type { AdminSessionHost } from "./session";
import {
  type PreparedJsonCommand,
  prepareJsonCommand,
  sendGet,
  sendPreparedJsonWrite,
} from "./transport";

/** 单个模板正文的字节上限，与服务端一致。 */
const MAX_TEMPLATE_BODY_BYTES = 64 * 1024;
const MAX_WATCH_BODY_BYTES = 16 * 1024;
// 镜像 auction-http 的 server/surfaces.rs 中 PUT /api/v1/admin/mail-templates/{template_key}。
const MAX_TEMPLATE_REQUEST_BYTES = 96 * 1024;
const NIL_UUID = "00000000-0000-0000-0000-000000000000";

/** 读取全部模板，并核对非空、逐项自洽与模板键唯一。 */
export async function fetchMailTemplates(
  host: AdminSessionHost,
  signal: AbortSignal,
): Promise<Result<readonly AdminMailTemplateDto[], string>> {
  const response = await sendGet(host, "/api/v1/admin/mail-templates", signal);
  if (!response.ok) {
    return err(response.error);
  }
  const received = response.value;
  if (!isResponseOk(received.status)) {
    return err(await responseError(received, signal, host));
  }
  const payload = decodeAdminReceipt(
    received,
    apiResponseSchema(AdminMailTemplateListResponseSchema),
    ADMIN_MAIL_TEMPLATE_LIST_FIELD_POLICY,
  );
  if (!payload.ok) {
    return err(payload.error);
  }
  const templates = payload.value.data.templates;
  const seenKeys = new Set<string>();
  for (const template of templates) {
    if (!validTemplateEntry(template) || seenKeys.has(template.key)) {
      return err(invalidResponseError("mail templates"));
    }
    seenKeys.add(template.key);
  }
  if (templates.length === 0) {
    return err(invalidResponseError("mail templates"));
  }
  return ok(templates);
}

/** 响应里的一项是否自洽：键是 snake_case，版本与“是否自定义”对得上，必需占位符都在允许集合里。 */
function validTemplateEntry(template: AdminMailTemplateDto): boolean {
  return (
    validTemplateKey(template.key) &&
    Number.isSafeInteger(template.revision) &&
    template.revision >= 0 &&
    template.body !== "" &&
    template.default_body !== "" &&
    utf8ByteLength(template.body) <= MAX_TEMPLATE_BODY_BYTES &&
    utf8ByteLength(template.default_body) <= MAX_TEMPLATE_BODY_BYTES &&
    (template.revision > 0 || !template.customized) &&
    // 与 Rust `valid_template_entry` 一致：`usable` 是服务端判定，浏览器不重算同一规则，
    // 否则草稿检查与服务端实现一旦漂移就会把合法载荷判成 `invalid_response`。
    (template.customized || (template.usable && template.body === template.default_body)) &&
    template.revision > 0 === (template.updated_by !== null) &&
    template.revision > 0 === (template.updated_at !== null) &&
    template.required_placeholders.every((name) => template.allowed_placeholders.includes(name))
  );
}

function validTemplateKey(key: string): boolean {
  return utf8ByteLength(key) <= 64 && /^[a-z][a-z0-9_]*$/u.test(key);
}

/**
 * 一次保存或恢复默认的尝试。结果未知时必须整份原样重试：命令 ID、期望版本与正文都在首次
 * 提交时确定。
 */
export interface MailTemplateAttempt {
  readonly commandId: string;
  readonly key: string;
  readonly expectedRevision: number;
  /** 新正文；`null` 表示恢复内置默认正文。 */
  readonly body: string | null;
}

/** 已冻结的模板尝试与首次执行时生成的正文。 */
export interface PreparedMailTemplateAttempt {
  readonly attempt: MailTemplateAttempt;
  readonly body: PreparedJsonCommand;
}

function encodeTemplateRequest(
  commandId: string,
  expectedRevision: number,
  body: string | null,
): Result<PreparedJsonCommand, AdminWriteNotSent> {
  const command: AdminMailTemplateUpdateRequest = {
    command_id: commandId,
    expected_revision: expectedRevision,
    body,
  };
  const prepared = prepareJsonCommand(command);
  if (!prepared.ok) {
    return err(prepared.error);
  }
  if (utf8ByteLength(prepared.value.body) > MAX_TEMPLATE_REQUEST_BYTES) {
    return err(writeNotSent("body_too_large"));
  }
  return ok(prepared.value);
}

/**
 * 冻结保存或恢复默认的输入；执行体第一次运行时才结合 command ID 生成并缓存正文。
 * 完整写请求的 96 KiB 上限在正文生成后立即检查，同一失败也随正文一起缓存。
 */
export function prepareMailTemplateAttemptOnce(
  attempt: MailTemplateAttempt,
): (commandId: string) => Result<PreparedMailTemplateAttempt, AdminWriteNotSent> {
  const frozen = Object.freeze({
    commandId: attempt.commandId,
    key: attempt.key,
    expectedRevision: attempt.expectedRevision,
    body: attempt.body,
  });
  // 预检与首次发送共用同一个编码器；结果（包括超限失败）随命令 ID 缓存，重试不再重新编码。
  let cached: Result<PreparedJsonCommand, AdminWriteNotSent> | null = null;
  const wrap = (
    prepared: Result<PreparedJsonCommand, AdminWriteNotSent>,
  ): Result<PreparedMailTemplateAttempt, AdminWriteNotSent> =>
    prepared.ok ? ok(Object.freeze({ attempt: frozen, body: prepared.value })) : prepared;
  return (commandId) => {
    const canonicalCommandId = parseRustUuid(frozen.commandId);
    if (
      canonicalCommandId === null ||
      rustUuidIsNil(canonicalCommandId) ||
      canonicalCommandId !== commandId ||
      !Number.isSafeInteger(frozen.expectedRevision) ||
      frozen.expectedRevision < 0 ||
      !validTemplateKey(frozen.key) ||
      frozen.body === ""
    ) {
      return err(writeNotSent("invalid_request"));
    }
    // 上一阶段已拒绝 `parseRustUuid(frozen.commandId) !== commandId`，缓存只能绑定同一个 ID。
    if (cached !== null) {
      return wrap(cached);
    }
    cached = encodeTemplateRequest(commandId, frozen.expectedRevision, frozen.body);
    return wrap(cached);
  };
}

/** 提交保存或恢复默认；只接受与命令一致的已接受结果。 */
export async function submitMailTemplate(
  host: AdminSessionHost,
  prepared: PreparedMailTemplateAttempt,
  signal: AbortSignal,
): Promise<Result<AdminMailTemplateDto, AdminWriteFailure>> {
  const attempt = prepared.attempt;
  if (!validTemplateKey(attempt.key)) {
    return err(writeNotSent(invalidRequestError(attempt.key)));
  }
  const response = await sendPreparedJsonWrite(
    host,
    {
      url: `/api/v1/admin/mail-templates/${attempt.key}`,
      method: "PUT",
      endpoint: "mail-template",
    },
    prepared.body,
    signal,
  );
  if (!response.ok) {
    return err(response.error);
  }
  const payload = decodeAdminReceipt(
    response.value,
    apiResponseSchema(AdminMailTemplateUpdateResponseSchema),
    ADMIN_MAIL_TEMPLATE_UPDATE_FIELD_POLICY,
  );
  if (!payload.ok) {
    return err(writeOutcomeUnknown(payload.error));
  }
  const accepted = payload.value.data.template;
  // 重放返回的是原结果，版本恰好是期望版本加一；正文与“是否自定义”必须与命令一致。
  const nextRevision =
    attempt.expectedRevision < Number.MAX_SAFE_INTEGER &&
    Number.isSafeInteger(attempt.expectedRevision + 1)
      ? attempt.expectedRevision + 1
      : null;
  if (
    !validTemplateEntry(accepted) ||
    accepted.key !== attempt.key ||
    accepted.revision !== nextRevision ||
    accepted.customized !== (attempt.body !== null) ||
    (attempt.body !== null && accepted.body !== attempt.body) ||
    (attempt.body === null && accepted.body !== accepted.default_body)
  ) {
    return err(writeOutcomeUnknown(invalidResponseError("mail template update")));
  }
  return ok(accepted);
}

/** 草稿正文不能保存的原因；只做浏览器里的即时提示，服务端仍按同一规则完整校验。 */
export type MailTemplateBodyProblem =
  /** 正文为空、首尾有空白、过长或含控制字符。 */
  | "format"
  /** 花括号没有成对出现。 */
  | "unclosed"
  /** 使用了该模板不允许的占位符。 */
  | "unknown_placeholder"
  /** 缺少必需占位符。 */
  | "missing_placeholder"
  /** 装备拒收原因缺失。 */
  | "missing_rejection_reason"
  /** 私信缺少与发送证明绑定的固定句。 */
  | "missing_notification_identity"
  /** 被超提醒超过冻结投递正文的字节上限。 */
  | "watch_body_too_long"
  /** 完整编码后的写请求超出路由的请求体上限。 */
  | "request_too_large";

/** 私信发送证明绑定的固定句，与服务端逐字一致。 */
export const NOTIFICATION_IDENTITY = "Notification: {notification_id}.";

/** 按正文格式、占位符及模板专属要求检查草稿；旧的不可用正文也可读取并修正。 */
export function mailTemplateBodyProblem(
  template: AdminMailTemplateDto,
  body: string,
): MailTemplateBodyProblem | null {
  const bodyBytes = utf8ByteLength(body);
  if (
    body === "" ||
    body !== rustTrim(body) ||
    bodyBytes > MAX_TEMPLATE_BODY_BYTES ||
    hasForbiddenControlCharacter(body)
  ) {
    return "format";
  }
  const allowedSet = new Set(template.allowed_placeholders);
  const seenSet = new Set<string>();
  let cursor = 0;
  while (true) {
    const start = body.indexOf("{", cursor);
    if (start < 0) {
      break;
    }
    const closeBefore = body.indexOf("}", cursor);
    if (closeBefore >= 0 && closeBefore < start) {
      return "unclosed";
    }
    const end = body.indexOf("}", start + 1);
    if (end < 0) {
      return "unclosed";
    }
    const placeholder = body.slice(start + 1, end);
    if (!allowedSet.has(placeholder)) {
      return "unknown_placeholder";
    }
    seenSet.add(placeholder);
    cursor = end + 1;
  }
  if (body.indexOf("}", cursor) >= 0) {
    return "unclosed";
  }
  if (template.required_placeholders.some((name) => !seenSet.has(name))) {
    return "missing_placeholder";
  }
  let problem: MailTemplateBodyProblem | null = null;
  if (
    template.key === "auction_equipment_rejected" &&
    !seenSet.has("reason_code") &&
    !seenSet.has("reason_text")
  ) {
    problem = "missing_rejection_reason";
  } else if (template.key === "lot_watch_pm" && !body.includes(NOTIFICATION_IDENTITY)) {
    problem = "missing_notification_identity";
  } else if (
    (template.key === "lot_watch" || template.key === "lot_watch_pm") &&
    bodyBytes > MAX_WATCH_BODY_BYTES
  ) {
    problem = "watch_body_too_long";
  }
  if (problem !== null) {
    return problem;
  }
  // 最坏情形每个 UTF-8 字节按 6 字节 JSON 转义也不可能超 96 KiB 时跳过每次按键的 JSON 序列化。
  if (
    Number.isSafeInteger(template.revision) &&
    template.revision >= 0 &&
    bodyBytes * 6 + 128 <= MAX_TEMPLATE_REQUEST_BYTES
  ) {
    return null;
  }
  // UUID 的规范文本固定为 36 字节。确认前用等长值预检，HTTP 发送复用同一个编码器。
  const encoded = encodeTemplateRequest(NIL_UUID, template.revision, body);
  if (encoded.ok) {
    return null;
  }
  return encoded.error.code === "body_too_large" ? "request_too_large" : "format";
}

function hasForbiddenControlCharacter(value: string): boolean {
  for (let index = 0; index < value.length; index += 1) {
    const code = value.charCodeAt(index);
    if (
      (code <= 0x1f && code !== 0x09 && code !== 0x0a && code !== 0x0d) ||
      (code >= 0x7f && code <= 0x9f)
    ) {
      return true;
    }
  }
  return false;
}
