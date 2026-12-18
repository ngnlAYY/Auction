// 核对用户反馈的 Admin 线上契约：列表解码、筛选一致性、处置命令冻结与回执核对。

import { expect, test } from "bun:test";
import {
  AdminFeedbackDispositionResponseSchema,
  AdminFeedbackListResponseSchema,
} from "@auction/contracts/dto/admin/feedback";
import { apiResponseSchema } from "@auction/contracts/dto/response";
import { decode } from "@auction/contracts/wire";
import { err } from "@auction/web-shared/result";

import {
  createAdminRequestHarness,
  parseJsonObject,
  type Reply,
  TEST_SESSION_BODY,
} from "./api-request-fixture";
import {
  fetchAdminFeedback,
  prepareAdminFeedbackDisposition,
  submitAdminFeedbackDisposition,
  validFeedbackNote,
} from "./feedback";
import type { AdminSessionHost } from "./session";
import { adminFixtureBody, adminFixtureText } from "./t11-contract-fixture.test";

const FEEDBACK_ID = "0190f2b4-1c2d-4e5f-8a6b-7c8d9e0f2001";
const COMMAND_ID = "0190f2b4-1c2d-4e5f-8a6b-7c8d9e0f3002";

async function exchange<T>(
  replies: readonly Reply[],
  run: (host: AdminSessionHost, signal: AbortSignal) => Promise<T>,
) {
  const harness = createAdminRequestHarness();
  harness.installBrowserRequest();
  const requests = harness.installFetch(replies);
  const { host } = harness.registerHost();
  const result = await run(host, new AbortController().signal);
  return { result, requests };
}

test("feedback_list_fixture_decodes_and_matches_the_requested_filter", async () => {
  const body = adminFixtureText("feedback-list");
  const wire = decode(
    apiResponseSchema(AdminFeedbackListResponseSchema),
    adminFixtureBody("feedback-list"),
  );
  expect(wire.ok).toBe(true);

  const { result, requests } = await exchange([{ body }], (host, signal) =>
    fetchAdminFeedback(host, "all", 1, 50, signal),
  );
  expect(requests).toEqual([
    { url: "/api/v1/admin/feedback?status=all&page=1&page_size=50", method: "GET", body: "" },
  ]);
  expect(result.ok).toBe(true);
  if (result.ok) {
    expect(result.value.entries[0]?.guest_name).toBe("Visitor");
    expect(result.value.entries[1]?.disposition?.note).toBe("0.1.15 已修复");
  }

  // 反例：同一份响应不能冒充“未处置”视图（总数与条目的处置状态都不符），也不能回显错误页码。
  const open = await exchange([{ body }], (host, signal) =>
    fetchAdminFeedback(host, "open", 1, 50, signal),
  );
  expect(open.result).toEqual(err("invalid_response"));
  const wrongPage = await exchange([{ body }], (host, signal) =>
    fetchAdminFeedback(host, "all", 2, 50, signal),
  );
  expect(wrongPage.result).toEqual(err("invalid_response"));
});

test("feedback_list_rejects_out_of_range_requests_before_sending", async () => {
  for (const [status, page, size] of [
    ["bogus", 1, 50],
    ["open", 0, 50],
    ["open", 1, 101],
  ] as const) {
    const { result, requests } = await exchange([], (host, signal) =>
      fetchAdminFeedback(host, status, page, size, signal),
    );
    expect(result.ok).toBe(false);
    expect(requests).toEqual([]);
  }
});

test("feedback_disposition_request_matches_the_shared_fixture_and_is_frozen_per_command", () => {
  const submission = prepareAdminFeedbackDisposition(FEEDBACK_ID, "resolved", "0.1.15 已修复");
  const prepared = submission.prepare(COMMAND_ID);
  expect(prepared.ok).toBe(true);
  if (!prepared.ok) throw new Error("预期正文已冻结");
  expect(parseJsonObject(prepared.value.body, "处置请求")).toEqual(
    adminFixtureBody("feedback-disposition-request"),
  );
  // 同一命令 ID 重试得到同一份冻结正文；换 ID 不能复用旧意图。
  expect(submission.prepare(COMMAND_ID)).toBe(prepared);
  expect(submission.prepare("0190f2b4-1c2d-4e5f-8a6b-7c8d9e0f3003").ok).toBe(false);
});

test("feedback_note_is_validated_before_sending", async () => {
  expect(validFeedbackNote("")).toBe(true);
  expect(validFeedbackNote("已核对")).toBe(true);
  expect(validFeedbackNote(" 首尾空白 ")).toBe(false);
  expect(validFeedbackNote("两行\n备注")).toBe(false);
  expect(validFeedbackNote("a".repeat(1_025))).toBe(false);

  const submission = prepareAdminFeedbackDisposition(FEEDBACK_ID, "declined", "两行\n备注");
  const { result, requests } = await exchange([], (host, signal) =>
    submitAdminFeedbackDisposition(host, COMMAND_ID, submission, signal),
  );
  expect(result).toMatchObject({
    ok: false,
    error: { kind: "not-sent", code: "invalid_feedback" },
  });
  expect(requests).toEqual([]);
});

test("feedback_disposition_receipt_must_echo_the_submitted_feedback_and_result", async () => {
  const body = adminFixtureText("feedback-disposition");
  expect(
    decode(
      apiResponseSchema(AdminFeedbackDispositionResponseSchema),
      adminFixtureBody("feedback-disposition"),
    ).ok,
  ).toBe(true);

  const submission = prepareAdminFeedbackDisposition(FEEDBACK_ID, "resolved", "0.1.15 已修复");
  const accepted = await exchange(
    [{ body: JSON.stringify(TEST_SESSION_BODY) }, { body }],
    (host, signal) => submitAdminFeedbackDisposition(host, COMMAND_ID, submission, signal),
  );
  expect(accepted.requests.map(({ method, url }) => ({ method, url }))).toEqual([
    { method: "GET", url: "/api/v1/admin/session?include=server_time" },
    { method: "POST", url: `/api/v1/admin/feedback/${FEEDBACK_ID}/disposition` },
  ]);
  expect(accepted.result.ok).toBe(true);

  // 反例：回执回显了另一种处置结果，按结果未知处理，只能原样重试。
  const mismatched = prepareAdminFeedbackDisposition(FEEDBACK_ID, "declined", "");
  const rejected = await exchange(
    [{ body: JSON.stringify(TEST_SESSION_BODY) }, { body }],
    (host, signal) => submitAdminFeedbackDisposition(host, COMMAND_ID, mismatched, signal),
  );
  expect(rejected.result).toMatchObject({ ok: false, error: { kind: "outcome-unknown" } });
});
