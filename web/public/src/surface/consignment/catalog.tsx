// 寄售公开目录、自定义列、表头排序、数据列表与独立分页。

import type { ListingSummaryV2 } from "@auction/contracts/dto/public/consignment/listing-v2";
import { MAX_PUBLIC_PAGE_SIZE } from "@auction/contracts/dto/public/pagination";
import { createCell } from "@auction/web-shared/reactive/cell";
import { createValueMemo } from "@auction/web-shared/reactive/memo";
import { createTaskResource } from "@auction/web-shared/reactive/resource";
import { createKeySelector } from "@auction/web-shared/reactive/selector";
import { Link } from "@auction/web-shared/router";
import { AsyncState } from "@auction/web-shared/ui/components/async-state";
import { Pager } from "@auction/web-shared/ui/components/pager";
import { TableColumns } from "@auction/web-shared/ui/components/table-columns";
import { TruncatedText } from "@auction/web-shared/ui/components/truncated-text";
import { t } from "@auction/web-shared/ui/i18n";
import type { JSX } from "@solidjs/web";
import { createEffect, For, Match, Show, Switch } from "solid-js";

import type { ConsignmentCatalogSort } from "../../api/consignment-catalog";
import { fetchConsignmentCatalogV2 } from "../../api/consignment-orders";
import { useClearFiltersWithFocus } from "../filter-focus";
import { PUBLIC_PAGE_SIZES } from "../pagination";
import { publicOffsetLastPage } from "../pagination/parameters";
import { commitScopedPublicPageSize, storedPublicPageSize } from "../pagination/preferences";
import { normalizedWorldQuery, usePublicQueryState } from "../query";
import { updatePublicQueryPairs } from "../query/location";
import { consignmentEnabled, useConsignmentCapability } from "./capability";
import {
  ariaSortValue,
  buildCatalogRowPresentation,
  isInteractiveTarget,
  modeBadgeClass,
  nextCatalogSort,
  OFFERS_BADGE_CLASS,
  sortArrowDirection,
} from "./catalog-model";
import {
  ConsignmentColumnsMenu,
  type ConsignmentColumnVisibility,
  consignmentColumnsLoad,
  consignmentColumnVisible,
  consignmentVisibleWidths,
} from "./columns";
import {
  CONSIGNMENT_FILTER_FOCUS_IDS,
  DEFAULT_CONSIGNMENT_QUERY,
  Filters,
  hasActiveConsignmentFilters,
  useConsignmentCatalogQuery,
} from "./filters";
import { ConsignmentPreviewDrawer, PreviewEyeIcon } from "./preview-drawer";
import { createPreviewFocusOrigin, findNameLink } from "./preview-focus";
import {
  ConsignmentCapabilityGate,
  ConsignmentListEmpty,
  ConsignmentReadNotice,
} from "./read-view";
import { useConsignmentRefresh } from "./refresh";

function ListingTable(props: {
  readonly items: readonly ListingSummaryV2[];
  readonly visibility: ConsignmentColumnVisibility;
  readonly sort: ConsignmentCatalogSort;
  readonly activeListingId: string | null;
  readonly onSort: (sort: ConsignmentCatalogSort) => void;
  readonly onPreview: (listing: ListingSummaryV2, origin: HTMLElement | null) => void;
}): JSX.Element {
  const widths = createValueMemo(() => consignmentVisibleWidths(props.visibility));
  const isActiveRow = createKeySelector(() => props.activeListingId);
  const levelDirection = createValueMemo(() => sortArrowDirection(props.sort, "level"));
  const priceDirection = createValueMemo(() => sortArrowDirection(props.sort, "price"));

  return (
    <div class="ui-table-wrap public-consignment-catalog__table-wrap">
      <table
        class="ui-table ui-table--sticky-head ui-card-table ui-card-table--compact ui-card-table--cols-2 public-consignment-catalog__table"
        aria-label={t("consignment-catalog")}
      >
        <TableColumns layout="public-consignment-catalog" widths={widths()} />
        <thead>
          <tr>
            <th
              scope="col"
              hidden={!consignmentColumnVisible(props.visibility, "item")}
              title={t("catalog-item")}
            >
              {t("catalog-item")}
            </th>
            <th
              scope="col"
              hidden={!consignmentColumnVisible(props.visibility, "category")}
              title={t("consignment-category")}
            >
              {t("consignment-category")}
            </th>
            <th
              scope="col"
              hidden={!consignmentColumnVisible(props.visibility, "level")}
              aria-sort={ariaSortValue(levelDirection())}
              class="ui-table__num public-consignment-catalog__number"
            >
              <button
                type="button"
                class="ui-table__sort"
                onClick={() => props.onSort(nextCatalogSort(props.sort, "level"))}
              >
                <span title={t("catalog-level")}>{t("catalog-level")}</span>
              </button>
            </th>
            <th
              scope="col"
              hidden={!consignmentColumnVisible(props.visibility, "world")}
              title={t("consignment-world")}
            >
              {t("consignment-world")}
            </th>
            <th
              scope="col"
              hidden={!consignmentColumnVisible(props.visibility, "mode")}
              title={t("consignment-mode")}
            >
              {t("consignment-mode")}
            </th>
            <th
              scope="col"
              hidden={!consignmentColumnVisible(props.visibility, "seller")}
              title={t("consignment-seller")}
            >
              {t("consignment-seller")}
            </th>
            <th
              scope="col"
              hidden={!consignmentColumnVisible(props.visibility, "price")}
              aria-sort={ariaSortValue(priceDirection())}
              class="ui-table__num public-consignment-catalog__number"
            >
              <button
                type="button"
                class="ui-table__sort"
                onClick={() => props.onSort(nextCatalogSort(props.sort, "price"))}
              >
                <span title={t("consignment-price")}>{t("consignment-price")}</span>
              </button>
            </th>
            <th
              scope="col"
              hidden={!consignmentColumnVisible(props.visibility, "status")}
              title={t("catalog-status")}
            >
              {t("catalog-status")}
            </th>
            <th
              scope="col"
              hidden={!consignmentColumnVisible(props.visibility, "actions")}
              class="ui-table__actions public-consignment-catalog__actions-head"
              title={t("catalog-actions")}
            >
              {t("catalog-actions")}
            </th>
          </tr>
        </thead>
        <tbody>
          <For each={props.items} keyed={(item) => item.listing_id}>
            {(item) => (
              <ListingRow
                listing={item()}
                visibility={props.visibility}
                active={isActiveRow(item().listing_id)}
                onPreview={props.onPreview}
              />
            )}
          </For>
        </tbody>
      </table>
    </div>
  );
}

function ListingRow(props: {
  readonly listing: ListingSummaryV2;
  readonly visibility: ConsignmentColumnVisibility;
  readonly active: boolean;
  readonly onPreview: (listing: ListingSummaryV2, origin: HTMLElement | null) => void;
}): JSX.Element {
  const view = createValueMemo(() => buildCatalogRowPresentation(props.listing));
  const allowOffers = createValueMemo(() => props.listing.allow_offers);
  const purchasable = createValueMemo(() => props.listing.purchasable);

  return (
    <tr
      class={
        props.active
          ? "public-consignment-catalog__row public-consignment-catalog__row--active"
          : "public-consignment-catalog__row"
      }
      onClick={(event) => {
        if (!isInteractiveTarget(event.target)) {
          // 整卡点击没有可聚焦的触发元素，记下行内名称链接，抽屉关闭后用它还焦。
          props.onPreview(props.listing, findNameLink(event.currentTarget));
        }
      }}
    >
      <td
        class="public-consignment-catalog__item"
        hidden={!consignmentColumnVisible(props.visibility, "item")}
        data-label={t("catalog-item")}
      >
        <div class="public-consignment-catalog__item-cell">
          <Link class="public-consignment-catalog__item-link" href={view().detailsHref}>
            <TruncatedText
              value={props.listing.name}
              className="ui-equipment-name"
              focusable={false}
              portal={true}
            />
          </Link>
          <Show when={view().notePreview}>
            {(note) => (
              <TruncatedText
                value={note().raw}
                display={note().compact}
                className="public-consignment-catalog__note"
                portal={true}
              />
            )}
          </Show>
        </div>
      </td>
      <td
        hidden={!consignmentColumnVisible(props.visibility, "category")}
        data-label={t("consignment-category")}
      >
        <TruncatedText value={view().categoryLabel} portal={true} />
      </td>
      <td
        class="ui-table__num public-consignment-catalog__number"
        hidden={!consignmentColumnVisible(props.visibility, "level")}
        data-label={t("catalog-level")}
      >
        {view().levelLabel}
      </td>
      <td
        hidden={!consignmentColumnVisible(props.visibility, "world")}
        data-label={t("consignment-world")}
      >
        {view().worldLabel}
      </td>
      <td
        hidden={!consignmentColumnVisible(props.visibility, "mode")}
        data-label={t("consignment-mode")}
      >
        <span title={view().modeLabel} class={modeBadgeClass(props.listing.mode)}>
          {view().modeLabel}
        </span>
      </td>
      <td
        hidden={!consignmentColumnVisible(props.visibility, "seller")}
        data-label={t("consignment-seller")}
      >
        <TruncatedText value={view().sellerLabel} portal={true} />
      </td>
      <td
        class="ui-table__num public-consignment-catalog__number public-consignment-catalog__price-cell"
        hidden={!consignmentColumnVisible(props.visibility, "price")}
        data-label={t("consignment-price")}
      >
        <span
          class="public-consignment-catalog__price-value"
          title={view().abbreviatedPrice ? view().fullPrice : undefined}
        >
          {view().priceLabel}
        </span>
      </td>
      <td
        class="public-consignment-catalog__status"
        hidden={!consignmentColumnVisible(props.visibility, "status")}
        data-label={t("catalog-status")}
      >
        <div class="public-consignment-catalog__status-cell">
          <div class="public-consignment-catalog__status-badges">
            <span class={view().stateBadgeClass} title={view().stateLabel}>
              {view().stateLabel}
            </span>
            <Show when={allowOffers()}>
              <span class={OFFERS_BADGE_CLASS} title={t("consignment-offers-enabled-badge")}>
                {t("consignment-offers-enabled-badge")}
              </span>
            </Show>
          </div>
          <Show when={view().noticeText}>
            {(notice) => (
              <TruncatedText
                value={notice()}
                className={
                  props.listing.mode === "direct"
                    ? "public-consignment-catalog__notice public-consignment-catalog__notice--fixed"
                    : "public-consignment-catalog__notice"
                }
                portal={true}
              />
            )}
          </Show>
        </div>
      </td>
      <td
        class="ui-table__actions public-consignment-catalog__actions-cell"
        hidden={!consignmentColumnVisible(props.visibility, "actions")}
        data-label={t("catalog-actions")}
      >
        <div class="public-consignment-catalog__row-actions">
          <button
            class="ui-button ui-button--icon ui-button--sm public-consignment-catalog__preview"
            type="button"
            aria-haspopup="dialog"
            aria-pressed={props.active ? "true" : "false"}
            aria-label={`${t("consignment-preview-action")} (${props.listing.name})`}
            title={t("consignment-preview-action")}
            onClick={(event) => {
              event.stopPropagation?.();
              props.onPreview(props.listing, null);
            }}
          >
            <PreviewEyeIcon />
          </button>
          <Link
            class="ui-button ui-button--sm public-consignment-catalog__action"
            href={view().detailsHref}
          >
            {t("catalog-view")}
          </Link>
          <Show when={purchasable()}>
            <Link
              class="ui-button ui-button--sm ui-button--primary public-consignment-catalog__action"
              href={view().purchaseHref}
            >
              {t("consignment-purchase-action")}
            </Link>
          </Show>
        </div>
      </td>
    </tr>
  );
}

/** 寄售公开目录；资源结果只供原请求的筛选快照使用。 */
export function ConsignmentCatalog(): JSX.Element {
  const capability = useConsignmentCapability();
  const enabled = createValueMemo(() => consignmentEnabled(capability()));
  const location = useConsignmentCatalogQuery();
  // 世界归外壳的 world 键管理：缺省与非法值都是全部世界，与拍卖列表一致。
  const shellQuery = usePublicQueryState();
  const world = createValueMemo(() => normalizedWorldQuery(shellQuery.state().world));
  const visibility = createCell(consignmentColumnsLoad());
  const query = createValueMemo(() => {
    const selected = location.state();
    return typeof selected === "string" ? null : selected;
  });
  const rejected = () => {
    const selected = location.state();
    return typeof selected === "string" ? selected : null;
  };
  const request = createValueMemo(() => {
    const selected = query();
    return enabled() && selected !== null ? { query: { ...selected, world: world() } } : null;
  });
  const listings = createTaskResource(request, async (requested, context) =>
    requested === null
      ? null
      : { requested, result: await fetchConsignmentCatalogV2(requested.query, context.signal) },
  );
  const refresh = () => {
    capability.refresh();
    if (enabled() && query() !== null) listings.restart();
  };
  useConsignmentRefresh(enabled, refresh);

  const defaultWithStoredSize = () => {
    const current = query();
    return {
      ...DEFAULT_CONSIGNMENT_QUERY,
      pageSize: current?.pageSize ?? storedPublicPageSize("consignment-catalog"),
    };
  };
  const clearFilters = () => location.replace(defaultWithStoredSize());
  // 空态是否由筛选造成：排序只改次序、不会让结果变空，所以不计入。
  const hasFilterConditions = createValueMemo(() => {
    const current = query();
    return (
      current !== null &&
      hasActiveConsignmentFilters({ ...current, sort: DEFAULT_CONSIGNMENT_QUERY.sort }, world())
    );
  });
  const clearAll = () => {
    location.replace(defaultWithStoredSize());
    if (world() !== null) {
      try {
        updatePublicQueryPairs(shellQuery.state, ["world", "consignment_page"], [], "replace");
      } catch {
        // 独立挂载测试或无完整外壳上下文时安全降级，寄售自身筛选已重置。
      }
    }
  };
  const clearAllWithFocus = useClearFiltersWithFocus(CONSIGNMENT_FILTER_FOCUS_IDS, clearAll);
  const currentResult = () => {
    const loaded = listings();
    return loaded?.requested === request() ? loaded.result : null;
  };
  const currentPage = createValueMemo(() => {
    const result = currentResult();
    return result?.ok ? result.value : null;
  });
  const previewTarget = createCell<ListingSummaryV2 | null>(null);
  // 整卡点击打开预览时记下行内名称链接，抽屉关闭后按需还焦。
  const previewFocus = createPreviewFocusOrigin();
  const closePreview = () => {
    previewTarget.set(null);
    previewFocus.restore();
  };
  createEffect(
    () => request(),
    () => {
      previewTarget.set(null);
    },
  );
  const activePreview = createValueMemo(() => {
    const target = previewTarget();
    if (target === null) return null;
    const items = currentPage()?.items ?? [];
    return items.find((item) => item.listing_id === target.listing_id) ?? target;
  });

  return (
    <section class="public-consignment-catalog" aria-label={t("consignment-catalog")}>
      <ConsignmentCapabilityGate capability={capability()} onRetry={() => capability.refresh()}>
        <Filters
          query={query()}
          rejected={rejected()}
          registrationReady={capability()?.kind === "ready"}
          total={currentPage()?.total ?? null}
          toolbarEnd={<ConsignmentColumnsMenu visibility={visibility} />}
          onApply={(next) => location.push(next)}
          onReject={(field) => location.state.set(field)}
          onClearAll={clearAllWithFocus}
        />
        <Switch fallback={<AsyncState kind="loading" title={t("data-loading")} detail="" />}>
          <Match when={query() === null}>
            <ConsignmentReadNotice error={{ kind: "invalid-query" }} onRetry={clearFilters} />
          </Match>
          <Match when={currentResult()}>
            {(loaded) => {
              const page = () => {
                const result = loaded();
                return result.ok ? result.value : null;
              };
              const failure = () => {
                const result = loaded();
                return result.ok ? null : result.error;
              };
              return (
                <>
                  <Show when={failure()}>
                    {(error) => (
                      <ConsignmentReadNotice
                        error={error()}
                        onRetry={() => {
                          if (error().kind === "invalid-query") {
                            clearFilters();
                            listings.restart();
                          } else refresh();
                        }}
                      />
                    )}
                  </Show>
                  <Show when={page()}>
                    {(value) => (
                      <>
                        <Show
                          when={value().items.length > 0}
                          fallback={
                            <ConsignmentListEmpty
                              noneTitle={t("consignment-empty-unfiltered")}
                              filteredTitle={t("consignment-empty")}
                              onClearFilters={hasFilterConditions() ? clearAllWithFocus : null}
                            />
                          }
                        >
                          <ListingTable
                            items={value().items}
                            visibility={visibility()}
                            sort={query()?.sort ?? DEFAULT_CONSIGNMENT_QUERY.sort}
                            activeListingId={activePreview()?.listing_id ?? null}
                            onSort={(sort) => {
                              const current = query();
                              if (current !== null) location.push({ ...current, sort, page: 1 });
                            }}
                            onPreview={(item, origin) => {
                              previewFocus.remember(origin);
                              previewTarget.set(item);
                            }}
                          />
                        </Show>
                        <Show when={value().total > 0}>
                          <CatalogPager
                            page={value().page}
                            pageSize={value().page_size}
                            total={value().total}
                            onPage={(page) => {
                              const current = query();
                              if (current !== null) location.push({ ...current, page });
                            }}
                            onSize={(pageSize) => {
                              const current = query();
                              if (current === null) return false;
                              return commitScopedPublicPageSize(
                                pageSize,
                                current.pageSize,
                                "consignment_page_size",
                                "consignment-catalog",
                                (size) => location.push({ ...current, page: 1, pageSize: size }),
                              );
                            }}
                          />
                        </Show>
                      </>
                    )}
                  </Show>
                </>
              );
            }}
          </Match>
        </Switch>
        <Show when={activePreview()}>
          {(item) => (
            <ConsignmentPreviewDrawer
              summary={item()}
              items={currentPage()?.items ?? []}
              onSelect={(next) => previewTarget.set(next)}
              onClose={closePreview}
            />
          )}
        </Show>
      </ConsignmentCapabilityGate>
    </section>
  );
}

function CatalogPager(props: {
  readonly page: number;
  readonly pageSize: number;
  readonly total: number;
  readonly onPage: (page: number) => void;
  readonly onSize: (size: number) => boolean;
}): JSX.Element {
  // PublicPager 的页长回调写入拍卖 URL 和偏好。直接复用同一底层控件，保持寄售查询独立。
  return (
    <Pager
      pageLevel
      page={props.page}
      pageSize={props.pageSize}
      total={props.total}
      maxPage={publicOffsetLastPage(props.pageSize)}
      label={t("consignment-catalog")}
      previousLabel={t("catalog-previous")}
      status={(value) => t("catalog-page", { page: value[0], pages: value[1] })}
      nextLabel={t("catalog-next")}
      jumpLabel={t("pagination-jump")}
      jumpButtonLabel={t("catalog-page-go")}
      rangeSummary={(value) =>
        t("pagination-range", {
          start: String(value[0]),
          end: String(value[1]),
          total: String(value[2]),
        })
      }
      pageSizeOptions={PUBLIC_PAGE_SIZES}
      pageSizeLabel={t("pagination-size")}
      pageSizeOptionLabel={(count) => t("pagination-size-option", { count: String(count) })}
      maxPageSize={MAX_PUBLIC_PAGE_SIZE}
      allowCustomPageSize={true}
      pageSizeCustomLabel={t("pagination-custom")}
      pageSizeApplyLabel={t("pagination-apply")}
      pageSizeInvalidLabel={t("pagination-size-limit", { maximum: String(MAX_PUBLIC_PAGE_SIZE) })}
      onPageChange={props.onPage}
      // 合法空页保留原 URL 和空态，分页仍可手动跳回有条目的页。
      onPageClamp={() => true}
      onPageSizeChange={props.onSize}
    />
  );
}
