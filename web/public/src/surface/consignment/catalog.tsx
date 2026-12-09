// 寄售公开目录、自定义列、表头排序、数据列表与独立分页。

import type {
  ListingSummaryV2,
  PublicListingStateV2,
} from "@auction/contracts/dto/public/consignment/listing-v2";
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
import { formatCreditAmount, formatCreditAmountFull } from "@auction/web-shared/ui/format";
import { t } from "@auction/web-shared/ui/i18n";
import type { JSX } from "@solidjs/web";
import { createEffect, For, Match, Show, Switch } from "solid-js";

import type { ConsignmentCatalogSort } from "../../api/consignment-catalog";
import { fetchConsignmentCatalogV2 } from "../../api/consignment-orders";
import { catalogCategoryKey, catalogCategoryLabel } from "../catalog/presentation";
import { PUBLIC_PAGE_SIZES } from "../pagination";
import { publicOffsetLastPage } from "../pagination/parameters";
import { normalizedWorldQuery, usePublicQueryState } from "../query";
import { updatePublicQueryPairs } from "../query/location";
import { consignmentEnabled, useConsignmentCapability } from "./capability";
import {
  ConsignmentColumnsMenu,
  type ConsignmentColumnVisibility,
  consignmentColumnsLoad,
  consignmentColumnVisible,
  consignmentVisibleWidths,
} from "./columns";
import {
  consignmentWorldLabel,
  DEFAULT_CONSIGNMENT_QUERY,
  Filters,
  hasActiveConsignmentFilters,
  useConsignmentCatalogQuery,
} from "./filters";
import { listingModeKey } from "./labels";
import { purchaseHref } from "./order-labels";
import { ConsignmentPreviewDrawer, PreviewEyeIcon } from "./preview-drawer";
import {
  ConsignmentCapabilityGate,
  ConsignmentEmpty,
  ConsignmentReadNotice,
  consignmentLevelLabel,
  publicListingStateLabel,
} from "./read-view";
import { useConsignmentRefresh } from "./refresh";

function sortArrowDirection(
  sort: ConsignmentCatalogSort,
  field: "level" | "price",
): "asc" | "desc" | "none" {
  if (field === "level") {
    if (sort === "level_asc") return "asc";
    if (sort === "level_desc") return "desc";
    return "none";
  }
  if (sort === "price_asc") return "asc";
  if (sort === "price_desc") return "desc";
  return "none";
}

function ariaSortValue(direction: "asc" | "desc" | "none"): "ascending" | "descending" | "none" {
  if (direction === "asc") return "ascending";
  if (direction === "desc") return "descending";
  return "none";
}

function SortArrowIcon(props: { readonly direction: "asc" | "desc" | "none" }): JSX.Element {
  return (
    <svg
      class={
        props.direction === "none"
          ? "public-consignment-catalog__sort-icon"
          : "public-consignment-catalog__sort-icon public-consignment-catalog__sort-icon--active"
      }
      viewBox="0 0 16 16"
      fill="none"
      stroke="currentColor"
      stroke-width="1.5"
      stroke-linecap="round"
      stroke-linejoin="round"
      aria-hidden="true"
    >
      <Show when={props.direction === "asc"}>
        <path d="M8 12V4M4.5 7.5 8 4l3.5 3.5" />
      </Show>
      <Show when={props.direction === "desc"}>
        <path d="M8 4v8M4.5 8.5 8 12l3.5-3.5" />
      </Show>
      <Show when={props.direction === "none"}>
        <path d="M5.5 6 8 3.5 10.5 6M5.5 10 8 12.5 10.5 10" />
      </Show>
    </svg>
  );
}

function stateBadgeClass(state: PublicListingStateV2): string {
  switch (state) {
    case "available":
      return "public-consignment-badge public-consignment-badge--available public-consignment-badge--live";
    case "awaiting_deposit":
      return "public-consignment-badge public-consignment-badge--awaiting-deposit";
    case "displayed":
      return "public-consignment-badge public-consignment-badge--displayed";
    default:
      return "public-consignment-badge";
  }
}

function isInteractiveTarget(target: EventTarget | null): boolean {
  if (target === null || typeof target !== "object") return false;
  if ("closest" in target && typeof target.closest === "function") {
    return target.closest("a, button, input, select, textarea") !== null;
  }
  return false;
}

function ListingTable(props: {
  readonly items: readonly ListingSummaryV2[];
  readonly visibility: ConsignmentColumnVisibility;
  readonly sort: ConsignmentCatalogSort;
  readonly activeListingId: string | null;
  readonly onSort: (sort: ConsignmentCatalogSort) => void;
  readonly onPreview: (listing: ListingSummaryV2) => void;
}): JSX.Element {
  const widths = createValueMemo(() => consignmentVisibleWidths(props.visibility));
  const isActiveRow = createKeySelector(() => props.activeListingId);
  const levelDirection = createValueMemo(() => sortArrowDirection(props.sort, "level"));
  const priceDirection = createValueMemo(() => sortArrowDirection(props.sort, "price"));

  return (
    <div class="public-consignment-catalog__table-wrap">
      <table class="public-consignment-catalog__table" aria-label={t("consignment-catalog")}>
        <TableColumns layout="public-consignment-catalog" widths={widths()} />
        <thead>
          <tr>
            <th scope="col" hidden={!consignmentColumnVisible(props.visibility, "item")}>
              {t("catalog-item")}
            </th>
            <th scope="col" hidden={!consignmentColumnVisible(props.visibility, "category")}>
              {t("consignment-category")}
            </th>
            <th
              scope="col"
              hidden={!consignmentColumnVisible(props.visibility, "level")}
              aria-sort={ariaSortValue(levelDirection())}
              class="public-consignment-catalog__number"
            >
              <button
                type="button"
                class="public-consignment-catalog__sort-btn public-consignment-catalog__sort-btn--number"
                onClick={() =>
                  props.onSort(props.sort === "level_desc" ? "level_asc" : "level_desc")
                }
              >
                <span>{t("catalog-level")}</span>
                <SortArrowIcon direction={levelDirection()} />
              </button>
            </th>
            <th scope="col" hidden={!consignmentColumnVisible(props.visibility, "world")}>
              {t("consignment-world")}
            </th>
            <th scope="col" hidden={!consignmentColumnVisible(props.visibility, "mode")}>
              {t("consignment-mode")}
            </th>
            <th scope="col" hidden={!consignmentColumnVisible(props.visibility, "seller")}>
              {t("consignment-seller")}
            </th>
            <th
              scope="col"
              hidden={!consignmentColumnVisible(props.visibility, "price")}
              aria-sort={ariaSortValue(priceDirection())}
              class="public-consignment-catalog__number"
            >
              <button
                type="button"
                class="public-consignment-catalog__sort-btn public-consignment-catalog__sort-btn--number"
                onClick={() =>
                  props.onSort(props.sort === "price_asc" ? "price_desc" : "price_asc")
                }
              >
                <span>{t("consignment-price")}</span>
                <SortArrowIcon direction={priceDirection()} />
              </button>
            </th>
            <th scope="col" hidden={!consignmentColumnVisible(props.visibility, "status")}>
              {t("catalog-status")}
            </th>
            <th
              scope="col"
              hidden={!consignmentColumnVisible(props.visibility, "actions")}
              class="public-consignment-catalog__actions-head"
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
  readonly onPreview: (listing: ListingSummaryV2) => void;
}): JSX.Element {
  const detailsHref = createValueMemo(() => `/consignment/listings/${props.listing.listing_id}`);
  const notePreview = createValueMemo(() => {
    const raw = props.listing.note;
    if (raw === null) return null;
    const compact = raw.replace(/\s+/gu, " ").trim();
    return compact === "" ? null : { raw, compact };
  });
  const categoryLabel = createValueMemo(() =>
    catalogCategoryLabel(catalogCategoryKey(props.listing.category)),
  );
  const levelLabel = createValueMemo(() => consignmentLevelLabel(props.listing.level));
  const worldLabel = createValueMemo(() => consignmentWorldLabel(props.listing.world_id));
  const modeLabel = createValueMemo(() => t(listingModeKey(props.listing.mode)));
  const sellerLabel = createValueMemo(() =>
    props.listing.seller_verified
      ? props.listing.seller_name
      : `${props.listing.seller_name} · ${t("consignment-seller-unverified")}`,
  );
  const priceLabel = createValueMemo(() => formatCreditAmount(props.listing.price));
  const fullPrice = createValueMemo(() => formatCreditAmountFull(props.listing.price));
  const abbreviatedPrice = createValueMemo(() => priceLabel() !== `${fullPrice()}c`);
  const listingState = createValueMemo(() => props.listing.state);
  const stateLabel = createValueMemo(() => publicListingStateLabel(listingState()));
  const allowOffers = createValueMemo(() => props.listing.allow_offers);
  const noticeText = createValueMemo(() => {
    if (props.listing.mode === "direct") return t("consignment-direct-notice");
    if (props.listing.state === "awaiting_deposit") return t("consignment-deposit-notice");
    return null;
  });
  const purchasable = createValueMemo(() => props.listing.purchasable);
  const listingId = createValueMemo(() => props.listing.listing_id);

  return (
    <tr
      class={
        props.active
          ? "public-consignment-catalog__row public-consignment-catalog__row--active"
          : "public-consignment-catalog__row"
      }
      onClick={(event) => {
        if (!isInteractiveTarget(event.target)) {
          props.onPreview(props.listing);
        }
      }}
    >
      <td
        class="public-consignment-catalog__item"
        hidden={!consignmentColumnVisible(props.visibility, "item")}
        data-label={t("catalog-item")}
      >
        <div class="public-consignment-catalog__item-cell">
          <Link class="public-consignment-catalog__item-link" href={detailsHref()}>
            <TruncatedText
              value={props.listing.name}
              className="ui-equipment-name"
              focusable={false}
              portal={true}
            />
          </Link>
          <Show when={notePreview()}>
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
        <TruncatedText value={categoryLabel()} portal={true} />
      </td>
      <td
        class="public-consignment-catalog__number"
        hidden={!consignmentColumnVisible(props.visibility, "level")}
        data-label={t("catalog-level")}
      >
        {levelLabel()}
      </td>
      <td
        hidden={!consignmentColumnVisible(props.visibility, "world")}
        data-label={t("consignment-world")}
      >
        {worldLabel()}
      </td>
      <td
        hidden={!consignmentColumnVisible(props.visibility, "mode")}
        data-label={t("consignment-mode")}
      >
        <span
          class={
            props.listing.mode === "consigned"
              ? "public-consignment-mode-pill public-consignment-mode-pill--consigned"
              : "public-consignment-mode-pill public-consignment-mode-pill--direct"
          }
        >
          {modeLabel()}
        </span>
      </td>
      <td
        hidden={!consignmentColumnVisible(props.visibility, "seller")}
        data-label={t("consignment-seller")}
      >
        <TruncatedText value={sellerLabel()} portal={true} />
      </td>
      <td
        class="public-consignment-catalog__number public-consignment-catalog__price-cell"
        hidden={!consignmentColumnVisible(props.visibility, "price")}
        data-label={t("consignment-price")}
      >
        <span
          class="public-consignment-catalog__price-value"
          title={abbreviatedPrice() ? fullPrice() : undefined}
        >
          {priceLabel()}
        </span>
      </td>
      <td
        class="public-consignment-catalog__status"
        hidden={!consignmentColumnVisible(props.visibility, "status")}
        data-label={t("catalog-status")}
      >
        <div class="public-consignment-catalog__status-cell">
          <div class="public-consignment-catalog__status-badges">
            <span class={stateBadgeClass(listingState())}>{stateLabel()}</span>
            <Show when={allowOffers()}>
              <span class="public-consignment-badge public-consignment-badge--offers">
                {t("consignment-offers-enabled-badge")}
              </span>
            </Show>
          </div>
          <Show when={noticeText()}>
            {(notice) => (
              <TruncatedText
                value={notice()}
                className="public-consignment-catalog__notice"
                portal={true}
              />
            )}
          </Show>
        </div>
      </td>
      <td
        class="public-consignment-catalog__actions-cell"
        hidden={!consignmentColumnVisible(props.visibility, "actions")}
        data-label={t("catalog-actions")}
      >
        <div class="public-consignment-catalog__row-actions">
          <button
            class="public-consignment-catalog__preview"
            type="button"
            aria-haspopup="dialog"
            aria-pressed={props.active ? "true" : "false"}
            aria-label={`${t("catalog-view")} (${props.listing.name})`}
            title={t("catalog-view")}
            onClick={(event) => {
              event.stopPropagation?.();
              props.onPreview(props.listing);
            }}
          >
            <PreviewEyeIcon />
          </button>
          <Link class="public-consignment-catalog__action" href={detailsHref()}>
            {t("catalog-view")}
          </Link>
          <Show when={purchasable()}>
            <Link
              class="public-consignment-catalog__action public-consignment-catalog__action--primary"
              href={purchaseHref(listingId())}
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

  const clearFilters = () => location.replace(DEFAULT_CONSIGNMENT_QUERY);
  const clearAll = () => {
    location.replace(DEFAULT_CONSIGNMENT_QUERY);
    if (world() !== null) {
      try {
        updatePublicQueryPairs(shellQuery.state, ["world", "consignment_page"], [], "replace");
      } catch {
        // 独立挂载测试或无完整外壳上下文时安全降级，寄售自身筛选已重置。
      }
    }
  };
  const currentResult = () => {
    const loaded = listings();
    return loaded?.requested === request() ? loaded.result : null;
  };
  const currentPage = createValueMemo(() => {
    const result = currentResult();
    return result?.ok ? result.value : null;
  });
  const previewTarget = createCell<ListingSummaryV2 | null>(null);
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
          onClearAll={clearAll}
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
                            <div class="public-consignment-catalog__empty">
                              <ConsignmentEmpty title={t("consignment-empty")} />
                              <Show when={hasActiveConsignmentFilters(query(), world())}>
                                <button
                                  type="button"
                                  class="public-consignment-empty__reset"
                                  onClick={clearAll}
                                >
                                  {t("consignment-filter-reset")}
                                </button>
                              </Show>
                            </div>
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
                            onPreview={(item) => previewTarget.set(item)}
                          />
                        </Show>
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
                            if (current !== null) location.push({ ...current, page: 1, pageSize });
                          }}
                        />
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
              onClose={() => previewTarget.set(null)}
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
  readonly onSize: (size: number) => void;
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
