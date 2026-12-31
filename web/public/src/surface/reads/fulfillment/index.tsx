// 公开履约进度页：按已结算场次逐件显示结算后的流程状态（流拍寄回、COD 付款与退回、异世界
// 交付、卖家货款与成交撤销）。
//
// 状态由服务端闭集给出，本页只把状态映射为文案与语气样式，不重建判定；付款期限与 COD 退回
// 次数只在服务端给出时显示。目录门禁与请求身份绑定沿用竞价日志页。重读失败时缓存层回退的
// 旧快照会连同其确认时刻一起提示，不把旧状态当作当前结果静默显示。
//
// 页面里没有世界下拉框，世界由页面顶部的世界按钮组（WorldTabs）切换并写入
// 地址栏，`world` 缺省表示全部世界；期次下拉框与场次标题合并在标题区。

import { WORLDS } from "@auction/contracts/dto/world";
import { createRefMemo, createValueMemo } from "@auction/web-shared/reactive/memo";
import { createTaskResource } from "@auction/web-shared/reactive/resource";
import { err, type Result } from "@auction/web-shared/result";
import { rustTrim } from "@auction/web-shared/text";
import { AsyncState } from "@auction/web-shared/ui/components/async-state";
import { PageHeader } from "@auction/web-shared/ui/components/page-header";
import { t } from "@auction/web-shared/ui/i18n";
import type { JSX } from "@solidjs/web";
import { Match, Show, Switch, useContext } from "solid-js";

import type { FulfillmentRead } from "../../../api/fulfillment";
import { fetchFulfillmentPage } from "../../../api/fulfillment";
import { PublicRefreshGenerationContext, refreshPublicReads } from "../../board/refresh";
import { worldLabel } from "../../board/world";
import {
  LotDetailLookupContext,
  LotDetailLookupHost,
  useLotDetailLookup,
} from "../../catalog/detail/lookup";
import { formatAuctionTime } from "../../catalog/presentation";
import { useClearFiltersWithFocus } from "../../filter-focus";
import { useContentLoading } from "../../loading";
import { publicPageMatches, updatePublicPage, updatePublicPageSize } from "../../pagination";
import { usePublicPageBounds } from "../../pagination/bounds";
import { MAX_FULFILLMENT_PAGE_SIZE } from "../../pagination/constants";
import { usePublicQueryState } from "../../query";
import { readPublicQueryForState } from "../../query/location";
import { usePageRouteGuard } from "../../query/route-page";
import { roundReadWorldScope } from "../../query/world-scope";
import { useReadRoundDirectory } from "../bid-log/directory";
import { useLotFilterDraft } from "../bid-log/lots";
import { createScopeSelection, sameScopeSelection } from "../bid-log/scope-selection";
import { RoundWorldFilter } from "../bid-log/world-filter";
import { InvalidReadAuction } from "../invalid-auction";
import { LOT_FILTER_WRITE_DEBOUNCE_MILLIS, LotFilterToolbar } from "../lot-filter";
import { type RoundOptionGroup, RoundSelect } from "../round-select";
import type {
  FulfillmentBodyState,
  FulfillmentProgressSnapshot,
  FulfillmentRequest,
} from "./model";
import { orderFulfillmentAuctionDirectory } from "./model";
import { FulfillmentTable } from "./table";

export function Fulfillment(): JSX.Element {
  // 世界/场次/页码/lot 筛选与地址栏双向同步，键与竞价日志共用。
  const queryState = usePublicQueryState();
  const queryStateSignal = queryState.state;
  const refreshGeneration = useContext(PublicRefreshGenerationContext);
  const routeStillOnPage = usePageRouteGuard("Fulfillment");
  const worldScope = createValueMemo(() => roundReadWorldScope(queryStateSignal()));
  // 世界范围与本次选择的序号一起变化；目录资源只依赖这一个值，避免“新范围 + 旧代际”
  // 先启动一轮读取再被下一轮取消。
  const scopeSelection = createScopeSelection(worldScope);
  const pageNumber = createValueMemo(() => queryStateSignal().page);
  // 接口每页最多 100 件；纠偏、请求与分页器共用实际页长。
  const pageSize = createValueMemo(() =>
    Math.min(queryStateSignal().pageSize, MAX_FULFILLMENT_PAGE_SIZE),
  );
  const bounds = usePublicPageBounds(queryStateSignal, "Fulfillment", (query) =>
    query.invalidWorld !== null || query.auction.kind !== "selected"
      ? []
      : [["page", Math.min(query.pageSize, MAX_FULFILLMENT_PAGE_SIZE)]],
  );
  const lot = useLotFilterDraft(queryStateSignal, "Fulfillment", LOT_FILTER_WRITE_DEBOUNCE_MILLIS);
  const clearLotFilter = useClearFiltersWithFocus(["public-fulfillment-filter"], () => lot.clear());
  const lotFilter = lot.appliedLot;
  const rounds = useReadRoundDirectory(
    "fulfillment",
    scopeSelection,
    refreshGeneration,
    queryStateSignal,
    routeStillOnPage,
    orderFulfillmentAuctionDirectory,
  );
  const auctionOptions = rounds.options;
  const selectedAuction = rounds.selected;
  const selectedAuctionId = () => selectedAuction()?.id ?? "";
  const auctionGroups = createValueMemo((): readonly RoundOptionGroup[] => {
    if (worldScope() !== "all") {
      return [];
    }
    const options = auctionOptions();
    const groups: RoundOptionGroup[] = [];
    for (const world of WORLDS) {
      const auctionsForWorld = options.filter((auction) => auction.world_id === world);
      if (auctionsForWorld.length > 0) {
        groups.push({ world, auctions: auctionsForWorld });
      }
    }
    return groups;
  });

  const readRequest = createValueMemo(() => {
    const auction = rounds.readable();
    if (auction === null || bounds.blocked("page") || !lot.appliedValid()) {
      return null;
    }
    const request: FulfillmentRequest = [
      auction.id,
      scopeSelection(),
      auction.world,
      rustTrim(lotFilter()) || null,
      pageNumber(),
      pageSize(),
    ];
    return { request, generation: auction.generation };
  });
  const progress = createTaskResource(
    readRequest,
    async (dependencies, context): Promise<FulfillmentProgressSnapshot | null> => {
      if (
        dependencies === null ||
        !routeStillOnPage() ||
        roundReadWorldScope(readPublicQueryForState(queryStateSignal)) !==
          dependencies.request[1].scope
      ) {
        return null;
      }
      const [auctionId, , world, lotId, page, size] = dependencies.request;
      let result: Result<FulfillmentRead, string>;
      try {
        result = await fetchFulfillmentPage(auctionId, world, lotId, page, size, context.signal);
      } catch {
        // 读取抛出时按稳定失败收尾；否则任务停在 stopped，页面会永久显示加载中。
        result = err("network_error");
      }
      return context.alive() ? { request: dependencies.request, result } : null;
    },
  );

  const currentResult = createRefMemo((): Result<FulfillmentRead | null, string> | null => {
    const snapshot = progress();
    if (
      snapshot === null ||
      snapshot === undefined ||
      !lot.appliedValid() ||
      bounds.blocked("page")
    ) {
      return null;
    }
    const [auctionId, selection, world, requestLot, page, size] = snapshot.request;
    const selected = selectedAuction();
    if (
      selected === null ||
      auctionId !== selectedAuctionId() ||
      !sameScopeSelection(selection, scopeSelection()) ||
      world !== selected.world_id ||
      (requestLot ?? "") !== rustTrim(lotFilter()) ||
      page !== pageNumber() ||
      size !== pageSize()
    ) {
      return null;
    }
    return snapshot.result;
  });

  // 目录或当前查询还没有结果时由顶栏提示加载，正文留空。
  const body = createRefMemo((): FulfillmentBodyState => {
    if (worldScope() === null) return { kind: "invalid-filter" };
    if (rounds.invalidAuction()) return { kind: "invalid-auction" };
    const progressResult = currentResult();
    // 场次纠偏写址被拒时同样给出错误与重试，不留空白正文。
    if (
      bounds.failed("page") ||
      rounds.failed() ||
      rounds.correctionFailed() ||
      progressResult?.ok === false
    ) {
      return { kind: "error" };
    }
    if (rounds.empty()) {
      return { kind: "empty-auctions" };
    }
    if (!lot.appliedValid()) {
      return { kind: "invalid-filter" };
    }
    if (
      progressResult?.ok === true &&
      progressResult.value !== null &&
      publicPageMatches(
        progressResult.value.page.page,
        progressResult.value.page.page_size,
        pageNumber(),
        pageSize(),
      )
    ) {
      return { kind: "table", read: progressResult.value };
    }
    return { kind: "loading" };
  });
  const tableRead = createRefMemo((): FulfillmentRead | null => {
    const current = body();
    return current.kind === "table" ? current.read : null;
  });
  const loading = createValueMemo(() => body().kind === "loading");
  useContentLoading(loading);

  const lookup = useLotDetailLookup();

  return (
    <LotDetailLookupContext value={lookup}>
      <section class="public-fulfillment" aria-label={t("page-fulfillment-title")}>
        <PageHeader hidden={true} title={t("page-fulfillment-title")} />
        <RoundWorldFilter state={queryStateSignal} routeStillOnPage={routeStillOnPage} />
        <div class="public-fulfillment__heading">
          <div class="public-fulfillment__round">
            {/* 目录确认为空时没有可选场次，下拉框只会是一个空的禁用控件，不渲染；选项按需加载，
                故以目录的“确认为空”而不是选项数量判断。 */}
            <Show when={!rounds.empty()}>
              <RoundSelect
                id="public-fulfillment-round"
                class="ui-input ui-input--select ui-input--sm public-fulfillment__round-select"
                label={t("common-round")}
                selectedId={selectedAuctionId()}
                options={auctionOptions()}
                groups={auctionGroups()}
                grouped={worldScope() === "all"}
                invalid={rounds.invalidAuction()}
                optionLabel={(number) => t("common-round-short", { number })}
                onLoad={rounds.loadOptions}
                onChoose={rounds.choose}
              />
            </Show>
            <Show when={rounds.optionsFailed()}>
              <button type="button" onClick={() => refreshPublicReads(refreshGeneration)}>
                {t("data-retry")}
              </button>
            </Show>
            <Show when={selectedAuction()}>
              {(auction) => (
                <>
                  <span class="public-fulfillment__round-detail">
                    {t("common-world-value", { world: worldLabel(auction().world_id) })}
                  </span>
                  <Show when={auction().settled_at !== null && auction().settled_at !== undefined}>
                    <span class="public-fulfillment__round-detail">
                      {t("fulfillment-settled-at", {
                        date: formatAuctionTime(auction().settled_at ?? ""),
                      })}
                    </span>
                  </Show>
                </>
              )}
            </Show>
          </div>
          <LotFilterToolbar
            id="public-fulfillment-filter"
            errorId="public-fulfillment-filter-error"
            class="public-fulfillment__toolbar"
            errorClass="public-fulfillment__toolbar-error"
            lot={lot}
            disabled={worldScope() === null}
            label={t("lot-filter-label")}
            placeholder={t("lot-filter-placeholder")}
            clearLabel={t("lot-filter-clear")}
            invalidLabel={t("lot-filter-invalid")}
            onClear={clearLotFilter}
          />
        </div>
        <Switch fallback={null}>
          <Match when={body().kind === "invalid-auction"}>
            <InvalidReadAuction onRecover={rounds.clearSelection} />
          </Match>
          <Match when={body().kind === "error"}>
            {/* 与看板错误重试同一入口：先使读缓存过期再推进代号，TTL 内的条目也会回到服务端。 */}
            <AsyncState
              kind="error"
              title={t("data-error")}
              retry={{
                label: t("data-retry"),
                onRetry: () =>
                  bounds.failed("page") ? bounds.retry() : refreshPublicReads(refreshGeneration),
              }}
            />
          </Match>
          <Match when={body().kind === "empty-auctions"}>
            <AsyncState kind="empty" title={t("fulfillment-empty-auctions")} />
          </Match>
          <Match when={tableRead()}>
            {(read) => (
              <>
                {/* 重读遇到网络失败或服务暂时繁忙时，缓存层回退旧快照：标明它的确认时刻。
                            播报区域随表格常驻、只更新内容，读屏才会可靠朗读首次出现的提示。 */}
                <div
                  class="public-fulfillment__stale-region"
                  role="status"
                  aria-live="polite"
                  aria-atomic="true"
                >
                  <Show when={read().staleSince !== null}>
                    <p class="public-fulfillment__stale">
                      {t("fulfillment-stale", {
                        time: formatAuctionTime(read().staleSince ?? ""),
                      })}
                    </p>
                  </Show>
                </div>
                <FulfillmentTable
                  page={read().page}
                  currentPage={pageNumber()}
                  lotFilter={lotFilter()}
                  onClearFilter={clearLotFilter}
                  onPageChange={(nextPage) => updatePublicPage(queryStateSignal, nextPage, "push")}
                  onPageClamp={(nextPage) =>
                    routeStillOnPage() && updatePublicPage(queryStateSignal, nextPage, "replace")
                  }
                  onPageSizeChange={(size) => updatePublicPageSize(queryStateSignal, size)}
                />
              </>
            )}
          </Match>
        </Switch>
        {/* 抽屉宿主在进度读取分支之外：翻页、筛选或后台重读替换表格时，已打开的详情不被卸载。 */}
        <LotDetailLookupHost lookup={lookup} />
      </section>
    </LotDetailLookupContext>
  );
}
