// 认证运营列表：按有效状态等条件筛选并进入私有挂单详情。

import type {
  AdminListingPageV2,
  AdminListingV2,
} from "@auction/contracts/dto/admin/consignment/listing-v2";
import { ListingStateV2Schema } from "@auction/contracts/dto/public/consignment/listing-v2";
import { ConsignmentUuidSchema } from "@auction/contracts/dto/public/consignment/scalar";
import {
  ListingModeSchema,
  ListingWorldSchema,
} from "@auction/contracts/dto/public/consignment/states";
import { MAX_PUBLIC_PAGE_SIZE } from "@auction/contracts/dto/public/pagination";
import { createCell } from "@auction/web-shared/reactive/cell";
import { createValueMemo } from "@auction/web-shared/reactive/memo";
import { err } from "@auction/web-shared/result";
import { Link } from "@auction/web-shared/router";
import { rustTrim } from "@auction/web-shared/text";
import { AsyncState } from "@auction/web-shared/ui/components/async-state";
import { Time } from "@auction/web-shared/ui/components/time";
import { formatCreditAmountFull } from "@auction/web-shared/ui/format";
import { t } from "@auction/web-shared/ui/i18n";
import type { JSX } from "@solidjs/web";
import { createEffect, Match, Show, Switch } from "solid-js";
import { is } from "valibot";

import { LISTING_MAX_OFFSET } from "../../api/consignment/list";
import { fetchAdminListingsV2 } from "../../api/consignment/read-v2";
import { useAdminSessionHost } from "../auth/shell";
import { type Column, DataTable } from "../data-table";
import { FieldMessage, SelectFilter } from "../fields";
import { FilterEmptyState } from "../filter-empty";
import { AdminPager, useAdminPage, useAdminPagination } from "../pagination";
import { advanceCommandReload, createCommandReload, usePendingCommands } from "../pending/sources";
import { adminWorldLabel } from "../presentation";
import { useSectionReads } from "../section-reads";
import { useFocusField } from "../validation";
import { listingModeKey, listingStateBadgeClass, listingStateKey, listingViewKey } from "./labels";
import {
  ConsignmentListHeader,
  consignmentErrorMessage,
  ListingProgress,
  listingEquipment,
} from "./presentation";
import { type ListingQuery, useListingQuery } from "./query";

export function page(): JSX.Element {
  const host = useAdminSessionHost();
  const query = useListingQuery();
  const pagination = useAdminPagination(
    "consignment",
    ["page_size"],
    MAX_PUBLIC_PAGE_SIZE,
    LISTING_MAX_OFFSET,
  );
  const refresh = createCommandReload();
  usePendingCommands(refresh, (entity) => entity.startsWith("consignment:"));
  const listings = useAdminPage(
    pagination,
    () => {
      refresh();
      return query.state();
    },
    (request, size, signal) =>
      request.duplicate
        ? Promise.resolve(err("invalid_query"))
        : fetchAdminListingsV2(host, request, request.page, size, signal),
  );
  const { page: loadedPage, error: loadError } = useSectionReads(listings, createValueMemo);
  const sellerDraft = createCell(query.state.peek().sellerUserId);
  const invalidSeller = createCell(false);
  const focusField = useFocusField();
  createEffect(
    () => query.state().sellerUserId,
    (seller) => {
      sellerDraft.set(seller);
      invalidSeller.set(false);
    },
  );
  const hasActiveFilters = (): boolean => {
    const current = query.state();
    return (
      current.world !== "" ||
      current.mode !== "" ||
      current.state !== "" ||
      current.sellerUserId !== "" ||
      current.duplicate ||
      sellerDraft() !== ""
    );
  };

  const applyFilter = (filter: Partial<ListingQuery>): void => {
    query.push({ ...query.state.peek(), ...filter, page: 1n, duplicate: false });
  };
  const clearFilters = (): void => {
    sellerDraft.set("");
    invalidSeller.set(false);
    query.push({
      world: "",
      mode: "",
      state: "",
      sellerUserId: "",
      page: 1n,
      duplicate: false,
    });
  };
  const applySeller = (event: SubmitEvent): void => {
    event.preventDefault();
    const seller = rustTrim(sellerDraft.peek());
    if (seller !== "" && !is(ConsignmentUuidSchema, seller)) {
      invalidSeller.set(true);
      focusField("consignment-seller-id");
      return;
    }
    invalidSeller.set(false);
    applyFilter({ sellerUserId: seller });
  };

  return (
    <section class="ui-page" aria-labelledby="consignment-list-title">
      <ConsignmentListHeader active="listings" titleId="consignment-list-title" />
      <div class="ui-toolbar ui-toolbar--card admin-consignment-filters">
        <SelectFilter
          allLabel={t("admin-audit-all")}
          label={t("consignment-world")}
          value={query.state().world}
          options={ListingWorldSchema.options}
          optionLabel={adminWorldLabel}
          onChange={(world) => applyFilter({ world })}
        />
        <SelectFilter
          allLabel={t("admin-audit-all")}
          label={t("consignment-mode")}
          value={query.state().mode}
          options={ListingModeSchema.options}
          optionLabel={(mode) => t(listingModeKey(mode))}
          onChange={(mode) => applyFilter({ mode })}
        />
        <SelectFilter
          allLabel={t("admin-audit-all")}
          label={t("consignment-effective-state")}
          value={query.state().state}
          options={ListingStateV2Schema.options}
          optionLabel={(state) => t(listingStateKey(state))}
          onChange={(state) => applyFilter({ state })}
        />
        <form class="admin-consignment-filters__seller" onSubmit={applySeller}>
          <label class="ui-field__label" for="consignment-seller-id">
            {t("consignment-seller-id")}
          </label>
          <input
            id="consignment-seller-id"
            class="ui-input"
            type="text"
            value={sellerDraft()}
            aria-invalid={invalidSeller() ? "true" : "false"}
            aria-describedby={invalidSeller() ? "consignment-seller-error" : undefined}
            onInput={(event) => {
              sellerDraft.set(event.currentTarget.value);
              invalidSeller.set(false);
            }}
          />
          <button class="ui-button" type="submit">
            {t("admin-pagination-apply")}
          </button>
          <FieldMessage
            id="consignment-seller-error"
            message={invalidSeller() ? consignmentErrorMessage("invalid_query") : null}
          />
        </form>
        <Show when={hasActiveFilters()}>
          <button
            type="button"
            class="ui-button admin-consignment-filters__clear"
            onClick={clearFilters}
          >
            {t("admin-audit-clear")}
          </button>
        </Show>
      </div>
      <Switch fallback={<AsyncState kind="loading" title={t("consignment-loading")} />}>
        <Match when={loadError()}>
          {(error) => (
            <AsyncState
              kind="error"
              title={consignmentErrorMessage(error().code)}
              retry={{ label: t("admin-retry"), onRetry: () => advanceCommandReload(refresh) }}
            />
          )}
        </Match>
        <Match when={loadedPage()}>
          {(ready) => (
            <>
              <ListingTable
                listingPage={ready()}
                onClearFilters={hasActiveFilters() ? clearFilters : null}
              />
              <Show when={ready().total > 0}>
                <AdminPager
                  pagination={pagination}
                  page={ready().page}
                  pageSize={ready().page_size}
                  total={ready().total}
                  label={t("consignment-admin-title")}
                  onPageChange={(nextPage) =>
                    query.push({ ...query.state.peek(), page: BigInt(nextPage) })
                  }
                />
              </Show>
            </>
          )}
        </Match>
      </Switch>
    </section>
  );
}

function ListingTable(props: {
  readonly listingPage: AdminListingPageV2;
  /** 有筛选条件时提供“清除条件”入口；无筛选时为 null。 */
  readonly onClearFilters: (() => void) | null;
}): JSX.Element {
  return (
    <Show
      when={props.listingPage.items.length > 0}
      fallback={
        <FilterEmptyState
          filtered={props.onClearFilters !== null}
          title={t("consignment-empty-unfiltered")}
          filteredTitle={t("consignment-empty")}
          onClear={() => props.onClearFilters?.()}
        />
      }
    >
      <DataTable
        class="admin-card-compact admin-consignment-table"
        label={t("consignment-admin-title")}
        layout="admin-consignment-listings"
        widths={[13, 20, 10, 14, 10, 15, 18]}
        columns={LISTING_COLUMNS}
        rows={props.listingPage.items}
        rowKey={(row) => row.listing.listing_id}
      />
    </Show>
  );
}

const LISTING_COLUMNS: readonly Column<AdminListingV2>[] = [
  {
    label: () => t("consignment-seller"),
    cellClass: "ui-table__wrap",
    title: (row) => row.seller_name,
    cell: (row) => (
      <>
        {row().seller_name}
        <Show when={row().seller_user_id === null}>
          <div>{t("consignment-seller-unverified")}</div>
        </Show>
      </>
    ),
  },
  {
    label: () => t("consignment-eid"),
    cellClass: "ui-table__wrap ui-card-table__title",
    cell: (row) => <EquipmentCell row={row()} />,
  },
  {
    label: () => t("consignment-world"),
    cell: (row) => <>{adminWorldLabel(row().listing.world_id)}</>,
  },
  {
    label: () => t("consignment-mode"),
    cell: (row) => <>{t(listingModeKey(row().listing.mode))}</>,
  },
  {
    label: () => t("consignment-price"),
    class: "ui-table__num",
    cell: (row) => <>{formatCreditAmountFull(row().listing.price)}</>,
  },
  {
    label: () => t("consignment-effective-state"),
    cellClass: "ui-table__wrap",
    cell: (row) => <StateCell row={row()} />,
  },
  {
    label: () => t("delivery-detail-updated"),
    cell: (row) => <Time value={row().listing.updated_at} />,
  },
];

function EquipmentCell(props: { readonly row: AdminListingV2 }): JSX.Element {
  const listing = () => props.row.listing;
  const equipment = createValueMemo(() => listingEquipment(listing().view));
  return (
    <>
      <Link href={`/consignment/listings/${listing().listing_id}`}>
        {listing().external_equipment_id}
      </Link>
      <Show when={equipment()}>{(snapshot) => <div>{snapshot().name}</div>}</Show>
    </>
  );
}

function StateCell(props: { readonly row: AdminListingV2 }): JSX.Element {
  const listing = () => props.row.listing;
  const progress = createValueMemo(() => {
    const view = listing().view;
    return view.kind === "resolving" ? view.progress : null;
  });
  return (
    <>
      <span class={listingStateBadgeClass(listing().effective_state)}>
        {t(listingStateKey(listing().effective_state))}
      </span>
      <Show when={listing().effective_state === "rejected"}>
        <div>{t(listingViewKey(listing().view.kind))}</div>
      </Show>
      <Show when={progress()}>{(ready) => <ListingProgress progress={ready()} />}</Show>
    </>
  );
}
