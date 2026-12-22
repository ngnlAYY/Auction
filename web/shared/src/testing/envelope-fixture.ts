// 行为测试共用的响应信封构造；字段与服务端 `{ code, message, data }` 一致，只在 bun test 里使用。

/** 成功或自定义代码的信封对象。 */
export function envelope(data: unknown, code = "ok", message = ""): object {
  return { code, message, data };
}

/** 信封的 JSON 原文，供按文本解码的入口使用。 */
export function envelopeText(data: unknown, code = "ok", message = ""): string {
  return JSON.stringify(envelope(data, code, message));
}

/** 默认 200 的成功响应；代码、消息与状态可覆盖。 */
export function okResponse(
  data: unknown,
  init: { status?: number; code?: string; message?: string } = {},
): Response {
  return Response.json(envelope(data, init.code, init.message), { status: init.status ?? 200 });
}

/** 带 `request_id` 的失败响应。 */
export function errorResponse(status: number, code: string, message = ""): Response {
  return Response.json({ code, message, data: null, request_id: null }, { status });
}
