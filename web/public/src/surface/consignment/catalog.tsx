// 寄售公开目录、数据列表与独立分页。

import type { ListingSummaryV2 } from "@auction/contracts/dto/public/consignment/listing-v2";
import { MAX_PUBLIC_PAGE_SIZE } from "@auction/contracts/dto/public/pagination";
import { createCell } from "@auction/web-shared/reactive/cell";
import { createValueMemo } from "@auction/web-shared/reactive/memo";
import { createTaskResource } from "@auction/web-shared/reactive/resource";
import { Link } from "@auction/web-shared/router";
import { AsyncState } from "@auction/web-shared/ui/components/async-state";
import { Pager } from "@auction/web-shared/ui/components/pager";
import { TableColumns } from "@auction/web-shared/ui/components/table-columns";
import { TruncatedText } from "@auction/web-shared/ui/components/truncated-text";
import { formatCreditAmount } from "@auction/web-shared/ui/format";
import { t } from "@auction/web-shared/ui/i18n";
import type { JSX } from "@solidjs/web";
import { createEffect, For, Match, Show, Switch } from "solid-js";

import { fetchConsignmentCatalogV2 } from "../../api/consignment-orders";
import { catalogCategoryKey, catalogCategoryLabel } from "../catalog/presentation";
import { PUBLIC_PAGE_SIZES } from "../pagination";
import { publicOffsetLastPage } from "../pagination/parameters";
import { normalizedWorldQuery, usePublicQueryState } from "../query";
import { consignmentEnabled, useConsignmentCapability } from "./capability";
import {
  consignmentWorldLabel,
  DEFAULT_CONSIGNMENT_QUERY,
  Filters,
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

const CONSIGNMENT_CATALOG_WIDTHS = [21, 8, 5, 6, 8, 12, 10, 14, 16] as const;

function ListingTable(props: {
  readonly items: readonly ListingSummaryV2[];
  readonly onPreview: (listing: ListingSummaryV2) => void;
}): JSX.Element {
  return (
    <div class="public-consignment-catalog__table-wrap">
      <table class="public-consignment-catalog__table" aria-label={t("consignment-catalog")}>
        <TableColumns layout="public-consignment-catalog" widths={CONSIGNMENT_CATALOG_WIDTHS} />
        <thead>
          <tr>
            <th scope="col">{t("catalog-item")}</th>
            <th scope="col">{t("consignment-category")}</th>
            <th scope="col" class="public-consignment-catalog__number">
              {t("catalog-level")}
            </th>
            <th scope="col">{t("consignment-world")}</th>
            <th scope="col">{t("consignment-mode")}</th>
            <th scope="col">{t("consignment-seller")}</th>
            <th scope="col" class="public-consignment-catalog__number">
              {t("consignment-price")}
            </th>
            <th scope="col">{t("catalog-status")}</th>
            <th scope="col" class="public-consignment-catalog__actions-head">
              {t("catalog-actions")}
            </th>
          </tr>
        </thead>
        <tbody>
          <For each={props.items} keyed={(item) => item.listing_id}>
            {(item) => <ListingRow listing={item()} onPreview={props.onPreview} />}
          </For>
        </tbody>
      </table>
    </div>
  );
}

function ListingRow(props: {
  readonly listing: ListingSummaryV2;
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
    <tr>
      <td class="public-consignment-catalog__item" data-label={t("catalog-item")}>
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
      <td data-label={t("consignment-category")}>
        <TruncatedText value={categoryLabel()} portal={true} />
      </td>
      <td class="public-consignment-catalog__number" data-label={t("catalog-level")}>
        {levelLabel()}
      </td>
      <td data-label={t("consignment-world")}>{worldLabel()}</td>
      <td data-label={t("consignment-mode")}>{modeLabel()}</td>
      <td data-label={t("consignment-seller")}>
        <TruncatedText value={sellerLabel()} portal={true} />
      </td>
      <td class="public-consignment-catalog__number" data-label={t("consignment-price")}>
        {priceLabel()}
      </td>
      <td class="public-consignment-catalog__status" data-label={t("catalog-status")}>
        <div class="public-consignment-catalog__status-cell">
          <div class="public-consignment-catalog__status-badges">
            <span
              class={
                listingState() === "available"
                  ? "public-consignment-badge public-consignment-badge--live"
                  : "public-consignment-badge"
              }
            >
              {stateLabel()}
            </span>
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
      <td class="public-consignment-catalog__actions-cell" data-label={t("catalog-actions")}>
        <div class="public-consignment-catalog__row-actions">
          <button
            class="public-consignment-catalog__preview"
            type="button"
            aria-haspopup="dialog"
            aria-label={`${t("catalog-view")} (${props.listing.name})`}
            title={t("catalog-view")}
            onClick={() => props.onPreview(props.listing)}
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
  const currentResult = () => {
    const loaded = listings();
    return loaded?.requested === request() ? loaded.result : null;
  };
  const previewTarget = createCell<ListingSummaryV2 | null>(null);
  createEffect(
    () => request(),
    () => {
      previewTarget.set(null);
    },
  );
  const previewItems = () => {
    const selected = previewTarget();
    return selected === null ? [] : [selected];
  };

  return (
    <section class="public-consignment-catalog" aria-label={t("consignment-catalog")}>
      <ConsignmentCapabilityGate capability={capability()} onRetry={() => capability.refresh()}>
        <Filters
          query={query()}
          rejected={rejected()}
          registrationReady={capability()?.kind === "ready"}
          onApply={(next) => location.push(next)}
          onReject={(field) => location.state.set(field)}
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
                          fallback={<ConsignmentEmpty title={t("consignment-empty")} />}
                        >
                          <ListingTable
                            items={value().items}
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
        <For each={previewItems()} keyed={(item) => item.listing_id}>
          {(item) => (
            <ConsignmentPreviewDrawer summary={item()} onClose={() => previewTarget.set(null)} />
          )}
        </For>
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
