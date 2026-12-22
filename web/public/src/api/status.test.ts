// Public readiness 读取：就绪与否、HTTP 未就绪、网络失败、取消与解码失败各自映射为稳定结果，
// 不泄露后端正文；解码失败只上报分类，不影响“不可用”的判定。

import { expect, test } from "bun:test";
import { stubFetch } from "@auction/web-shared/testing/cleanup-fixture";
import { envelopeText } from "@auction/web-shared/testing/envelope-fixture";

import { fetchPublicReadiness } from "./status";

const ready = (value: boolean) => envelopeText({ ready: value }, "ok", "ok");

test("就绪响应为 true，HTTP 未就绪或数据未就绪都是 false", async () => {
  stubFetch(() => new Response(ready(true), { status: 200 }));
  expect(await fetchPublicReadiness(new AbortController().signal)).toEqual({
    ok: true,
    value: true,
  });

  stubFetch(() => new Response(ready(false), { status: 200 }));
  expect(await fetchPublicReadiness(new AbortController().signal)).toEqual({
    ok: true,
    value: false,
  });

  // HTTP 状态非成功时，即使正文声称就绪也不算就绪。
  stubFetch(() => new Response(ready(true), { status: 503 }));
  expect(await fetchPublicReadiness(new AbortController().signal)).toEqual({
    ok: true,
    value: false,
  });
});

test("正文不是 JSON 或形状不符是 invalid_response", async () => {
  stubFetch(() => new Response("not json", { status: 200 }));
  expect(await fetchPublicReadiness(new AbortController().signal)).toEqual({
    ok: false,
    error: "invalid_response",
  });

  stubFetch(() => new Response(envelopeText({}, "ok", "ok"), { status: 200 }));
  expect(await fetchPublicReadiness(new AbortController().signal)).toEqual({
    ok: false,
    error: "invalid_response",
  });
});

test("传输失败与调用方取消都映射为失败", async () => {
  stubFetch(() => {
    throw new TypeError("network down");
  });
  const failed = await fetchPublicReadiness(new AbortController().signal);
  expect(failed.ok).toBe(false);

  const controller = new AbortController();
  stubFetch(() => {
    controller.abort();
    return new Response(ready(true), { status: 200 });
  });
  const aborted = await fetchPublicReadiness(controller.signal);
  expect(aborted.ok).toBe(false);
});
