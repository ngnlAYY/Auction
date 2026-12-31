// 寄售只读请求的无缓存传输与安全结果分类，以及全站服务能力请求。

import {
  type ConsignmentStatus,
  ConsignmentStatusSchema,
} from "@auction/contracts/dto/public/consignment/status";
import { apiResponseSchema } from "@auction/contracts/dto/response";
import { decode, jsonValue, requiredNullable, struct } from "@auction/contracts/wire";
import { sendRequestObserved, type TransportError } from "@auction/web-shared/net/transport";
import { type JsonFieldPolicy, parseJson } from "@auction/web-shared/net/wire";
import { err, ok, type Result } from "@auction/web-shared/result";
import { reportBrowserError } from "@auction/web-shared/ui/bootstrap";
import { type GenericSchema, string } from "valibot";

const UTF8 = new TextDecoder("utf-8", { fatal: true });
// 不变量 1：只有键完整（code/message/data/request_id）的错误外壳才能判定拒绝；
// `data` 接受任意业务数据，但键必须显式出现。
const ERROR_ENVELOPE = struct({
  code: string(),
  message: string(),
  data: jsonValue,
  request_id: requiredNullable(string()),
});

function parseConsignmentBody(body: Uint8Array | null, policy: JsonFieldPolicy) {
  if (body === null) return err("invalid_json");
  let source: string;
  try {
    source = UTF8.decode(body);
  } catch {
    return err("invalid_json");
  }
  return parseJson(source, policy);
}

/** 公开读取只保留已确认的分类，不向页面传递响应正文或未知错误码。 */
export type ConsignmentReadError =
  | {
      readonly kind:
        | "disabled"
        | "not-found"
        | "invalid-query"
        | "unavailable"
        | "invalid-response";
    }
  | { readonly kind: "transport"; readonly error: TransportError };

interface ConsignmentEtagEntry {
  readonly etag: string;
  readonly schema: unknown;
  readonly value: unknown;
}

const CONSIGNMENT_ETAG_CACHE = new Map<string, ConsignmentEtagEntry>();
/** 缓存只用于 304 再验证，淘汰任意条目不影响正确性；超限时丢弃最早写入的条目。 */
export const CONSIGNMENT_ETAG_CACHE_LIMIT = 64;

function rememberEtag(url: string, entry: ConsignmentEtagEntry): void {
  CONSIGNMENT_ETAG_CACHE.delete(url);
  CONSIGNMENT_ETAG_CACHE.set(url, entry);
  if (CONSIGNMENT_ETAG_CACHE.size > CONSIGNMENT_ETAG_CACHE_LIMIT) {
    const oldest = CONSIGNMENT_ETAG_CACHE.keys().next();
    if (!oldest.done) CONSIGNMENT_ETAG_CACHE.delete(oldest.value);
  }
}

/** 仅供测试清理模块级 ETag 缓存。 */
export function clearConsignmentReadCacheForTests(): void {
  CONSIGNMENT_ETAG_CACHE.clear();
}

/** 解码契约 DTO；匿名公开读省略凭据，允许浏览器短缓存并以服务端强 ETag 做 304 再验证。 */
export async function readPublicConsignment<T>(
  url: string,
  schema: GenericSchema<unknown, T>,
  signal: AbortSignal,
  integerPaths: NonNullable<JsonFieldPolicy["integerPaths"]> = [],
): Promise<Result<T, ConsignmentReadError>> {
  const cached = CONSIGNMENT_ETAG_CACHE.get(url);
  const previousEtag = cached?.schema === schema ? cached.etag : null;
  const headers: Record<string, string> =
    previousEtag !== null
      ? { Accept: "application/json", "If-None-Match": previousEtag }
      : { Accept: "application/json" };
  let unavailable = false;
  const sent = await sendRequestObserved(
    () =>
      ok({
        url,
        init: {
          method: "GET",
          headers,
          cache: "default",
          credentials: "omit",
          redirect: "error",
        },
      }),
    (response) => {
      // 限流与网关错误同属可重试的服务不可用，不记为解码故障。
      unavailable = [429, 502, 503, 504].includes(response.status);
      if (response.status === 404 || response.status === 410) {
        CONSIGNMENT_ETAG_CACHE.delete(url);
      }
    },
    signal,
  );
  if (signal.aborted) return err({ kind: "transport", error: { kind: "network", status: null } });
  if (unavailable) return err({ kind: "unavailable" });
  if (!sent.ok) return err({ kind: "transport", error: sent.error });

  const response = sent.value;
  if (response.status === 304) {
    if (previousEtag !== null && cached !== undefined && cached.schema === schema) {
      return ok(cached.value as T);
    }
    reportBrowserError("dto_decode");
    return err({ kind: "invalid-response" });
  }

  const payload = parseConsignmentBody(response.body, { uniqueKeys: "all", integerPaths });
  if (response.status === 200) {
    if (payload.ok) {
      const decoded = decode(apiResponseSchema(schema), payload.value);
      if (decoded.ok && decoded.value.code === "ok") {
        const etag = response.headers.get("ETag");
        if (etag !== null && etag !== "") {
          rememberEtag(url, { etag, schema, value: decoded.value.data });
        } else {
          CONSIGNMENT_ETAG_CACHE.delete(url);
        }
        return ok(decoded.value.data);
      }
    }
    // 诊断只带既有的错误分类，不带请求查询或响应数据。
    reportBrowserError("dto_decode");
    return err({ kind: "invalid-response" });
  }

  if (!payload.ok) return err({ kind: "invalid-response" });
  const decoded = decode(ERROR_ENVELOPE, payload.value);
  if (decoded.ok) {
    const code = decoded.value.code;
    if (response.status === 404 && code === "consignment_disabled")
      return err({ kind: "disabled" });
    if (response.status === 404 && code === "listing_not_found") return err({ kind: "not-found" });
    if (response.status === 400 && code === "invalid_query") return err({ kind: "invalid-query" });
  }
  return err({ kind: "invalid-response" });
}

/** 匿名查询寄售能力；关闭仍由服务端返回 200 与 enabled=false。 */
export function fetchConsignmentStatus(
  signal: AbortSignal,
): Promise<Result<ConsignmentStatus, ConsignmentReadError>> {
  return readPublicConsignment("/api/v1/consignment/status", ConsignmentStatusSchema, signal, [
    ["data", "fee_bps"],
    ["data", "min_price"],
    ["data", "max_price"],
  ]);
}
