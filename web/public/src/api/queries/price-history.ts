// 价格历史读取；失败统一为不带服务端细节、可重试的错误。

import type { PublicPriceHistoryListResponse } from "@auction/contracts/dto/public/catalog/history";
import { err, type Result } from "@auction/web-shared/result";
import { decodePriceHistoryPage } from "../decoder/catalog";
import type { PriceHistoryQuery } from "../model";
import { CATALOG_TTL_MILLIS, deliverCacheRead } from "../swr-cache";
import { cachedPublicRead } from "./cached-get";

/** 价格历史读取失败。服务端只以 503 表示读端口不可用，不区分状态码：页面统一提示并可重试，
 * 也不把服务端 message、响应正文或底层网络错误带进组件。 */
export type PriceHistoryFetchError = { readonly kind: "price_history_fetch_error" };

/** 价格历史读取失败的共享值。 */
export const PRICE_HISTORY_FETCH_ERROR: PriceHistoryFetchError = {
  kind: "price_history_fetch_error",
};

/** 价格历史页的缓存投影标识。 */
const PRICE_HISTORY_CACHE_TYPE = "public_price_history_page";

/** 按后端 parse_history_name_terms 的同一分隔符把多词或逗号分隔的装备名归一为单空格拼接，合并同义缓存键。 */
function canonicalizeHistoryName(raw: string | null): string | null {
  if (raw === null || raw === "") {
    return null;
  }
  const normalized = raw
    .split(/[\s,]+/u)
    .filter((term) => term.length > 0)
    .join(" ");
  return normalized.length > 0 ? normalized : null;
}

/** 读取价格历史的一页；失败统一为可重试的固定错误，不携带服务端细节。 */
export async function fetchPriceHistory(
  query: PriceHistoryQuery,
  pageSize: number,
  signal: AbortSignal,
): Promise<Result<PublicPriceHistoryListResponse, PriceHistoryFetchError>> {
  const params = new URLSearchParams();
  const optional: ReadonlyArray<readonly [string, string | null]> = [
    ["world", query.world],
    ["name", canonicalizeHistoryName(query.name)],
    ["from", query.from],
    ["to", query.to],
    ["min_price", query.minPrice],
    ["max_price", query.maxPrice],
    ["buyer", query.buyer],
    ["seller", query.seller],
  ];
  for (const [key, value] of optional) {
    if (value !== null && value !== "") {
      params.append(key, value);
    }
  }
  params.append("sort", query.sort);
  params.append("page", String(Math.max(1, query.page)));
  params.append("page_size", String(pageSize));
  const url = `/api/v1/price-history?${params.toString()}`;
  const read = await cachedPublicRead(
    url,
    CATALOG_TTL_MILLIS,
    PRICE_HISTORY_CACHE_TYPE,
    (response) => {
      const decoded = decodePriceHistoryPage(response);
      return decoded.ok ? decoded : err(PRICE_HISTORY_FETCH_ERROR.kind);
    },
    signal,
  );
  if (signal.aborted) {
    return err(PRICE_HISTORY_FETCH_ERROR);
  }
  const delivered = deliverCacheRead(read);
  return delivered.ok ? delivered : err(PRICE_HISTORY_FETCH_ERROR);
}
