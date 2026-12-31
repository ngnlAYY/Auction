// 竞价合并刷新判定：未消费修订号只排定一次，窗口内合并，抖动范围有界。

import { expect, jest, onTestFinished, spyOn, test } from "bun:test";
import type { CurrentAuctionItemResponse } from "@auction/contracts/dto/public/catalog/auction";
import { EQUIPMENT_CATEGORY_CODES } from "@auction/contracts/dto/public/catalog/lot";
import { SecondTickerContext, useSecondTicker } from "@auction/web-shared/platform/clock";
import { createPageVisibility } from "@auction/web-shared/platform/visibility";
import { createCell } from "@auction/web-shared/reactive/cell";
import { createValueMemo } from "@auction/web-shared/reactive/memo";
import { createTaskResource, type ResourceState } from "@auction/web-shared/reactive/resource";
import { ok } from "@auction/web-shared/result";
import { RouterContext } from "@auction/web-shared/router";
import {
  cleanupAfterTest,
  overrideContext,
  stubGlobal,
} from "@auction/web-shared/testing/cleanup-fixture";
import { okResponse } from "@auction/web-shared/testing/envelope-fixture";
import {
  type Context,
  children,
  createComponent,
  createEffect,
  createRoot,
  type Element,
  flush,
} from "solid-js";

import { invalidateAll, resetStoreForTest } from "../../api/swr-cache";
import {
  PublicCommandOwnerContext,
  PublicContentLoadingContext,
  type PublicSessionResource,
  PublicSessionResourceContext,
  type PublicSessionResult,
} from "..";
import { loadCommandScopeFixture } from "../catalog/command-scope-fixture";
import { publicBoardQueryDefault } from "../query";
import { parsePublicQuery } from "../query/parse";
import {
  CurrentAuctionContext,
  PageVisibilityContext,
  PublicReadinessContext,
  SelectedWorldContext,
} from "../shell/contexts";
import { currentUser } from "../watches/commands";
import { PublicDisplayedAuctionContext, PublicPageRealtimeTargetContext } from "./realtime";
import {
  BID_REFRESH_COALESCE_MILLIS,
  BID_REFRESH_JITTER_MILLIS,
  type BidRefreshDecision,
  coalesceWindowMillis,
  createPublicBidRefresh,
  PublicBidRefreshContext,
  PublicRefreshGenerationContext,
  planBidRefresh,
  refreshPublicReads,
  useBidRefresh,
} from "./refresh";

const {
  board: { mountAuctionBoard },
} = await loadCommandScopeFixture();

interface LotRequest {
  readonly auctionId: string;
  readonly page: number;
  readonly category: string | null;
  readonly signal: AbortSignal;
  complete(): void;
}

const AUCTION: CurrentAuctionItemResponse = {
  id: "00000000-0000-4000-8000-000000000001",
  world: "main",
  number: 1,
  status: "live",
  opens_at: "2026-11-18T00:00:00Z",
  scheduled_ends_at: null,
  presentation_mode: "live",
  bidding_open: true,
  preview_revision: 1,
  proxy_default_mode: "fast",
};
const NEXT_AUCTION = { ...AUCTION, id: "00000000-0000-4000-8000-000000000004", number: 2 };
const FIRST_USER = "00000000-0000-4000-8000-000000000002";
const SECOND_USER = "00000000-0000-4000-8000-000000000003";
const LOT_ID = "00000000-0000-4000-8000-000000000005";
const EMPTY_CATEGORY_COUNTS = {
  all: 0,
  ...Object.fromEntries(EQUIPMENT_CATEGORY_CODES.map(([key]) => [key, 0])),
};

function authenticated(userId: string): PublicSessionResult {
  return ok({
    authenticated: true,
    user_id: userId,
    username: "viewer",
    expires_at: null,
    absolute_expires_at: null,
  });
}

/** 目录首页的唯一拍品；竞价补读只针对快照里列出的拍品。 */
function liveLot(auctionId: string) {
  return {
    id: LOT_ID,
    auction_id: auctionId,
    lot_number: 1,
    status: "live",
    start_price: 1000,
    current_price: 1500,
    next_bid: 2000,
    has_leader: true,
    leader_name: "Leader",
    seller_name: "Seller",
    effective_end_at: "2037-12-31T08:00:00Z",
    state_version: 3,
    equipment: {
      name: "Legendary Cotton Robe",
      category: "Cloth",
      equipment_group: "rare",
      game_equipment_url: "https://hentaiverse.org/equip/123456/0123456789",
      level: 450,
      primary_attribute_initials: "IW",
      avg_roll: 70,
      attributes: { quality: "Legendary" },
    },
  };
}

function provide<T>(context: Context<T>, value: T) {
  return (render: () => Element) => () =>
    createComponent(context, {
      value,
      get children() {
        return render();
      },
    });
}

function interceptLots(): LotRequest[] {
  resetStoreForTest();
  const requests: LotRequest[] = [];
  const fetch = spyOn(globalThis, "fetch").mockImplementation(
    Object.assign(
      (input: RequestInfo | URL, init?: RequestInit) => {
        const url = new URL(input instanceof Request ? input.url : input, "http://localhost");
        const signal = init?.signal;
        const auction = [AUCTION, NEXT_AUCTION].find(
          (round) => url.pathname === `/api/v1/auctions/${round.id}/lots`,
        );
        if (auction === undefined || signal == null) {
          throw new Error(`意外的看板请求 ${url.pathname}`);
        }
        const page = Number(url.searchParams.get("page"));
        const category = url.searchParams.get("category");
        const { promise, resolve, reject } = Promise.withResolvers<Response>();
        const abort = () => reject(signal.reason);
        signal.addEventListener("abort", abort, { once: true });
        const listed = category === null;
        requests.push({
          auctionId: auction.id,
          page,
          category,
          signal,
          complete() {
            signal.removeEventListener("abort", abort);
            resolve(
              okResponse(
                {
                  auction_id: auction.id,
                  auction_status: auction.status,
                  projection_kind: "live",
                  presentation_mode: auction.presentation_mode,
                  bidding_open: auction.bidding_open,
                  opens_at: auction.opens_at,
                  preview_revision: auction.preview_revision,
                  lots: listed && page === 1 ? [liveLot(auction.id)] : [],
                  page,
                  page_size: Number(url.searchParams.get("page_size")),
                  total: listed ? 1 : 0,
                  category_counts: listed
                    ? { ...EMPTY_CATEGORY_COUNTS, all: 1, clo: 1 }
                    : EMPTY_CATEGORY_COUNTS,
                },
                { message: "ok" },
              ),
            );
          },
        });
        return promise;
      },
      { preconnect: () => {} },
    ),
  );
  onTestFinished(() => {
    fetch.mockRestore();
    resetStoreForTest();
  });
  return requests;
}

function mountCatalog(initialQuery = publicBoardQueryDefault()) {
  const requests = interceptLots();
  return createRoot((dispose) => {
    cleanupAfterTest(dispose);
    const owners: (string | null)[] = [];
    const displayedReadiness = createCell(false);
    const lotsReady = createCell(false);
    const snapshot = createCell<PublicSessionResult | undefined>(undefined);
    const session: PublicSessionResource = Object.assign(snapshot, {
      state: (): ResourceState => (snapshot() === undefined ? "pending" : "ready"),
      restart: () => {},
      cancel: () => {},
      clear: () => snapshot.set(undefined),
    });
    const commandOwner = createValueMemo(() => currentUser(session()));
    const bidRefresh = createPublicBidRefresh();
    const refresh = createCell(0);
    const auction = createCell(AUCTION);
    const query = createCell({ ...initialQuery, pageSize: 100 });
    const notify = () => {
      invalidateAll();
      bidRefresh.notify(auction.peek().id, [LOT_ID]);
    };
    const providers = [
      provide(RouterContext, {
        current: () => ({ kind: "matched", name: "AuctionIndex", params: {}, query: {} }),
        currentLocationString: () => "/",
        currentEntryKey: () => "board-test",
        push() {},
        replace() {},
        goBack() {},
        restoreScrollAfterCommit() {},
      }),
      provide(PublicSessionResourceContext, session),
      provide(PublicCommandOwnerContext, commandOwner),
      provide(PublicContentLoadingContext, createCell<ReadonlySet<number>>(new Set())),
      provide(SelectedWorldContext, createCell(AUCTION.world)),
      provide(
        CurrentAuctionContext,
        createTaskResource(auction, async (round) => [round.world, ok(round)] as const),
      ),
      provide(
        PublicReadinessContext,
        createTaskResource(
          () => null,
          async () => ok(true),
        ),
      ),
      provide(PublicPageRealtimeTargetContext, createCell(null)),
      provide(PublicDisplayedAuctionContext, createCell(null)),
      provide(SecondTickerContext, useSecondTicker()),
      provide(PageVisibilityContext, createPageVisibility()),
      provide(PublicRefreshGenerationContext, refresh),
      provide(PublicBidRefreshContext, bidRefresh),
    ];
    const render = () =>
      mountAuctionBoard(query, (props) => {
        owners.push(props.userId);
        createEffect(() => props.bootPrerequisitesReady, displayedReadiness.set);
        createEffect(() => props.catalog.readySnapshot() !== null, lotsReady.set);
        return null;
      });
    createEffect(children(providers.reduceRight((child, wrap) => wrap(child), render)), () => {});
    return {
      dispose,
      requests,
      owners,
      displayedReadiness,
      lotsReady,
      session,
      notify,
      changeAuction: auction.set,
      query,
      refresh,
    };
  });
}

async function settleCatalog(): Promise<void> {
  // 替身的响应体在内存中；让传输、解码与 Solid 的任务续体收口，不推进竞价计时器。
  for (let step = 0; step < 32; step += 1) {
    await Promise.resolve();
  }
  flush();
}

test("非法场次不加载当前可出价目录，显式恢复当前场次后才读取", async () => {
  const board = mountCatalog(parsePublicQuery("/", "?world=main&auction=truncated"));
  flush();
  await settleCatalog();
  expect(board.requests).toHaveLength(0);

  board.query.set({ ...publicBoardQueryDefault(), pageSize: 100 });
  await settleCatalog();
  expect(board.requests).toHaveLength(1);

  board.query.set(parsePublicQuery("/", "?auction="));
  await settleCatalog();
  expect(board.requests[0]?.signal.aborted).toBe(true);
  expect(board.requests).toHaveLength(1);
  expect(board.lotsReady.peek()).toBe(false);
});

test("匿名晚到、登录确认和退出复用在途 lots，分页、筛选、刷新仍发起新读", async () => {
  const board = mountCatalog();
  flush();
  await settleCatalog();
  expect(board.requests).toHaveLength(1);
  expect(board.displayedReadiness.peek()).toBe(false);
  board.session.set(ok(null));
  flush();
  expect(board.displayedReadiness.peek()).toBe(true);
  expect(board.requests).toHaveLength(1);
  expect(board.requests[0]?.signal.aborted).toBe(false);

  board.session.set(authenticated(FIRST_USER));
  flush();
  expect(board.owners).toEqual([null, FIRST_USER]);
  expect(board.requests).toHaveLength(1);
  expect(board.requests[0]?.signal.aborted).toBe(false);

  board.session.set(ok(null));
  flush();
  expect(board.owners).toEqual([null, FIRST_USER, null]);
  expect(board.requests).toHaveLength(1);
  expect(board.requests[0]?.signal.aborted).toBe(false);

  board.query.update((query) => ({ ...query, page: 2 }));
  await settleCatalog();
  expect(board.requests.map((request) => request.page)).toEqual([1, 2]);
  expect(board.requests[0]?.signal.aborted).toBe(true);

  board.query.update((query) => ({ ...query, category: "shield" }));
  await settleCatalog();
  expect(board.requests.at(-1)?.category).toBe("shield");
  expect(board.requests).toHaveLength(3);

  refreshPublicReads(board.refresh);
  await settleCatalog();
  expect(board.requests.at(-1)?.category).toBe("shield");
  expect(board.requests).toHaveLength(4);
});

test("换号保留已排定的竞价补读，换号后的单条通知也只补读一次", async () => {
  jest.useFakeTimers();
  onTestFinished(() => {
    jest.useRealTimers();
  });
  const board = mountCatalog();
  flush();
  await settleCatalog();
  board.requests[0]?.complete();
  await settleCatalog();
  expect(board.lotsReady.peek()).toBe(true);
  board.session.set(authenticated(FIRST_USER));
  flush();
  board.notify();
  flush();
  expect(jest.getTimerCount()).toBe(1);
  board.session.set(authenticated(SECOND_USER));
  flush();
  expect(board.owners).toEqual([null, FIRST_USER, SECOND_USER]);
  expect(board.requests).toHaveLength(1);
  expect(jest.getTimerCount()).toBe(1);

  const window = BID_REFRESH_COALESCE_MILLIS + BID_REFRESH_JITTER_MILLIS;
  jest.advanceTimersByTime(window);
  await settleCatalog();
  expect(board.requests).toHaveLength(2);

  board.requests[1]?.complete();
  await settleCatalog();
  board.notify();
  flush();
  jest.advanceTimersByTime(window);
  await settleCatalog();
  expect(board.requests).toHaveLength(3);
  board.requests[2]?.complete();
  await settleCatalog();
  jest.advanceTimersByTime(window);
  await settleCatalog();
  expect(board.requests).toHaveLength(3);
});

test("看板目录换场时取消旧窗口，并等新场目录就绪后再排定补读", async () => {
  jest.useFakeTimers();
  const random = spyOn(Math, "random").mockReturnValue(0);
  onTestFinished(() => {
    random.mockRestore();
    jest.useRealTimers();
  });
  const board = mountCatalog();
  const requestedAuctions = () => board.requests.map(({ auctionId }) => auctionId);
  await settleCatalog();
  board.requests[0]?.complete();
  await settleCatalog();
  board.notify();
  flush();
  expect(jest.getTimerCount()).toBe(1);

  jest.advanceTimersByTime(90);
  board.changeAuction(NEXT_AUCTION);
  await settleCatalog();
  expect(requestedAuctions()).toEqual([AUCTION.id, NEXT_AUCTION.id]);
  // 首次目录 GET 未返回时，通知只留修订号，不取消该请求。
  board.notify();
  await settleCatalog();
  expect(board.requests[1]?.signal.aborted).toBe(false);
  board.requests[1]?.complete();
  await settleCatalog();
  expect(board.lotsReady.peek()).toBe(true);

  jest.advanceTimersByTime(10);
  await settleCatalog();
  expect(requestedAuctions()).toEqual([AUCTION.id, NEXT_AUCTION.id]);
  jest.advanceTimersByTime(89);
  await settleCatalog();
  expect(requestedAuctions()).toEqual([AUCTION.id, NEXT_AUCTION.id]);
  jest.advanceTimersByTime(1);
  await settleCatalog();
  expect(requestedAuctions()).toEqual([AUCTION.id, NEXT_AUCTION.id, NEXT_AUCTION.id]);
});

test("隐藏看板不因待处理或新到的竞价通知重读，恢复可见后权威刷新一次", async () => {
  jest.useFakeTimers();
  cleanupAfterTest(() => jest.useRealTimers());
  const visibility = { hidden: false };
  stubGlobal("document", visibility);
  const board = mountCatalog();
  await settleCatalog();
  board.requests[0]?.complete();
  await settleCatalog();
  board.notify();
  flush();
  visibility.hidden = true;
  jest.advanceTimersByTime(250);
  await settleCatalog();
  board.notify();
  flush();
  jest.advanceTimersByTime(250);
  await settleCatalog();
  expect(board.requests).toHaveLength(1);
  visibility.hidden = false;
  refreshPublicReads(board.refresh);
  await settleCatalog();
  expect(board.requests).toHaveLength(2);
  board.requests[1]?.complete();
  jest.advanceTimersByTime(250);
  await settleCatalog();
  expect(board.requests).toHaveLength(2);
});

/** 只装配补读钩子与一个手动完成的资源。 */
function mountBidRefresh(visibleLots: () => readonly string[] | null) {
  const bidRefresh = createPublicBidRefresh();
  const pending: (() => void)[] = [];
  let reads = 0;
  createRoot((dispose) => {
    cleanupAfterTest(dispose);
    const mount = provide(
      PublicBidRefreshContext,
      bidRefresh,
    )(() => {
      const resource = createTaskResource(
        () => null,
        async () => {
          reads += 1;
          const { promise, resolve } = Promise.withResolvers<void>();
          pending.push(resolve);
          await promise;
          return reads;
        },
      );
      useBidRefresh(
        resource,
        () => true,
        () => "auction",
        visibleLots,
      );
      return null;
    });
    createEffect(children(mount), () => {});
  });
  return { bidRefresh, reads: () => reads, finish: () => pending.shift()?.() };
}

test("竞价补读跳过快照外的拍品，在途期间与读取失败时照常补读", async () => {
  jest.useFakeTimers();
  onTestFinished(() => {
    jest.useRealTimers();
  });
  let visible: readonly string[] | null = ["lot-a"];
  const hook = mountBidRefresh(() => visible);
  // 首次挂载以当时的修订号为基线；落定后到达的通知才算在途通知。
  await settleCatalog();
  const elapse = async () => {
    await settleCatalog();
    jest.advanceTimersByTime(BID_REFRESH_COALESCE_MILLIS + BID_REFRESH_JITTER_MILLIS);
    await settleCatalog();
  };
  const notify = async (lotId: string) => {
    hook.bidRefresh.notify("auction", [lotId]);
    flush();
    await elapse();
  };
  await notify("lot-a");
  expect(hook.reads()).toBe(1);
  hook.finish();
  await elapse();
  expect(hook.reads()).toBe(2);
  hook.finish();
  await settleCatalog();
  await notify("lot-b");
  expect(hook.reads()).toBe(2);
  // 读取失败时快照列不出拍品，下一次任何出价都重试。
  visible = null;
  await notify("lot-b");
  expect(hook.reads()).toBe(3);
});

/** 用“窗口从首条通知开始、不因后续通知延长”的同一规则模拟一个资源的重读次数。
 * 只建模合并策略本身，并按基础窗口计时；抖动只推迟截止时刻，边界另测。 */
function simulateRereads(notificationMillis: readonly number[]): number {
  let consumed = 0;
  let scheduled = false;
  let deadline = 0;
  let rereads = 0;
  let revision = 0;

  for (const now of notificationMillis) {
    // 计时器在截止时刻完成：先消费当时已到达的最新修订号并计数一次重读。
    if (scheduled && now >= deadline) {
      scheduled = false;
      rereads += 1;
      consumed = revision;
    }
    revision += 1;
    const decision: BidRefreshDecision = planBidRefresh(revision, consumed, scheduled, true);
    if (decision !== "idle" && decision !== "wait_for_ready" && decision !== "coalescing") {
      scheduled = true;
      deadline = now + BID_REFRESH_COALESCE_MILLIS;
    }
  }
  if (scheduled) {
    rereads += 1;
  }
  return rereads;
}

test("first_notification_schedules_exactly_once：首次通知只为当前修订号排定一次重读", () => {
  expect(planBidRefresh(7, 6, false, true)).toEqual({ kind: "schedule", revision: 7 });
});

test("consumed_revision_does_not_read_again：已消费的修订号不会重复重读", () => {
  expect(planBidRefresh(7, 7, false, true)).toBe("idle");
  // 即使上一窗口仍在等待，也不重复排定同一修订号。
  expect(planBidRefresh(7, 7, true, true)).toBe("idle");
});

test("notification_during_window_coalesces_without_extending：窗口内通知合并且不延长截止", () => {
  expect(planBidRefresh(8, 7, true, true)).toBe("coalescing");
});

test("not_ready_resource_waits_and_keeps_revision：资源未就绪时等待且保留修订号", () => {
  expect(planBidRefresh(8, 7, false, false)).toBe("wait_for_ready");
  // 就绪后同一修订号仍会排定，不因等待期间的状态变化丢失读取。
  expect(planBidRefresh(8, 7, false, true)).toEqual({ kind: "schedule", revision: 8 });
});

test("burst_inside_single_window_reads_once：单个窗口内的突发通知只重读一次", () => {
  expect(simulateRereads([0, 10, 20, 30, 40])).toBe(1);
});

test("window_is_not_extended_by_trailing_notifications：尾随通知不会延长窗口", () => {
  // 首条 0ms 的窗口在 100ms 截止；99ms 的通知合入，150ms 的通知另起窗口。
  expect(simulateRereads([0, 99, 150])).toBe(2);
});

test("sustained_bidding_reads_once_per_window：持续竞价按窗口重读而不是逐条重读", () => {
  // 每 40ms 一条、共 7 条：窗口在 0、120、240ms 分别开启，读 3 次而不是 7 次。
  expect(simulateRereads([0, 40, 80, 120, 160, 200, 240])).toBe(3);
});

test("sparse_bidding_reads_once_per_bid：稀疏竞价在每条通知后各重读一次", () => {
  // 出价间隔大于窗口时每条通知各读一次，不做延迟合并。
  expect(simulateRereads([0, 200, 400])).toBe(3);
});

test("jittered_window_spans_base_to_exclusive_upper_bound：抖动窗口覆盖基础下界到开区间上界", () => {
  const upper = BID_REFRESH_COALESCE_MILLIS + BID_REFRESH_JITTER_MILLIS;
  expect([BID_REFRESH_COALESCE_MILLIS, upper]).toEqual([100, 250]);
  // 样本 0 取基础窗口，样本趋近 1 仍小于上界。
  expect(coalesceWindowMillis(0)).toBe(100);
  expect(coalesceWindowMillis(0.5)).toBe(175);
  expect(coalesceWindowMillis(1 - Number.EPSILON)).toBe(249);
  // 随机源越界或给出非有限值时也不越出窗口。
  expect(coalesceWindowMillis(1)).toBe(249);
  expect(coalesceWindowMillis(-0.25)).toBe(100);
  expect(coalesceWindowMillis(Number.NaN)).toBe(100);
  expect(coalesceWindowMillis(Number.POSITIVE_INFINITY)).toBe(100);
  for (let step = 0; step < 1_000; step += 1) {
    const window = coalesceWindowMillis(step / 1_000);
    expect(window).toBeGreaterThanOrEqual(100);
    expect(window).toBeLessThan(upper);
  }
});

test("关闭期间的场次通知在重新启用后不再补排重读", async () => {
  let restarts = 0;
  const enabled = createCell(true);
  const refresh = createPublicBidRefresh();
  overrideContext(PublicBidRefreshContext, refresh);
  const dispose = createRoot((rootDispose) => {
    useBidRefresh(
      {
        state: () => "ready",
        restart: () => {
          restarts += 1;
        },
      } as unknown as Parameters<typeof useBidRefresh>[0],
      () => enabled(),
      () => "auction-1",
    );
    return rootDispose;
  });
  cleanupAfterTest(dispose);
  flush();
  enabled.set(false);
  flush();
  refresh.notify("auction-1", [LOT_ID]);
  flush();
  enabled.set(true);
  flush();
  await Bun.sleep(BID_REFRESH_COALESCE_MILLIS + BID_REFRESH_JITTER_MILLIS + 50);
  expect(restarts).toBe(0);
});
