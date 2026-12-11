// 寄售传输核心的幂等与会话回归：未发送、已派发后失败、断流状态、会话守卫回调的口径逐项固定。

import { expect, test } from "bun:test";
import { stubFetch } from "@auction/web-shared/testing/cleanup-fixture";
import * as v from "valibot";

import { requestConsignment } from "./consignment-transport";

const USER = "0198f2a0-7b1c-7d3e-8f4a-5b6c7d8e9f01";
const SCHEMA = v.strictObject({ n: v.number() });
const CODES = new Set(["session_changed", "unauthenticated", "rate_limited"]);

const json = (body: unknown, status: number): Response =>
  new Response(JSON.stringify(body), { status, headers: { "content-type": "application/json" } });
const failureShell = (code: string, status: number): Response =>
  json({ code, message: "拒绝", data: null, request_id: "r" }, status);
/** 响应头已到而正文读取失败：断流。 */
const stalled = (status: number): Response =>
  ({
    status,
    statusText: "",
    headers: new Headers(),
    arrayBuffer: () => Promise.reject(new Error("断流")),
  }) as unknown as Response;

function call(overrides: Partial<Parameters<typeof requestConsignment<{ n: number }>>[0]> = {}) {
  const signal = overrides.signal ?? new AbortController().signal;
  return requestConsignment({
    userId: USER,
    url: "/api/v2/consignment/x",
    request: { method: "POST", body: { a: 1 } },
    statuses: [200],
    schema: SCHEMA,
    integerPaths: [],
    errorCodes: CODES,
    ...overrides,
    signal,
  });
}

// 不变量 1：只有构建前失败才是 command_not_sent；派发之后的任何失败都保持结果不确定。
test("transport reports not sent only before dispatch", async () => {
  let fetched = 0;
  stubFetch(() => {
    fetched += 1;
    return json({ code: "ok", message: "", data: { n: 1 } }, 200);
  });
  const aborted = new AbortController();
  aborted.abort();
  const cyclic: Record<string, unknown> = {};
  cyclic.self = cyclic;
  const cases = [
    ["构造期取消", { signal: aborted.signal }],
    ["序列化抛异常", { request: { method: "POST", body: cyclic } as const }],
  ] as const;
  for (const [label, overrides] of cases) {
    expect([label, await call(overrides)]).toEqual([
      label,
      { ok: false, error: { status: 0, code: "command_not_sent" } },
    ]);
  }
  expect(fetched).toBe(0);
});

// 不变量 1、6：断流时 status 的保留与归零由端点显式选择，页面按 0 判“结果未知”。
test("transport keeps or zeroes the stalled status by option", async () => {
  stubFetch(() => stalled(503));
  expect(await call()).toEqual({ ok: false, error: { status: 503, code: "network_error" } });
  expect(await call({ zeroStalledStatus: true })).toEqual({
    ok: false,
    error: { status: 0, code: "network_error" },
  });
  stubFetch(() => Promise.reject(new TypeError("断网")));
  expect(await call()).toEqual({ ok: false, error: { status: 0, code: "network_error" } });
});

// 不变量 1、7：只有完整守卫外壳才触发会话守卫回调，且恰好一次；成功与未知码不触发。
test("transport fires the session guard callback only for complete guard shells", async () => {
  const cases = [
    ["会话变更", () => failureShell("session_changed", 409), 1, "session_changed"],
    ["未认证", () => failureShell("unauthenticated", 401), 1, "unauthenticated"],
    ["限流", () => failureShell("rate_limited", 429), 0, "rate_limited"],
    ["未知码", () => failureShell("boom", 409), 0, "unknown_error"],
    [
      "缺请求号的外壳",
      () => json({ code: "session_changed", message: "", data: null }, 409),
      0,
      "invalid_response",
    ],
  ] as const;
  for (const [label, reply, fired, code] of cases) {
    stubFetch(reply);
    let calls = 0;
    const result = await call({
      request: { method: "POST", body: {}, onSessionGuardRejected: () => (calls += 1) },
    });
    expect([label, calls, !result.ok && result.error.code]).toEqual([label, fired, code]);
  }
});

// 不变量 6：成功外壳必须带与状态对应的 code，并保留实际状态；多余字段与错位 code 失败关闭。
test("transport decodes the success shell strictly per status", async () => {
  const ok = (code: string, status: number, extra = {}) =>
    json({ code, message: "", data: { n: 1 }, ...extra }, status);
  const cases = [
    [200, ok("ok", 200), { ok: true, value: { status: 200, value: { n: 1 } } }],
    [202, ok("accepted", 202), { ok: true, value: { status: 202, value: { n: 1 } } }],
    [200, ok("created", 200), { ok: false, error: { status: 200, code: "invalid_response" } }],
    [
      200,
      ok("ok", 200, { extra: 1 }),
      { ok: false, error: { status: 200, code: "invalid_response" } },
    ],
    [200, ok("ok", 201), { ok: false, error: { status: 201, code: "invalid_response" } }],
  ] as const;
  for (const [index, [, reply, expected]] of cases.entries()) {
    stubFetch(() => reply.clone());
    expect([index, await call({ statuses: [200, 202] })]).toEqual([index, expected]);
  }
});

// 不变量 6：带身份的 GET 收到 401 直接失败关闭为 unauthenticated，不进入响应外壳解码；
// 同一 401 在无身份（userId 为 null）的读取上仍走外壳解码。
test("transport maps an identity-bound GET 401 to unauthenticated without decoding", async () => {
  stubFetch(() => new Response("not a shell", { status: 401 }));
  expect(await call({ request: { method: "GET" } })).toEqual({
    ok: false,
    error: { status: 401, code: "unauthenticated" },
  });
  stubFetch(() => failureShell("unauthenticated", 401));
  const anonymous = await call({ userId: null, request: { method: "GET" } });
  expect(!anonymous.ok && anonymous.error.code).toBe("unauthenticated");
});
