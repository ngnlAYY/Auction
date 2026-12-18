// 反馈传输：样本解码、确定受理与拒绝、结果未知时原样重放同一请求体。

import { expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import type { PublicSubmitFeedbackRequest } from "@auction/contracts/dto/public/feedback";
import { installFakeWindow } from "@auction/web-shared/router/test-window";
import { stubFetch } from "@auction/web-shared/testing/cleanup-fixture";

const { fetchFeedbackPolicy, submitFeedback } = await import("./feedback");

const FIXTURES = new URL(
  "../../../../crates/auction-contracts/tests/fixtures/public/",
  import.meta.url,
);
const USER_ID = "0190f2b4-1c2d-4e5f-8a6b-7c8d9e0f4001";

function fixtureText(name: string): string {
  return readFileSync(new URL(`${name}.json`, FIXTURES), "utf8");
}

function command(): PublicSubmitFeedbackRequest {
  return JSON.parse(fixtureText("feedback-request")) as PublicSubmitFeedbackRequest;
}

test("fetch_feedback_policy_decodes_fixtures：受理说明样本解码，5xx 与坏正文失败", async () => {
  installFakeWindow("/feedback");
  stubFetch(async () => new Response(fixtureText("feedback-policy-anonymous"), { status: 200 }));
  const open = await fetchFeedbackPolicy(new AbortController().signal);
  expect(open.ok && open.value.anonymous_enabled).toBe(true);
  stubFetch(async () => new Response(fixtureText("feedback-policy"), { status: 200 }));
  const closed = await fetchFeedbackPolicy(new AbortController().signal);
  expect(closed.ok && closed.value.anonymous_enabled).toBe(false);
  stubFetch(async () => new Response("{}", { status: 503 }));
  expect((await fetchFeedbackPolicy(new AbortController().signal)).ok).toBe(false);
});

test("submit_feedback_accepts_created_receipt：201 created 回执是确定受理", async () => {
  installFakeWindow("/feedback");
  stubFetch(async () => new Response(fixtureText("feedback-receipt"), { status: 201 }));
  const result = await submitFeedback(USER_ID, command(), new AbortController().signal);
  expect(result.ok && result.value.feedback_id).toBe("0190f2b4-1c2d-4e5f-8a6b-7c8d9e0f2001");
  // 200 ok 不是受理凭证：不能证明命令被接受，按结果未知处理。
  stubFetch(async () => new Response(fixtureText("feedback-receipt"), { status: 200 }));
  const wrongStatus = await submitFeedback(USER_ID, command(), new AbortController().signal);
  expect(wrongStatus).toEqual({ ok: false, error: { kind: "unknown" } });
});

test("submit_feedback_separates_rejection_from_unknown：4xx 是确定拒绝，5xx 与断网是未知", async () => {
  installFakeWindow("/feedback");
  const rejected = JSON.stringify({
    code: "rate_limited",
    message: "x",
    data: null,
    request_id: "r",
  });
  stubFetch(async () => new Response(rejected, { status: 429, headers: { "Retry-After": "120" } }));
  expect(await submitFeedback(null, command(), new AbortController().signal)).toEqual({
    ok: false,
    error: { kind: "rejected", status: 429, code: "rate_limited", retryAfterSeconds: 120 },
  });
  stubFetch(async () => new Response("{}", { status: 503 }));
  expect(await submitFeedback(null, command(), new AbortController().signal)).toEqual({
    ok: false,
    error: { kind: "unknown" },
  });
  stubFetch(async () => {
    throw new TypeError("network down");
  });
  expect(await submitFeedback(null, command(), new AbortController().signal)).toEqual({
    ok: false,
    error: { kind: "unknown" },
  });
});

test("submit_feedback_replays_identical_request：重试发送完全相同的请求体与身份头", async () => {
  installFakeWindow("/feedback");
  const bodies: string[] = [];
  const headers: (string | null)[] = [];
  stubFetch(async (_input, init) => {
    bodies.push(String(init?.body));
    headers.push(new Headers(init?.headers).get("x-auction-expected-user-id"));
    return bodies.length === 1
      ? new Response("{}", { status: 503 })
      : new Response(fixtureText("feedback-receipt"), { status: 201 });
  });
  const frozen = command();
  const first = await submitFeedback(USER_ID, frozen, new AbortController().signal);
  const second = await submitFeedback(USER_ID, frozen, new AbortController().signal);
  expect(first.ok).toBe(false);
  expect(second.ok).toBe(true);
  expect(bodies[0]).toBe(bodies[1]);
  expect(headers).toEqual([USER_ID, USER_ID]);
  expect(JSON.parse(bodies[0] ?? "")).toEqual(frozen);
  // 访客请求不带身份头，且没有称呼时省略 guest_name。
  stubFetch(async (_input, init) => {
    headers.push(new Headers(init?.headers).get("x-auction-expected-user-id"));
    bodies.push(String(init?.body));
    return new Response(fixtureText("feedback-receipt"), { status: 201 });
  });
  await submitFeedback(null, frozen, new AbortController().signal);
  expect(headers.at(-1)).toBeNull();
  expect(bodies.at(-1)).not.toContain("guest_name");
});
