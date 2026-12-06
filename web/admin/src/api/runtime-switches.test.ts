// 运行时开关的原因边界与读取、暂停命令契约样本回归。

import { afterEach, expect, test } from "bun:test";
import {
  AdminExternalAccessPauseResponseSchema,
  RuntimeSwitchListResponseSchema,
} from "@auction/contracts/dto/admin/runtime-switches";
import { apiResponseSchema } from "@auction/contracts/dto/response";
import { decode } from "@auction/contracts/wire";
import { utf8ByteLength } from "@auction/web-shared/text";

import {
  createAdminRequestHarness,
  jsonObject,
  parseJsonObject,
  type RecordedRequest,
  removeAt,
  setAt,
  TEST_SESSION_BODY,
  valueAt,
} from "./api-request-fixture";
import {
  type ConsignmentMmNotificationsAttempt,
  type ExternalAccessPauseAttempt,
  fetchRuntimeSwitches,
  type PreparedConsignmentMmNotifications,
  type PreparedExternalAccessPause,
  prepareConsignmentMmNotificationsOnce,
  prepareExternalAccessPauseOnce,
  submitConsignmentMmNotifications,
  submitExternalAccessPause,
  validExternalAccessPauseReason,
} from "./runtime-switches";
import { adminFixtureText } from "./t11-contract-fixture.test";

const READ_URL = "/api/v1/admin/runtime-switches";
const COMMAND_URL = "/api/v1/admin/runtime-switches/external-access-paused";
const SESSION_URL = "/api/v1/admin/session?include=server_time";
const COMMAND_ID = "00000000-0000-4000-8000-000000000002";
const INVALID_RESPONSE = { ok: false, error: "invalid_response" } as const;

const requests = createAdminRequestHarness();
afterEach(() => {
  requests.cleanup();
});

function requestLines(recorded: readonly RecordedRequest[]): (readonly [string, string])[] {
  return recorded.map((request) => [request.method, request.url] as const);
}

async function readSwitches(body: string): Promise<{
  readonly result: Awaited<ReturnType<typeof fetchRuntimeSwitches>>;
  readonly requests: readonly RecordedRequest[];
}> {
  const registration = requests.registerHost();
  const recorded = requests.installFetch([{ body }]);
  const result = await fetchRuntimeSwitches(registration.host, new AbortController().signal);
  return { result, requests: [...recorded] };
}

async function submitWithResponse(
  prepared: PreparedExternalAccessPause,
  responseBody: string,
): Promise<{
  readonly result: Awaited<ReturnType<typeof submitExternalAccessPause>>;
  readonly requests: readonly RecordedRequest[];
}> {
  requests.installBrowserRequest();
  const registration = requests.registerHost();
  const recorded = requests.installFetch([
    { body: JSON.stringify(TEST_SESSION_BODY) },
    { body: responseBody },
  ]);
  const result = await submitExternalAccessPause(
    registration.host,
    prepared,
    new AbortController().signal,
  );
  return { result, requests: [...recorded] };
}

function prepare(attempt: ExternalAccessPauseAttempt): PreparedExternalAccessPause {
  const prepared = prepareExternalAccessPauseOnce(attempt)(COMMAND_ID);
  if (!prepared.ok) {
    throw new Error("暂停命令准备失败");
  }
  return prepared.value;
}

function databaseIntents(body: Record<string, unknown>): unknown[] {
  const entries = valueAt(body, "/data/database_intent");
  if (!Array.isArray(entries)) {
    throw new Error("样本缺少 database_intent 数组");
  }
  for (const entry of entries) {
    jsonObject(entry, "database_intent 条目");
  }
  return entries;
}

test("暂停原因使用服务端 UTF-8 字节上限", () => {
  const atLimit = `${"停".repeat(341)}x`;
  expect(utf8ByteLength(atLimit)).toBe(1024);
  expect(validExternalAccessPauseReason(atLimit)).toBe(true);
  expect(validExternalAccessPauseReason("x".repeat(1024))).toBe(true);
  expect(validExternalAccessPauseReason("停".repeat(342))).toBe(false);
  expect(validExternalAccessPauseReason("x".repeat(1025))).toBe(false);
});

test("暂停原因必须是非空、已归一化的单行文本", () => {
  expect(validExternalAccessPauseReason("暂停检查")).toBe(true);
  for (const value of ["", " ", " 前后有空白 ", "两\n行", "有\t控制字符"]) {
    expect(validExternalAccessPauseReason(value), JSON.stringify(value)).toBe(false);
  }
});

test("运行时开关读取与命令契约样本", async () => {
  const body = adminFixtureText("runtime-switches");
  const read = await readSwitches(body);
  expect(read.result.ok).toBe(true);
  if (!read.result.ok) {
    throw new Error("运行时开关样本应通过读取校验");
  }
  expect(requestLines(read.requests)).toEqual([["GET", READ_URL]]);
  const pause = read.result.value.database_intent.find(
    (item) => item.name === "external_access_paused",
  );
  expect(pause?.operation).toBe("set");
  expect(read.result.value.admin_last_success_age_seconds).toBeNull();

  const listSchema = apiResponseSchema(RuntimeSwitchListResponseSchema);
  const missingIntent = parseJsonObject(body, "runtime-switches.json");
  expect(decode(listSchema, missingIntent).ok).toBe(true);
  // 删键应当先被 DTO 拒绝，公开读取入口仍须实际发出 GET。
  expect(removeAt(missingIntent, "/data/database_intent")).toBeDefined();
  expect(decode(listSchema, missingIntent).ok).toBe(false);
  const missingIntentRead = await readSwitches(JSON.stringify(missingIntent));
  expect(missingIntentRead.result).toEqual(INVALID_RESPONSE);
  expect(requestLines(missingIntentRead.requests)).toEqual([["GET", READ_URL]]);

  const duplicated = parseJsonObject(adminFixtureText("runtime-switches"), "runtime-switches.json");
  const entries = databaseIntents(duplicated);
  expect(entries.length).toBeGreaterThan(0);
  const originalLength = entries.length;
  const first = entries[0];
  if (first === undefined) {
    throw new Error("样本缺少首条数据库意图");
  }
  entries.push(structuredClone(first));
  const duplicatedRead = await readSwitches(JSON.stringify(duplicated));
  expect(duplicatedRead.result).toEqual(INVALID_RESPONSE);
  expect(requestLines(duplicatedRead.requests)).toEqual([["GET", READ_URL]]);

  const missingPause = parseJsonObject(
    adminFixtureText("runtime-switches"),
    "runtime-switches.json",
  );
  const kept = databaseIntents(missingPause).filter(
    (entry) => jsonObject(entry, "database_intent 条目").name !== "external_access_paused",
  );
  expect(kept.length).toBe(originalLength - 1);
  setAt(missingPause, "/data/database_intent", kept);
  const missingPauseRead = await readSwitches(JSON.stringify(missingPause));
  expect(missingPauseRead.result).toEqual(INVALID_RESPONSE);
  expect(requestLines(missingPauseRead.requests)).toEqual([["GET", READ_URL]]);

  const prepared = prepare({
    commandId: COMMAND_ID,
    expectedRevision: 1,
    paused: false,
    expiresAt: null,
    reason: "resume regular polling",
  });
  const commandBody = adminFixtureText("runtime-switch-command");
  const accepted = await submitWithResponse(prepared, commandBody);
  expect(accepted.result.ok).toBe(true);
  if (!accepted.result.ok) {
    throw new Error("暂停命令样本应被接受");
  }
  expect(accepted.result.value.name).toBe("external_access_paused");
  expect(accepted.result.value.operation).toBe("clear");
  expect(accepted.result.value.revision).toBe(2);
  expect(requestLines(accepted.requests)).toEqual([
    ["GET", SESSION_URL],
    ["POST", COMMAND_URL],
  ]);

  const commandSchema = apiResponseSchema(AdminExternalAccessPauseResponseSchema);
  const missingRevision = parseJsonObject(commandBody, "runtime-switch-command.json");
  expect(decode(commandSchema, missingRevision).ok).toBe(true);
  expect(removeAt(missingRevision, "/data/accepted/revision")).toBe(2);
  expect(decode(commandSchema, missingRevision).ok).toBe(false);
  const missingReceipt = await submitWithResponse(prepared, JSON.stringify(missingRevision));
  expect(missingReceipt.result).toEqual<unknown>({
    ok: false,
    error: { kind: "outcome-unknown", code: "invalid_response", responseStatus: null },
  });
  expect(requestLines(missingReceipt.requests)).toEqual([
    ["GET", SESSION_URL],
    ["POST", COMMAND_URL],
  ]);

  const paused = prepare({
    commandId: COMMAND_ID,
    expectedRevision: 1,
    paused: true,
    expiresAt: "2026-11-20T00:00:00Z",
    reason: "manual account use",
  });
  const wrongDirection = await submitWithResponse(paused, commandBody);
  expect(wrongDirection.result).toEqual<unknown>({
    ok: false,
    error: { kind: "outcome-unknown", code: "invalid_response", responseStatus: null },
  });
  expect(requestLines(wrongDirection.requests)).toEqual([
    ["GET", SESSION_URL],
    ["POST", COMMAND_URL],
  ]);

  const invalid = parseJsonObject(
    adminFixtureText("runtime-switch-command"),
    "runtime-switch-command.json",
  );
  setAt(invalid, "/data/accepted/name", "metrics_sli_snapshot_enabled");
  const wrongName = await submitWithResponse(prepared, JSON.stringify(invalid));
  expect(wrongName.result).toEqual<unknown>({
    ok: false,
    error: { kind: "outcome-unknown", code: "invalid_response", responseStatus: null },
  });
  expect(requestLines(wrongName.requests)).toEqual([
    ["GET", SESSION_URL],
    ["POST", COMMAND_URL],
  ]);
});

test("暂停回执逐字段核对冻结意图", async () => {
  const prepared = prepare({
    commandId: COMMAND_ID,
    expectedRevision: 7,
    paused: true,
    expiresAt: "2026-11-20T06:00:00Z",
    reason: "演练",
  });
  const intent = {
    name: "external_access_paused",
    operation: "set",
    revision: 8,
    expires_at: "2026-11-20T06:00:00Z",
    value: true,
    reason: "演练",
    entrypoint: "admin",
    actor_id: "operator",
  };
  const submit = (accepted: Readonly<Record<string, unknown>>) =>
    submitWithResponse(prepared, JSON.stringify({ code: "ok", message: "", data: { accepted } }));
  const first = await submit(intent);
  expect(first.result).toMatchObject({ ok: true, value: { name: intent.name, revision: 8 } });
  const frozen = first.requests[1]?.body;
  expect(JSON.parse(frozen ?? "")).toEqual({
    command_id: COMMAND_ID,
    expected_revision: 7,
    paused: true,
    expires_at: "2026-11-20T06:00:00Z",
    reason: "演练",
  });
  for (const [field, value] of [
    ["name", "metrics_sli_snapshot_enabled"],
    ["operation", "clear"],
    ["revision", 9],
    ["expires_at", "2026-11-20T06:00:01Z"],
    // 同一时刻的非规范写法也不算回执相符：服务端只输出规范文本。
    ["expires_at", "2026-11-20T01:00:00-05:00"],
    ["value", false],
    ["reason", "另一原因"],
    ["entrypoint", "cli"],
  ] as const) {
    const invalid = await submit({ ...intent, [field]: value });
    expect(invalid.result, field).toEqual({
      ok: false,
      error: { kind: "outcome-unknown", code: "invalid_response", responseStatus: null },
    });
    expect(requestLines(invalid.requests)).toEqual([
      ["GET", SESSION_URL],
      ["POST", COMMAND_URL],
    ]);
    expect(invalid.requests[1]?.body).toBe(frozen);
  }
  const replay = await submit(intent);
  expect(replay.result).toEqual(first.result);
  expect(replay.requests[1]?.body).toBe(frozen);
});

test("暂停期限只冻结规范整秒文本，其他写法不发送", () => {
  const attempt = (expiresAt: string): ExternalAccessPauseAttempt => ({
    commandId: COMMAND_ID,
    expectedRevision: 7,
    paused: true,
    expiresAt,
    reason: "演练",
  });
  expect(prepareExternalAccessPauseOnce(attempt("2026-11-20T06:00:00Z"))(COMMAND_ID).ok).toBe(true);
  for (const expiresAt of [
    "2026-11-20T01:00:00-05:00",
    "2026-11-20T06:00:00.110Z",
    "2026-11-20t06:00:00z",
    "2026-11-20 06:00:00Z",
    "2026-02-30T06:00:00Z",
    "2026-11-20T24:00:00Z",
    "9999-12-31T00:00:00Z",
  ]) {
    expect(prepareExternalAccessPauseOnce(attempt(expiresAt))(COMMAND_ID), expiresAt).toEqual({
      ok: false,
      error: { kind: "not-sent", code: "invalid_request" },
    });
  }
});

test("恢复外部访问拒绝修订号不符的成功回执", async () => {
  const prepared = prepare({
    commandId: COMMAND_ID,
    expectedRevision: 1,
    paused: false,
    expiresAt: null,
    reason: "resume regular polling",
  });
  const body = parseJsonObject(
    adminFixtureText("runtime-switch-command"),
    "runtime-switch-command.json",
  );
  setAt(body, "/data/accepted/revision", 3);
  const receipt = await submitWithResponse(prepared, JSON.stringify(body));
  expect(receipt.result).toEqual({
    ok: false,
    error: { kind: "outcome-unknown", code: "invalid_response", responseStatus: null },
  });
  expect(requestLines(receipt.requests)).toEqual([
    ["GET", SESSION_URL],
    ["POST", COMMAND_URL],
  ]);
});

const MM_NOTIFY_URL = "/api/v1/admin/runtime-switches/consignment-mm-notifications";

test("寄售 MM 互动通知总开关支持开启、关闭并拒绝不匹配的回执", async () => {
  const attempt: ConsignmentMmNotificationsAttempt = {
    commandId: COMMAND_ID,
    expectedRevision: 0,
    enabled: true,
    reason: "  enable consignment mm notifications  ",
  };
  const prepared: PreparedConsignmentMmNotifications = (() => {
    const res = prepareConsignmentMmNotificationsOnce(attempt)(COMMAND_ID);
    if (!res.ok) throw new Error("准备寄售 MM 通知命令失败");
    return res.value;
  })();

  expect(prepareConsignmentMmNotificationsOnce({ ...attempt, reason: "\n" })(COMMAND_ID)).toEqual({
    ok: false,
    error: { kind: "not-sent", code: "invalid_request" },
  });

  requests.installBrowserRequest();
  const registration = requests.registerHost();
  const recorded = requests.installFetch([
    { body: JSON.stringify(TEST_SESSION_BODY) },
    {
      body: JSON.stringify({
        code: "ok",
        message: "",
        data: {
          accepted: {
            name: "consignment_mm_notifications_enabled",
            revision: 1,
            operation: "set",
            value: true,
            expires_at: null,
            actor_id: "admin",
            entrypoint: "admin",
            reason: "enable consignment mm notifications",
          },
        },
      }),
    },
  ]);
  const res = await submitConsignmentMmNotifications(
    registration.host,
    prepared,
    new AbortController().signal,
  );
  expect(res.ok).toBe(true);
  expect(requestLines(recorded)).toEqual([
    ["GET", SESSION_URL],
    ["POST", MM_NOTIFY_URL],
  ]);

  requests.cleanup();
  requests.installBrowserRequest();
  const mismatchReg = requests.registerHost();
  requests.installFetch([
    { body: JSON.stringify(TEST_SESSION_BODY) },
    {
      body: JSON.stringify({
        code: "ok",
        message: "",
        data: {
          accepted: {
            name: "consignment_mm_notifications_enabled",
            revision: 2,
            operation: "set",
            value: false,
            expires_at: null,
            actor_id: "admin",
            entrypoint: "admin",
            reason: "enable consignment mm notifications",
          },
        },
      }),
    },
  ]);
  const bad = await submitConsignmentMmNotifications(
    mismatchReg.host,
    prepared,
    new AbortController().signal,
  );
  expect(bad).toEqual({
    ok: false,
    error: { kind: "outcome-unknown", code: "invalid_response", responseStatus: null },
  });
});
