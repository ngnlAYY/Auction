// 寄售公开状态 GET 的 HTTP 契约、严格解码、结果分类和取消测试。

import { expect, test } from "bun:test";
import { installFakeWindow } from "@auction/web-shared/router/test-window";

import {
  failure,
  fakeFetch,
  response,
  STATUS_PATH,
  status,
} from "../surface/consignment/read-fixture.test";
import { clearConsignmentReadCacheForTests, fetchConsignmentStatus } from "./consignment-status";

test("公开状态读取匿名、启用目录缓存与 ETag 再验证且成功严格解码", async () => {
  clearConsignmentReadCacheForTests();
  const transport = fakeFetch(() => response(status(true)));
  try {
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
  } finally {
    transport.restore();
    clearConsignmentReadCacheForTests();
  }
});

test("公开状态携带强 ETag 时后续请求发 If-None-Match 并复用 304 结果", async () => {
  clearConsignmentReadCacheForTests();
  let calls = 0;
  const transport = fakeFetch((request) => {
    calls += 1;
    if (calls === 1) {
      return new Response(JSON.stringify({ code: "ok", message: "ok", data: status(true) }), {
        status: 200,
        headers: { "Content-Type": "application/json", ETag: '"status-v1"' },
      });
    }
    expect(new Headers(request.init?.headers).get("If-None-Match")).toBe('"status-v1"');
    return new Response(null, { status: 304, headers: { ETag: '"status-v1"' } });
  });
  try {
    expect(await fetchConsignmentStatus(new AbortController().signal)).toEqual({
      ok: true,
      value: status(true),
    });
    expect(await fetchConsignmentStatus(new AbortController().signal)).toEqual({
      ok: true,
      value: status(true),
    });
    expect(calls).toBe(2);
  } finally {
    transport.restore();
    clearConsignmentReadCacheForTests();
  }
});

test.each([
  [404, "consignment_disabled", "disabled"],
  [404, "listing_not_found", "not-found"],
  [400, "invalid_query", "invalid-query"],
  [503, "consignment_unavailable", "unavailable"],
  [404, "invalid_query", "invalid-response"],
  [400, "consignment_disabled", "invalid-response"],
  [500, "listing_not_found", "invalid-response"],
] as const)("HTTP %i 与 %s 组合分类为 %s", async (http, code, kind) => {
  const transport = fakeFetch(() => failure(http, code));
  try {
    expect(await fetchConsignmentStatus(new AbortController().signal)).toEqual({
      ok: false,
      error: { kind },
    });
  } finally {
    transport.restore();
  }
});

test("能力矛盾的状态被拒绝", async () => {
  const transport = fakeFetch(() => response({ ...status(false), registration_ready: true }));
  try {
    expect(await fetchConsignmentStatus(new AbortController().signal)).toEqual({
      ok: false,
      error: { kind: "invalid-response" },
    });
  } finally {
    transport.restore();
  }
});

test("HTTP 200 的状态缺少 enabled 时返回 invalid-response", async () => {
  const transport = fakeFetch(() => response({ ...status(true), enabled: undefined }));
  try {
    expect(await fetchConsignmentStatus(new AbortController().signal)).toEqual({
      ok: false,
      error: { kind: "invalid-response" },
    });
  } finally {
    transport.restore();
  }
});

test("HTTP 200 的 read-only 状态缺少 registration_ready 时返回 invalid-response", async () => {
  const transport = fakeFetch(() =>
    response({ ...status(true, false), registration_ready: undefined }),
  );
  try {
    expect(await fetchConsignmentStatus(new AbortController().signal)).toEqual({
      ok: false,
      error: { kind: "invalid-response" },
    });
  } finally {
    transport.restore();
  }
});

function rawSuccess(data: unknown): string {
  return JSON.stringify({ code: "ok", message: "ok", data });
}

const rawStatus = rawSuccess(status(true));

test.each([
  ["状态费率", fetchConsignmentStatus, rawStatus, '"fee_bps":500', '"fee_bps":5e2'],
  ["状态最低价", fetchConsignmentStatus, rawStatus, '"min_price":1', '"min_price":1.0'],
  ["状态最高价", fetchConsignmentStatus, rawStatus, '"max_price":1000000000', '"max_price":1e9'],
] as const)("%s只接受 JSON 整数词法", async (_, read, body, token, replacement) => {
  const altered = body.replace(token, replacement);
  expect(altered).not.toBe(body);
  const transport = fakeFetch(() => new Response(altered));
  try {
    expect(await read(new AbortController().signal)).toEqual({
      ok: false,
      error: { kind: "invalid-response" },
    });
  } finally {
    transport.restore();
  }
});

test.each([
  [200, rawStatus.replace('"message":"ok"', '"message":"Fake ~ ok"')],
  [404, '{"code":"consignment_disabled","message":"Fake ~ message","data":null,"request_id":null}'],
] as const)("HTTP %i 的非法 UTF-8 使整份响应无效", async (http, body) => {
  const bytes = new TextEncoder().encode(body).map((byte) => (byte === 0x7e ? 0xff : byte));
  const transport = fakeFetch(() => new Response(bytes, { status: http }));
  try {
    expect(await fetchConsignmentStatus(new AbortController().signal)).toEqual({
      ok: false,
      error: { kind: "invalid-response" },
    });
  } finally {
    transport.restore();
  }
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
    const transport = fakeFetch(() =>
      Response.json({ ...envelope, [missing]: undefined }, { status: 404 }),
    );
    try {
      expect(await fetchConsignmentStatus(new AbortController().signal)).toEqual({
        ok: false,
        error: { kind: "invalid-response" },
      });
    } finally {
      transport.restore();
    }
  },
);

test("取消传到 fetch，迟到的成功结果仍作为传输失败退出", async () => {
  const controller = new AbortController();
  const pending = Promise.withResolvers<Response>();
  const transport = fakeFetch(() => pending.promise);
  try {
    const read = fetchConsignmentStatus(controller.signal);
    expect(transport.requests[0]?.init?.signal?.aborted).toBe(false);
    controller.abort();
    expect(transport.requests[0]?.init?.signal?.aborted).toBe(true);
    pending.resolve(response(status(true)));
    expect(await read).toEqual({
      ok: false,
      error: { kind: "transport", error: { kind: "network", status: null } },
    });
  } finally {
    transport.restore();
  }
});

test("已收到 503 响应头时，正文传输失败仍归为服务不可用", async () => {
  const body = new ReadableStream({
    start(controller) {
      controller.error(new Error("fake body interruption"));
    },
  });
  const transport = fakeFetch(() => new Response(body, { status: 503 }));
  try {
    expect(await fetchConsignmentStatus(new AbortController().signal)).toEqual({
      ok: false,
      error: { kind: "unavailable" },
    });
  } finally {
    transport.restore();
  }
});

test("无效成功投影只上报通用解码分类", async () => {
  const browser = installFakeWindow("/consignment");
  const transport = fakeFetch(() => response({ ...status(true), private_note: "fake detail" }));
  try {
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
  } finally {
    transport.restore();
    browser.restore();
  }
});
