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
import { TableColumns } from "@auction/web-shared/ui/components/table-columns";
import { Time } from "@auction/web-shared/ui/components/time";
import { formatCreditAmountFull } from "@auction/web-shared/ui/format";
import { t } from "@auction/web-shared/ui/i18n";
import type { JSX } from "@solidjs/web";
import { createEffect, For, Match, Show, Switch } from "solid-js";
import { is } from "valibot";

import { LISTING_MAX_OFFSET } from "../../api/consignment/list";
import { fetchAdminListingsV2 } from "../../api/consignment/read-v2";
import { useAdminSessionHost } from "../auth/shell";
import { AdminPager, useAdminPage, useAdminPagination } from "../pagination";
import { advanceCommandReload, createCommandReload, usePendingCommands } from "../pending/sources";
import { adminWorldLabel } from "../presentation";
import { useFocusField } from "../validation";
import { listingModeKey, listingStateBadgeClass, listingStateKey, listingViewKey } from "./labels";
import {
  ConsignmentListHeader,
  ConsignmentSelectFilter,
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
  const loadedPage = createValueMemo(() => {
    const result = listings();
    return result?.ok ? result.value : null;
  });
  const loadError = createValueMemo(() => {
    const result = listings();
    return result !== null && !result.ok ? result.error : null;
  });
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
        <ConsignmentSelectFilter
          label={t("consignment-world")}
          value={query.state().world}
          options={ListingWorldSchema.options}
          optionLabel={adminWorldLabel}
          onChange={(world) => applyFilter({ world })}
        />
        <ConsignmentSelectFilter
          label={t("consignment-mode")}
          value={query.state().mode}
          options={ListingModeSchema.options}
          optionLabel={(mode) => t(listingModeKey(mode))}
          onChange={(mode) => applyFilter({ mode })}
        />
        <ConsignmentSelectFilter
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
          <Show when={invalidSeller()}>
            <p
              id="consignment-seller-error"
              class="ui-field-message ui-field-message--error"
              role="alert"
            >
              {consignmentErrorMessage("invalid_query")}
            </p>
          </Show>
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
              title={consignmentErrorMessage(error())}
              retryLabel={t("admin-retry")}
              onRetry={() => advanceCommandReload(refresh)}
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
  /** 有筛选条件时提供“清除筛选”入口；无筛选时为 null。 */
  readonly onClearFilters: (() => void) | null;
}): JSX.Element {
  return (
    <Show
      when={props.listingPage.items.length > 0}
      fallback={
        <Show
          when={props.onClearFilters}
          fallback={<AsyncState kind="empty" title={t("consignment-empty-unfiltered")} />}
        >
          {(clear) => (
            <AsyncState
              kind="empty"
              title={t("consignment-empty")}
              action={{ label: t("consignment-filter-clear"), onClick: clear() }}
            />
          )}
        </Show>
      }
    >
      <div class="ui-table-wrap">
        <table
          class="ui-table ui-card-table admin-card-compact admin-consignment-table"
          aria-label={t("consignment-admin-title")}
        >
          <TableColumns layout="admin-consignment-listings" widths={[13, 20, 10, 14, 10, 15, 18]} />
          <thead>
            <tr>
              <th scope="col">{t("consignment-seller")}</th>
              <th scope="col">{t("consignment-eid")}</th>
              <th scope="col">{t("consignment-world")}</th>
              <th scope="col">{t("consignment-mode")}</th>
              <th scope="col" class="ui-table__num">
                {t("consignment-price")}
              </th>
              <th scope="col">{t("consignment-effective-state")}</th>
              <th scope="col">{t("delivery-detail-updated")}</th>
            </tr>
          </thead>
          <tbody>
            <For each={props.listingPage.items} keyed={(row) => row.listing.listing_id}>
              {(row) => <ListingRow row={row()} />}
            </For>
          </tbody>
        </table>
      </div>
    </Show>
  );
}

function ListingRow(props: { readonly row: AdminListingV2 }): JSX.Element {
  const listing = () => props.row.listing;
  const equipment = createValueMemo(() => listingEquipment(listing().view));
  const progress = createValueMemo(() => {
    const view = listing().view;
    return view.kind === "resolving" ? view.progress : null;
  });
  return (
    <tr>
      <td class="ui-table__wrap" data-label={t("consignment-seller")} title={props.row.seller_name}>
        {props.row.seller_name}
        <Show when={props.row.seller_user_id === null}>
          <div>{t("consignment-seller-unverified")}</div>
        </Show>
      </td>
      <td class="ui-table__wrap ui-card-table__title" data-label={t("consignment-eid")}>
        <Link href={`/consignment/listings/${listing().listing_id}`}>
          {listing().external_equipment_id}
        </Link>
        <Show when={equipment()}>{(snapshot) => <div>{snapshot().name}</div>}</Show>
      </td>
      <td data-label={t("consignment-world")}>{adminWorldLabel(listing().world_id)}</td>
      <td data-label={t("consignment-mode")}>{t(listingModeKey(listing().mode))}</td>
      <td class="ui-table__num" data-label={t("consignment-price")}>
        {formatCreditAmountFull(listing().price)}
      </td>
      <td class="ui-table__wrap" data-label={t("consignment-effective-state")}>
        <span class={listingStateBadgeClass(listing().effective_state)}>
          {t(listingStateKey(listing().effective_state))}
        </span>
        <Show when={listing().effective_state === "rejected"}>
          <div>{t(listingViewKey(listing().view.kind))}</div>
        </Show>
        <Show when={progress()}>{(ready) => <ListingProgress progress={ready()} />}</Show>
      </td>
      <td data-label={t("delivery-detail-updated")}>
        <Time value={listing().updated_at} />
      </td>
    </tr>
  );
}
