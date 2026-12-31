// 寄售公开状态 GET 的 HTTP 契约、严格解码、结果分类和取消测试。

import { expect, test } from "bun:test";
import { ConsignmentStatusSchema } from "@auction/contracts/dto/public/consignment/status";
import { installFakeWindow } from "@auction/web-shared/router/test-window";
import { cleanupAfterTest } from "@auction/web-shared/testing/cleanup-fixture";
import { envelopeText } from "@auction/web-shared/testing/envelope-fixture";

import {
  failure,
  fakeFetch,
  response,
  STATUS_PATH,
  status,
} from "../surface/consignment/read-fixture";
import {
  CONSIGNMENT_ETAG_CACHE_LIMIT,
  clearConsignmentReadCacheForTests,
  fetchConsignmentStatus,
  readPublicConsignment,
} from "./consignment-status";

test("公开状态读取匿名、启用目录缓存与 ETag 再验证且成功严格解码", async () => {
  clearConsignmentReadCacheForTests();
  const transport = fakeFetch(() => response(status(true)));
  cleanupAfterTest(clearConsignmentReadCacheForTests);
  expect(await fetchConsignmentStatus(new AbortController().signal)).toEqual({
    ok: true,
    value: status(true),
  });
  expect(transport.requests.map(({ url }) => url.pathname + url.search)).toEqual([STATUS_PATH]);
  for (const { init } of transport.requests) {
    expect(init).toMatchObject({
      method: "GET",
      cache: "default",
      credentials: "omit",
      redirect: "error",
    });
    expect(new Headers(init?.headers).get("Accept")).toBe("application/json");
  }
});

test("公开状态携带强 ETag 时后续请求发 If-None-Match 并复用 304 结果", async () => {
  clearConsignmentReadCacheForTests();
  let calls = 0;
  fakeFetch((request) => {
    calls += 1;
    if (calls === 1) {
      return new Response(envelopeText(status(true), "ok", "ok"), {
        status: 200,
        headers: { "Content-Type": "application/json", ETag: '"status-v1"' },
      });
    }
    expect(new Headers(request.init?.headers).get("If-None-Match")).toBe('"status-v1"');
    return new Response(null, { status: 304, headers: { ETag: '"status-v1"' } });
  });
  cleanupAfterTest(clearConsignmentReadCacheForTests);
  expect(await fetchConsignmentStatus(new AbortController().signal)).toEqual({
    ok: true,
    value: status(true),
  });
  expect(await fetchConsignmentStatus(new AbortController().signal)).toEqual({
    ok: true,
    value: status(true),
  });
  expect(calls).toBe(2);
});

test.each([
  [404, "consignment_disabled", "disabled"],
  [404, "listing_not_found", "not-found"],
  [400, "invalid_query", "invalid-query"],
  [503, "consignment_unavailable", "unavailable"],
  [429, "rate_limited", "unavailable"],
  [429, "read_busy", "unavailable"],
  [404, "invalid_query", "invalid-response"],
  [400, "consignment_disabled", "invalid-response"],
  [500, "listing_not_found", "invalid-response"],
] as const)("HTTP %i 与 %s 组合分类为 %s", async (http, code, kind) => {
  fakeFetch(() => failure(http, code));
  expect(await fetchConsignmentStatus(new AbortController().signal)).toEqual({
    ok: false,
    error: { kind },
  });
});

test("ETag 缓存超过上限时淘汰最早写入的条目", async () => {
  clearConsignmentReadCacheForTests();
  const transport = fakeFetch(
    () =>
      new Response(envelopeText(status(true), "ok", "ok"), {
        status: 200,
        headers: { ETag: '"v1"' },
      }),
  );
  cleanupAfterTest(clearConsignmentReadCacheForTests);
  const read = (index: number) =>
    readPublicConsignment(
      `${STATUS_PATH}?case=${index}`,
      ConsignmentStatusSchema,
      new AbortController().signal,
    );
  for (let index = 0; index <= CONSIGNMENT_ETAG_CACHE_LIMIT; index += 1) await read(index);
  await read(CONSIGNMENT_ETAG_CACHE_LIMIT);
  await read(0);
  const [newest, oldest] = transport.requests.slice(-2);
  expect(new Headers(newest?.init?.headers).get("If-None-Match")).toBe('"v1"');
  expect(new Headers(oldest?.init?.headers).get("If-None-Match")).toBeNull();
});

test.each([
  ["能力矛盾", { ...status(false), registration_ready: true }],
  ["缺少 enabled", { ...status(true), enabled: undefined }],
  [
    "read-only 且缺少 registration_ready",
    { ...status(true, false), registration_ready: undefined },
  ],
])("HTTP 200 的状态%s时返回 invalid-response", async (_label, body) => {
  fakeFetch(() => response(body));
  expect(await fetchConsignmentStatus(new AbortController().signal)).toEqual({
    ok: false,
    error: { kind: "invalid-response" },
  });
});

function rawSuccess(data: unknown): string {
  return envelopeText(data, "ok", "ok");
}

const rawStatus = rawSuccess(status(true));

test.each([
  ["状态费率", fetchConsignmentStatus, rawStatus, '"fee_bps":500', '"fee_bps":5e2'],
  ["状态最低价", fetchConsignmentStatus, rawStatus, '"min_price":1', '"min_price":1.0'],
  ["状态最高价", fetchConsignmentStatus, rawStatus, '"max_price":1000000000', '"max_price":1e9'],
] as const)("%s只接受 JSON 整数词法", async (_, read, body, token, replacement) => {
  const altered = body.replace(token, replacement);
  expect(altered).not.toBe(body);
  fakeFetch(() => new Response(altered));
  expect(await read(new AbortController().signal)).toEqual({
    ok: false,
    error: { kind: "invalid-response" },
  });
});

test.each([
  [200, rawStatus.replace('"message":"ok"', '"message":"Fake ~ ok"')],
  [404, '{"code":"consignment_disabled","message":"Fake ~ message","data":null,"request_id":null}'],
] as const)("HTTP %i 的非法 UTF-8 使整份响应无效", async (http, body) => {
  const bytes = new TextEncoder().encode(body).map((byte) => (byte === 0x7e ? 0xff : byte));
  fakeFetch(() => new Response(bytes, { status: http }));
  expect(await fetchConsignmentStatus(new AbortController().signal)).toEqual({
    ok: false,
    error: { kind: "invalid-response" },
  });
});

test.each(["code", "message", "data", "request_id"] as const)(
  "404 错误外壳缺少 %s 时拒绝确定结果",
  async (missing) => {
    const envelope = {
      code: "consignment_disabled",
      message: "fake server message",
      data: null,
      request_id: "fake-request-id",
    };
    fakeFetch(() => Response.json({ ...envelope, [missing]: undefined }, { status: 404 }));
    expect(await fetchConsignmentStatus(new AbortController().signal)).toEqual({
      ok: false,
      error: { kind: "invalid-response" },
    });
  },
);

test("取消传到 fetch，迟到的成功结果仍作为传输失败退出", async () => {
  const controller = new AbortController();
  const pending = Promise.withResolvers<Response>();
  const transport = fakeFetch(() => pending.promise);
  const read = fetchConsignmentStatus(controller.signal);
  expect(transport.requests[0]?.init?.signal?.aborted).toBe(false);
  controller.abort();
  expect(transport.requests[0]?.init?.signal?.aborted).toBe(true);
  pending.resolve(response(status(true)));
  expect(await read).toEqual({
    ok: false,
    error: { kind: "transport", error: { kind: "network", status: null } },
  });
});

test("已收到 503 响应头时，正文传输失败仍归为服务不可用", async () => {
  const body = new ReadableStream({
    start(controller) {
      controller.error(new Error("fake body interruption"));
    },
  });
  fakeFetch(() => new Response(body, { status: 503 }));
  expect(await fetchConsignmentStatus(new AbortController().signal)).toEqual({
    ok: false,
    error: { kind: "unavailable" },
  });
});

test("无效成功投影只上报通用解码分类", async () => {
  installFakeWindow("/consignment");
  const transport = fakeFetch(() => response({ ...status(true), private_note: "fake detail" }));
  expect(await fetchConsignmentStatus(new AbortController().signal)).toEqual({
    ok: false,
    error: { kind: "invalid-response" },
  });
  expect(transport.requests).toHaveLength(2);
  const notice = transport.requests[1];
  expect(notice?.init?.method).toBe("POST");
  expect(notice?.init?.body).toBeUndefined();
  expect(Object.fromEntries(notice?.url.searchParams ?? [])).toEqual({
    class: "dto_decode",
    build: "test-build",
  });
});
