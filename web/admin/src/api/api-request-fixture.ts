// Admin 接口测试的内存请求、认证宿主及契约样本读写入口。

import type { AdminJsonValue } from "@auction/contracts/dto/admin/rules";
import { parseJson } from "@auction/web-shared/net/wire";
import { err } from "@auction/web-shared/result";
import { cleanupAfterTest } from "@auction/web-shared/testing/cleanup-fixture";
import { cleanupScope, preserveProperty } from "../test-scope-fixture";

import {
  type AdminApiFailure,
  type AdminWriteEndpoint,
  type AdminWriteFailure,
  observedResponseStatus,
  readResponseFailure,
} from "./failure";
import {
  type AdminSession,
  type AdminSessionHostCapabilities,
  type AdminSessionHostRegistration,
  registerAdminSessionHost,
} from "./session";
import { prepareJsonCommand, sendPreparedJsonWrite } from "./transport";

const BROWSER_BASE = "https://auction.test";
const CSRF_TOKEN = "csrf-token";

/** 写命令发出前的会话复核 GET 地址。 */
export const SESSION_PATH = "/api/v1/admin/session?include=server_time";

/** 测试会话与 CSRF 代际；写命令的会话复核会读取这两项。 */
export const TEST_SESSION: AdminSession = Object.freeze({
  actor: "admin",
  csrfToken: CSRF_TOKEN,
  csrf_token: CSRF_TOKEN,
  expiresAt: 1n,
  absoluteExpiresAt: 2n,
  serverTime: 0n,
  receivedAtMillis: 0,
});

/** 会话 GET 的完整回执；写请求前的 CSRF 复核按它的 token 放行。 */
export const TEST_SESSION_BODY = Object.freeze({
  code: "ok",
  message: "",
  data: {
    authenticated: true,
    actor: TEST_SESSION.actor,
    csrf_token: CSRF_TOKEN,
    expires_at: "2026-11-19T01:00:00Z",
    absolute_expires_at: "2026-11-20T00:00:00Z",
    server_time: "2026-11-19T00:00:00Z",
  },
});

/** 一次 fetch 的内存回执；状态缺省为 200。 */
export interface Reply {
  readonly status?: number;
  readonly body: string;
}

/** 测试观察到的请求；正文只保留字符串形态（命令全部是 JSON 文本）。 */
export interface RecordedRequest {
  readonly url: string;
  readonly method: string;
  readonly body: string;
}

/** 只执行一次的还原函数，并登记为用例结束时的收尾；用例可提前手动调用。 */
export function restoreAfterTest(restore: () => void): () => void {
  let pending = true;
  const once = (): void => {
    if (pending) {
      pending = false;
      restore();
    }
  };
  cleanupAfterTest(once);
  return once;
}

/** 模拟浏览器按同源基址构造 Request；还原时保留原属性描述符，用例结束时自动还原。 */
export function installBrowserRequest(): () => void {
  const restore = preserveProperty(globalThis, "Request");
  const original = globalThis.Request;
  class BrowserRequest extends original {
    constructor(input: RequestInfo | URL, init?: RequestInit) {
      super(typeof input === "string" ? new URL(input, BROWSER_BASE) : input, init);
    }
  }
  globalThis.Request = BrowserRequest;
  return restoreAfterTest(restore);
}

/** 记录原始请求地址与正文，URL 规范化留给需要比较地址的用例。 */
export function recordRequest(input: RequestInfo | URL, init?: RequestInit): RecordedRequest {
  return {
    url: input instanceof Request ? input.url : String(input),
    method: init?.method ?? (input instanceof Request ? input.method : "GET"),
    body: typeof init?.body === "string" ? init.body : "",
  };
}

/** 测试处理器接收生产传输层提供的参数并返回内存应答。 */
export type FetchHandler = (...args: Parameters<typeof fetch>) => ReturnType<typeof fetch>;

/** 为内存处理器补上 Bun 的 fetch 接口；意外的预连接立即失败。 */
export function fixtureFetch(handler: FetchHandler): typeof fetch {
  return Object.assign((...args: Parameters<typeof fetch>) => handler(...args), {
    preconnect() {
      throw new Error("内存请求替身不允许预连接");
    },
  });
}

/** 在用例内安装内存请求，用例结束时（或提前手动调用返回值）按原属性描述符恢复。 */
export function installFixtureFetch(handler: FetchHandler): () => void {
  const restore = preserveProperty(globalThis, "fetch");
  globalThis.fetch = fixtureFetch(handler);
  return restoreAfterTest(restore);
}

/** 每个测试文件自己的替身生命周期；用例结束后由 afterEach 统一恢复。 */
export interface AdminRequestHarness {
  /** 让测试里的相对 URL 能构造出浏览器 Request；写请求与会话 GET 都经过它。 */
  installBrowserRequest(): void;
  /** 按顺序返回内存回执并记录实际请求；多余请求直接失败。 */
  installFetch(replies: readonly Reply[]): RecordedRequest[];
  /** 安装用例自己的内存处理器，供按请求内容应答或另行记录的替身使用。 */
  installFetchHandler(handler: FetchHandler): void;
  /** 登记一个写许可与已确认会话都就绪的宿主；用例可覆盖单项能力。 */
  registerHost(capabilities?: Partial<AdminSessionHostCapabilities>): AdminSessionHostRegistration;
  /** 逆序恢复本文件安装的替身与宿主登记。 */
  cleanup(): void;
}

/** 创建一个用例级的替身集合；不在模块加载时替换任何全局对象。 */
export function createAdminRequestHarness(): AdminRequestHarness {
  const scope = cleanupScope();
  return {
    installBrowserRequest() {
      scope.defer(installBrowserRequest());
    },
    installFetch(replies) {
      const queue = [...replies];
      const requests: RecordedRequest[] = [];
      scope.defer(
        installFixtureFetch(async (input, init) => {
          const request = recordRequest(input, init);
          requests.push(request);
          const reply = queue.shift();
          if (reply === undefined) {
            throw new Error(`未预期的请求 ${request.url}`);
          }
          return new Response(reply.body, { status: reply.status ?? 200 });
        }),
      );
      return requests;
    },
    installFetchHandler(handler) {
      scope.defer(installFixtureFetch(handler));
    },
    registerHost(capabilities) {
      const registration = registerTestHost(capabilities);
      scope.defer(registration.release);
      return registration;
    },
    cleanup: scope.dispose,
  };
}

/** 登记写许可开启、会话为 `TEST_SESSION` 的宿主；用例按需覆盖单项能力，用例结束时自动注销。 */
export function registerTestHost(
  capabilities: Partial<AdminSessionHostCapabilities> = {},
): AdminSessionHostRegistration {
  const registration = registerAdminSessionHost({
    check() {},
    writesAllowed: () => true,
    confirmed: () => TEST_SESSION,
    ...capabilities,
  });
  cleanupAfterTest(registration.release);
  return registration;
}

/** 会话复核 GET 由固定回执应答、业务请求交给用例决定的内存 fetch。 */
export interface MemoryWriteFetch {
  /** 按到达顺序记录的请求地址，包含会话复核 GET。 */
  readonly requests: string[];
  /** 首个业务请求到达时兑现。 */
  readonly writeStarted: Promise<void>;
  restore(): void;
}

/** 安装内存 fetch：会话 GET 交给 `session`，其余请求交给 `write`（缺省挂起到中止）。 */
export function installMemoryWriteFetch(
  write: (init: RequestInit | undefined) => Promise<Response> | Response = hangUntilAbort,
  session: () => Promise<Response> | Response = () => Response.json(TEST_SESSION_BODY),
): MemoryWriteFetch {
  const requests: string[] = [];
  const started = Promise.withResolvers<void>();
  const restore = installFixtureFetch(async (input, init) => {
    const { url } = recordRequest(input, init);
    requests.push(url);
    if (url.startsWith(SESSION_PATH)) {
      return await session();
    }
    started.resolve();
    return await write(init);
  });
  return { requests, writeStarted: started.promise, restore };
}

/** 业务请求一直挂起，直到传输层按预算或取消信号中止它。 */
export function hangUntilAbort(init: RequestInit | undefined): Promise<Response> {
  return new Promise<Response>((_resolve, reject) => {
    init?.signal?.addEventListener("abort", () => reject(new Error("写请求已中止")), {
      once: true,
    });
  });
}

const WRITE_SESSION_BODY = {
  code: "ok",
  message: "",
  data: {
    authenticated: true,
    actor: TEST_SESSION.actor,
    csrf_token: TEST_SESSION.csrfToken,
    expires_at: "2026-11-19T01:00:00Z",
    absolute_expires_at: "2026-11-20T00:00:00Z",
    server_time: "2026-11-19T00:00:00Z",
  },
};

/** 一次实际发出的写请求；正文按字符串原样保留，供测试核对冻结字节。 */
export interface CapturedWrite {
  readonly method: string;
  readonly path: string;
  readonly url: string;
  readonly body: string;
}

/** 写请求应答函数；序号从 0 开始，只统计业务写入，不包含会话复核 GET。 */
export type WriteReply = (
  request: CapturedWrite,
  init: RequestInit | undefined,
  index: number,
) => Response | Promise<Response>;

/** 为页面测试保留会话复核行为，并记录其余请求的原始正文。 */
export function installWriteFetch(reply: WriteReply): {
  readonly writes: CapturedWrite[];
  restore(): void;
} {
  const writes: CapturedWrite[] = [];
  const restore = installFixtureFetch(async (input, init) => {
    const recorded = recordRequest(input, init);
    const url = new URL(recorded.url, BROWSER_BASE);
    if (url.pathname === "/api/v1/admin/session") {
      return Response.json(WRITE_SESSION_BODY);
    }
    const request = { ...recorded, path: url.pathname, url: url.href };
    writes.push(request);
    return reply(request, init, writes.length - 1);
  });
  return { writes, restore: restoreAfterTest(restore) };
}

/** 用共享 `parseJson` 解析样本文本，并按运行期检查收窄成普通对象。 */
export function parseJsonObject(text: string, label: string): Record<string, unknown> {
  const parsed = parseJson(text);
  if (!parsed.ok) {
    throw new Error(`${label} 不是合法 JSON`);
  }
  return jsonObject(parsed.value, label);
}

/** 普通 JSON 对象：非 null、非数组的 `typeof "object"`；作为后续收窄的运行期依据。 */
export function jsonObject(value: unknown, label: string): Record<string, unknown> {
  if (typeof value !== "object" || value === null || Array.isArray(value)) {
    throw new Error(`${label} 必须是对象`);
  }
  return value as Record<string, unknown>;
}

/** 按 `/a/b/0` 路径读取；路径不存在时返回 `undefined`。 */
export function valueAt(root: unknown, path: string): unknown {
  let current = root;
  for (const key of pathParts(path)) {
    if (Array.isArray(current)) {
      const index = arrayIndex(key, current.length);
      current = index === null ? undefined : current[index];
    } else if (typeof current === "object" && current !== null) {
      current = (current as Record<string, unknown>)[key];
    } else {
      return undefined;
    }
  }
  return current;
}

/** 按路径读取并检查一个普通 JSON 对象。 */
export function jsonObjectAt(root: unknown, path: string): Record<string, unknown> {
  return jsonObject(valueAt(root, path), path === "" ? "根对象" : path);
}

/** 按 `/a/b` 路径写入已有的父对象或数组槽位；父级不存在时失败。 */
export function setAt(root: unknown, path: string, value: unknown): void {
  const parts = pathParts(path);
  const key = parts.pop();
  if (key === undefined) {
    throw new Error("缺少字段路径");
  }
  const parent = valueAt(root, pointerPath(parts));
  if (Array.isArray(parent)) {
    const index = arrayIndex(key, parent.length);
    if (index === null) {
      throw new Error(`数组字段路径无效 ${path}`);
    }
    parent[index] = value;
  } else if (typeof parent === "object" && parent !== null) {
    (parent as Record<string, unknown>)[key] = value;
  } else {
    throw new Error(`字段路径不存在 ${path}`);
  }
}

/** 删除对象上的一个键；与 Rust 的 `checked` 助手一样要求键确实存在。 */
export function removeAt(root: unknown, path: string): unknown {
  const parts = pathParts(path);
  const key = parts.pop();
  if (key === undefined) {
    throw new Error("缺少字段路径");
  }
  const parent = jsonObject(valueAt(root, pointerPath(parts)), path);
  if (!Object.hasOwn(parent, key)) {
    throw new Error(`字段不存在 ${path}`);
  }
  const removed = parent[key];
  delete parent[key];
  return removed;
}

function arrayIndex(key: string, length: number): number | null {
  if (!/^(?:0|[1-9][0-9]*)$/u.test(key)) {
    return null;
  }
  const index = Number(key);
  return Number.isSafeInteger(index) && index < length ? index : null;
}

function pathParts(path: string): string[] {
  if (path === "") {
    return [];
  }
  if (!path.startsWith("/")) {
    throw new Error("字段路径无效");
  }
  return path
    .slice(1)
    .split("/")
    .map((part) => {
      if (/~(?:[^01]|$)/u.test(part)) {
        throw new Error("字段路径转义无效");
      }
      const key = part.replace(/~1/gu, "/").replace(/~0/gu, "~");
      // 测试夹具只描述 JSON 数据；原型相关的键会让 setAt 改写 Object.prototype。
      if (key === "__proto__" || key === "prototype" || key === "constructor") {
        throw new Error("字段路径不得引用原型");
      }
      return key;
    });
}

function pointerPath(parts: readonly string[]): string {
  return parts.length === 0
    ? ""
    : `/${parts.map((part) => part.replace(/~/gu, "~0").replace(/\//gu, "~1")).join("/")}`;
}

/** 把测试里构造的普通 JSON 值收窄为接口参数类型；每一项都经过运行期判定。 */
export function asAdminJsonValue(value: unknown): AdminJsonValue {
  return convertAdminJsonValue(value, new Set());
}

function convertAdminJsonValue(value: unknown, ancestors: Set<object>): AdminJsonValue {
  if (value === null || typeof value === "string" || typeof value === "boolean") {
    return value;
  }
  if (typeof value === "number") {
    if (!Number.isFinite(value)) {
      throw new Error("JSON 数值必须有限");
    }
    return value;
  }
  if (typeof value !== "object") {
    throw new Error("JSON 值类型无效");
  }
  if (ancestors.has(value)) {
    throw new Error("JSON 值不能包含循环引用");
  }
  ancestors.add(value);
  try {
    if (Array.isArray(value)) {
      return value.map((item) => convertAdminJsonValue(item, ancestors));
    }
    const prototype = Object.getPrototypeOf(value);
    if (prototype !== Object.prototype && prototype !== null) {
      throw new Error("JSON 对象必须是普通记录");
    }
    const result: Record<string, AdminJsonValue> = Object.create(null);
    for (const [key, item] of Object.entries(value)) {
      result[key] = convertAdminJsonValue(item, ancestors);
    }
    return result;
  } finally {
    ancestors.delete(value);
  }
}

/** 把状态与正文缓冲成传输层响应，经生产错误回执入口 `readResponseFailure` 解码成失败投影。 */
export function adminFailureFromBody(status: number, body: string): AdminApiFailure {
  return readResponseFailure({
    status,
    statusText: "",
    headers: new Headers(),
    body: new TextEncoder().encode(body),
    text: () => body,
    json(policy) {
      const parsed = parseJson(body, policy);
      return parsed.ok ? parsed : err({ kind: "decode" });
    },
  });
}

/** 让真实写入发送器处理内存回执，保留原始状态、正文及端点证据。 */
export async function writeFailureFromReply(
  status: number,
  body: string,
  endpoint: AdminWriteEndpoint = "general",
): Promise<AdminWriteFailure> {
  const harness = createAdminRequestHarness();
  try {
    harness.installBrowserRequest();
    harness.installFetch([{ body: JSON.stringify(TEST_SESSION_BODY) }, { status, body }]);
    const { host } = harness.registerHost();
    const prepared = prepareJsonCommand({});
    if (!prepared.ok) throw new Error("测试命令准备失败");
    const result = await sendPreparedJsonWrite(
      host,
      { url: "/api/v1/admin/test-write", method: "POST", endpoint },
      prepared.value,
      new AbortController().signal,
    );
    if (result.ok || observedResponseStatus(result.error) !== status) {
      throw new Error("测试写入未收到预期的 HTTP 失败");
    }
    return result.error;
  } finally {
    harness.cleanup();
  }
}
