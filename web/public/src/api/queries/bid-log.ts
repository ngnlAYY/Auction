// 公开竞价日志读取，以及竞价日志与履约进度共用的按状态场次目录遍历。

import type { AuctionSummaryResponse } from "@auction/contracts/dto/public/catalog/auction";
import type { PublicBidLogListResponse } from "@auction/contracts/dto/public/catalog/history";
import { MAX_PUBLIC_PAGE_SIZE } from "@auction/contracts/dto/public/pagination";
import { err, ok, type Result } from "@auction/web-shared/result";
import { compareText } from "@auction/web-shared/text";
import { validUuid } from "@auction/web-shared/ui/validation";
import { decodeBidLogPage } from "../decoder/catalog/bid-log";
import { LIVE_TTL_MILLIS } from "../swr-cache";
import { cachedPublicGet } from "./cached-get";
import { fetchAuctionPage, SUMMARY_PAGE_SIZE } from "./directory";

/** 竞价日志的附加字段：代理竞争中落败的授权。缺省响应不含它，旧页面按原字段闭集解码。 */
const BID_LOG_INCLUDE = "defeated_proxy";

/** 竞价日志页的缓存投影标识；同一 URL 的其他查询投影不得命中该条目。 */
const BID_LOG_CACHE_TYPE = "public_bid_log_page";

/** 单个状态本次已验证的目录页；还有后续页时由页面按需继续读取。 */
export interface AuctionDirectoryPage {
  readonly status: string;
  readonly auctions: readonly AuctionSummaryResponse[];
  readonly complete: boolean;
}

/** 有后续页时可等待页面需要更多选项，再继续同一条分页链。 */
export type AuctionDirectoryObserver = (
  page: AuctionDirectoryPage,
  signal: AbortSignal,
) => void | Promise<void>;

/** 并发目录读取的首个失败；携带稳定错误码穿过 `Promise.all`。 */
class DirectoryReadFailure extends Error {
  readonly code: string;

  constructor(code: string) {
    super(code);
    this.code = code;
  }
}

/** 读取单个场次（可限定 lot）的编号竞价日志页。 */
export async function fetchBidLogPage(
  auctionId: string,
  page: number,
  worldId: string,
  lotId: string | null,
  pageSize: number,
  signal: AbortSignal,
): Promise<Result<PublicBidLogListResponse, string>> {
  if (
    !Number.isSafeInteger(page) ||
    page < 1 ||
    !Number.isSafeInteger(pageSize) ||
    pageSize < 1 ||
    pageSize > MAX_PUBLIC_PAGE_SIZE
  ) {
    return err("invalid_response");
  }
  const query = new URLSearchParams();
  query.append("page", String(page));
  query.append("page_size", String(pageSize));
  query.append("include", BID_LOG_INCLUDE);
  if (worldId !== "") {
    query.append("world", worldId);
  }
  if (lotId !== null) {
    query.append("lot", lotId);
  }
  const url = `/api/v1/auctions/${encodeURIComponent(auctionId)}/bid-log?${query.toString()}`;
  const read = await cachedPublicGet(
    url,
    LIVE_TTL_MILLIS,
    BID_LOG_CACHE_TYPE,
    (response) => bindBidLogPage(decodeBidLogPage(response), auctionId, page, pageSize, lotId),
    signal,
  );
  return signal.aborted ? err("network_error") : read;
}

/** 读取可供公开竞价日志选择的 live、final 和 settled 拍卖，保留已结算场次的历史深链。
 * `worldId` 为 `null` 时读取全部世界；合并后主世界在前、异世界在后，同一世界内按期号倒序。 */
export async function fetchBidLogAuctions(
  worldId: string | null,
  signal: AbortSignal,
  observe?: AuctionDirectoryObserver,
): Promise<Result<AuctionSummaryResponse[], string>> {
  // 状态目录相互独立，最多并发三个读取；首个错误会中止兄弟读取。
  const controller = new AbortController();
  const abortFromCaller = () => controller.abort();
  if (signal.aborted) {
    controller.abort();
  } else {
    signal.addEventListener("abort", abortFromCaller, { once: true });
  }
  try {
    // 首个失败在它落定的同一微任务内中止兄弟分支，避免它们在调用方恢复前继续翻页。
    const need = (read: Promise<Result<AuctionSummaryResponse[], string>>) =>
      read.then(
        (result) => {
          if (result.ok) {
            return result.value;
          }
          controller.abort();
          throw new DirectoryReadFailure(result.error);
        },
        () => {
          controller.abort();
          throw new DirectoryReadFailure("network_error");
        },
      );
    let lists: AuctionSummaryResponse[][];
    try {
      lists = await Promise.all([
        need(fetchBidLogAuctionStatus(worldId, "live", controller.signal, observe)),
        need(fetchBidLogAuctionStatus(worldId, "final", controller.signal, observe)),
        need(fetchBidLogAuctionStatus(worldId, "settled", controller.signal, observe)),
      ]);
    } catch (error) {
      if (error instanceof DirectoryReadFailure) {
        return err(error.code);
      }
      throw error;
    }
    if (signal.aborted) {
      return err("network_error");
    }
    const auctions = lists.flat();
    return ok(orderBidLogAuctions(auctions));
  } finally {
    signal.removeEventListener("abort", abortFromCaller);
  }
}

/** 按编号顺序逐页读完单一状态的公开拍卖目录；竞价日志与履约进度的场次选择共用。
 * `worldId` 为 `null` 时由底层目录接口返回全部世界。 */
export async function fetchBidLogAuctionStatus(
  worldId: string | null,
  status: string,
  signal: AbortSignal,
  observe?: AuctionDirectoryObserver,
): Promise<Result<AuctionSummaryResponse[], string>> {
  const auctions: AuctionSummaryResponse[] = [];
  let pageNumber = 1;
  for (;;) {
    if (signal.aborted) {
      return err("network_error");
    }
    const page = await fetchAuctionPage(
      worldId,
      status,
      pageNumber,
      SUMMARY_PAGE_SIZE,
      signal,
    ).catch(() => null);
    if (page === null) {
      return err(signal.aborted ? "network_error" : "invalid_response");
    }
    if (signal.aborted) {
      return err("network_error");
    }
    if (!page.ok) {
      return page;
    }
    // 其他目录调用方允许未知世界；只有不限世界的竞价日志/履约目录需要冻结闭集，避免未知世界
    // 进入跨世界合并。整页失败关闭，不返回部分目录。
    // fetchAuctionPage 把 ""/"all" 归一为全世界目录；闭集校验必须按同一口径。
    const allWorlds = worldId === null || worldId === "" || worldId === "all";
    if (
      allWorlds &&
      !page.value.auctions.every(
        (auction) => auction.world_id === "main" || auction.world_id === "isekai",
      )
    ) {
      return err("invalid_response");
    }
    const rowCount = page.value.auctions.length;
    // Rust 的数组长度转换不可能失败；保留该失败关闭分支。
    if (!Number.isSafeInteger(rowCount)) {
      return err("拍卖目录页过大");
    }
    const pageSize = page.value.page_size;
    if (pageSize <= 0) {
      return err("拍卖目录分页大小无效");
    }
    const total = page.value.total;
    auctions.push(...page.value.auctions);
    // 满页且缺 total 时继续读取，避免选择器静默截断到第一页。
    const complete =
      rowCount < pageSize || (total !== null && saturatingMultiply(pageNumber, pageSize) >= total);
    if (observe !== undefined) {
      try {
        await observe({ status, auctions: page.value.auctions, complete }, signal);
      } catch {
        return err(signal.aborted ? "network_error" : "invalid_response");
      }
      if (signal.aborted) {
        return err("network_error");
      }
    }
    if (complete) {
      return ok(auctions);
    }
    const nextPage = pageNumber + 1;
    if (!Number.isSafeInteger(nextPage)) {
      return err("拍卖目录页码溢出");
    }
    pageNumber = nextPage;
  }
}

/** 目录读取期间同一场次可能跨多个状态出现；保留最高版本后按世界、期号排序。 */
export function orderBidLogAuctions(
  auctions: readonly AuctionSummaryResponse[],
): AuctionSummaryResponse[] {
  const latest = new Map<string, AuctionSummaryResponse>();
  for (const auction of auctions) {
    const previous = latest.get(auction.id);
    if (previous === undefined || auction.state_version > previous.state_version) {
      latest.set(auction.id, auction);
    }
  }
  return [...latest.values()].sort((left, right) => {
    const worldOrder = bidLogWorldRank(left.world_id) - bidLogWorldRank(right.world_id);
    if (worldOrder !== 0) {
      return worldOrder;
    }
    if (left.sequence !== right.sequence) {
      return right.sequence < left.sequence ? -1 : 1;
    }
    return compareText(right.id, left.id);
  });
}

function bidLogWorldRank(worldId: string): number {
  if (worldId === "main") {
    return 0;
  }
  return worldId === "isekai" ? 1 : 2;
}

/** 读取单个 lot 的编号竞价历史；分页参数沿用公开竞价日志契约。 */
export function fetchLotBidLog(
  auctionId: string,
  lotId: string,
  page: number,
  pageSize: number,
  signal: AbortSignal,
): Promise<Result<PublicBidLogListResponse, string>> {
  // 与 `fetchBidLogPage` 共用同一份参数校验、地址构造与缓存绑定，避免两处漂移；
  // 只按 lot 读取时不带 world 参数。
  return fetchBidLogPage(auctionId, page, "", lotId, pageSize, signal);
}

/** 竞价日志页必须回答本次请求：同一场次与页码/页长，逐行绑定路径中的场次；
 * 按 lot 的 UUID 读取时每一行还必须属于该 lot，否则同场次其他 lot 的历史会被当成这一条。
 * `lot` 也可以是拍品编号（如 `Sta01`，出价记录页的筛选框）：编号到拍品的解析口径归服务端，
 * 行里只有 UUID，无从逐行比对，这时只绑定场次与页码。 */
function bindBidLogPage(
  result: Result<PublicBidLogListResponse, string>,
  auctionId: string,
  page: number,
  pageSize: number,
  lot: string | null,
): Result<PublicBidLogListResponse, string> {
  const lotId = lot !== null && validUuid(lot) ? lot : null;
  return result.ok &&
    (result.value.page !== page ||
      result.value.page_size !== pageSize ||
      result.value.bids.some(
        (bid) => bid.auction_id !== auctionId || (lotId !== null && bid.lot_id !== lotId),
      ))
    ? err("invalid_response")
    : result;
}

function saturatingMultiply(left: number, right: number): number {
  const value = left * right;
  return Number.isSafeInteger(value) ? value : Number.MAX_SAFE_INTEGER;
}
