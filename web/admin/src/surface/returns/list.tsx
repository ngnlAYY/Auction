// 结算退件列表页：按范围、状态、证据分类、义务种类与世界筛选，分页列出案件，进入详情处理。
// 筛选与页码同步到地址栏；列表只读，所有处理动作在详情页确认后提交。

import {
  ADMIN_SETTLEMENT_RETURN_MATCH_STATES,
  ADMIN_SETTLEMENT_RETURN_OBLIGATION_KINDS,
  ADMIN_SETTLEMENT_RETURN_STATUSES,
  type AdminSettlementReturnListResponse,
  type AdminSettlementReturnSummaryResponse,
} from "@auction/contracts/dto/admin/returns";
import type { QueryState } from "@auction/web-shared/net/query";
import { createCell } from "@auction/web-shared/reactive/cell";
import { createValueMemo } from "@auction/web-shared/reactive/memo";
import { Link, useRouter } from "@auction/web-shared/router";
import { rustTrim } from "@auction/web-shared/text";
import { AsyncState } from "@auction/web-shared/ui/components/async-state";
import { PageHeader } from "@auction/web-shared/ui/components/page-header";
import { Time } from "@auction/web-shared/ui/components/time";
import { TruncatedText } from "@auction/web-shared/ui/components/truncated-text";
import { t } from "@auction/web-shared/ui/i18n";
import { validUuid } from "@auction/web-shared/ui/validation";
import type { JSX } from "@solidjs/web";
import { For, Match, Show, Switch } from "solid-js";
import { fetchSettlementReturns } from "../../api/returns";
import { useAdminSessionHost } from "../auth/shell";
import { FilterEmptyState } from "../filter-empty";
import { AdminPager, useAdminPage, useAdminPagination } from "../pagination";
import { PendingCommandsContext } from "../pending";
import { advanceCommandReload, createCommandReload, usePendingCommands } from "../pending/sources";
import { adminApiErrorMessage, adminWorldLabel } from "../presentation";
import {
  type ReturnsQuery,
  returnsQueryCleared,
  returnsQueryFiltered,
  returnsQueryFilters,
  useReturnsQueryState,
} from "../query/returns";
import { useSectionReads } from "../section-reads";
import { useFocusField } from "../validation";
import {
  kindKey,
  label,
  locationKey,
  matchKey,
  reasonKey,
  returnStatusBadgeClass,
  showsAssetLocation,
  statusKey,
} from "./labels";

/** 结算退件只读列表的入口；案件处理动作在详情页确认后提交。 */
export function page(): JSX.Element {
  const host = useAdminSessionHost();
  const query = useReturnsQueryState();
  const queryState = query.state;
  const refresh = createCommandReload();
  const commands = usePendingCommands(refresh, (entity) => entity.startsWith("settlement-return:"));
  const lookup = createCell("");
  const lookupInvalid = createCell(false);
  const focusField = useFocusField();
  const router = useRouter();
  const openLookup = (event: SubmitEvent): void => {
    event.preventDefault();
    const target = rustTrim(lookup());
    if (!validUuid(target)) {
      lookupInvalid.set(true);
      focusField("settlement-return-lookup-id");
      return;
    }
    lookupInvalid.set(false);
    router.push(`/settlement-returns/${target}`);
  };
  const pagination = useAdminPagination("settlement-returns", ["page_size"], 100, 10_000);
  const returns = useAdminPage(
    pagination,
    () => {
      refresh();
      return queryState();
    },
    (request, size, signal) =>
      fetchSettlementReturns(host, returnsQueryFilters(request), request.page, size, signal),
  );
  const { page: readyPage, error: loadError } = useSectionReads(returns, createValueMemo);
  const current = createValueMemo(() => queryState());

  return (
    <PendingCommandsContext value={commands}>
      <section class="ui-page" aria-labelledby="settlement-returns-title">
        <PageHeader
          title={t("page-settlement-returns-title")}
          headingId="settlement-returns-title"
        />
        <details class="ui-disclosure ui-disclosure--link admin-expand-on-desktop">
          <summary class="ui-disclosure__summary">{t("settlement-return-intro-toggle")}</summary>
          <p class="ui-panel__note">{t("settlement-return-intro")}</p>
        </details>
        <form class="ui-toolbar" onSubmit={openLookup}>
          <div class="ui-field admin-lookup-field">
            <label class="ui-field__label" for="settlement-return-lookup-id">
              {t("settlement-return-lookup-label")}
            </label>
            <input
              class="ui-input admin-lookup-input"
              id="settlement-return-lookup-id"
              type="text"
              value={lookup()}
              aria-invalid={lookupInvalid() ? "true" : "false"}
              aria-describedby={lookupInvalid() ? "settlement-return-lookup-error" : undefined}
              onInput={(event) => {
                lookup.set(event.currentTarget.value);
                lookupInvalid.set(false);
              }}
            />
            <Show when={lookupInvalid()}>
              <p id="settlement-return-lookup-error" class="ui-field__error" role="alert">
                {t("settlement-return-lookup-invalid")}
              </p>
            </Show>
          </div>
          <button class="ui-button" type="submit">
            {t("settlement-return-lookup-open")}
          </button>
        </form>
        <div class="ui-toolbar ui-toolbar--card">
          <label class="ui-field">
            <span class="ui-field__label">{t("settlement-return-filter-scope")}</span>
            <select
              class="ui-input ui-input--select"
              value={current().all ? "all" : "open"}
              onChange={(event) => {
                pushFilter(query, (next) => {
                  next.all = event.currentTarget.value === "all";
                });
              }}
            >
              <option value="open">{t("settlement-return-scope-open")}</option>
              <option value="all">{t("settlement-return-scope-all")}</option>
            </select>
          </label>
          <label class="ui-field">
            <span class="ui-field__label">{t("settlement-return-filter-status")}</span>
            <select
              id="settlement-return-status"
              class="ui-input ui-input--select"
              value={current().status}
              onChange={(event) => {
                pushFilter(query, (next) => {
                  next.status = closedChoice(
                    ADMIN_SETTLEMENT_RETURN_STATUSES,
                    event.currentTarget.value,
                  );
                });
              }}
            >
              <option value="">{t("settlement-return-filter-any")}</option>
              <For each={ADMIN_SETTLEMENT_RETURN_STATUSES} keyed={false}>
                {(status) => <option value={status()}>{label(statusKey, status())}</option>}
              </For>
            </select>
          </label>
          <label class="ui-field">
            <span class="ui-field__label">{t("settlement-return-filter-match")}</span>
            <select
              class="ui-input ui-input--select"
              value={current().matchState}
              onChange={(event) => {
                pushFilter(query, (next) => {
                  next.matchState = closedChoice(
                    ADMIN_SETTLEMENT_RETURN_MATCH_STATES,
                    event.currentTarget.value,
                  );
                });
              }}
            >
              <option value="">{t("settlement-return-filter-any")}</option>
              <For each={ADMIN_SETTLEMENT_RETURN_MATCH_STATES} keyed={false}>
                {(state) => <option value={state()}>{label(matchKey, state())}</option>}
              </For>
            </select>
          </label>
          <label class="ui-field">
            <span class="ui-field__label">{t("settlement-return-filter-kind")}</span>
            <select
              class="ui-input ui-input--select"
              value={current().obligationKind}
              onChange={(event) => {
                pushFilter(query, (next) => {
                  next.obligationKind = closedChoice(
                    ADMIN_SETTLEMENT_RETURN_OBLIGATION_KINDS,
                    event.currentTarget.value,
                  );
                });
              }}
            >
              <option value="">{t("settlement-return-filter-any")}</option>
              <For each={ADMIN_SETTLEMENT_RETURN_OBLIGATION_KINDS} keyed={false}>
                {(kind) => <option value={kind()}>{label(kindKey, kind())}</option>}
              </For>
            </select>
          </label>
          <label class="ui-field">
            <span class="ui-field__label">{t("settlement-return-filter-world")}</span>
            <select
              class="ui-input ui-input--select"
              value={current().world}
              onChange={(event) => {
                pushFilter(query, (next) => {
                  next.world = closedChoice(["main", "isekai"], event.currentTarget.value);
                });
              }}
            >
              <option value="">{t("settlement-return-filter-any")}</option>
              <option value="main">{adminWorldLabel("main")}</option>
              <option value="isekai">{adminWorldLabel("isekai")}</option>
            </select>
          </label>
        </div>
        <Switch fallback={<AsyncState kind="loading" title={t("settlement-return-loading")} />}>
          <Match when={loadError()}>
            {(error) => (
              <AsyncState
                kind="error"
                title={adminApiErrorMessage(error().code)}
                retryLabel={t("admin-retry")}
                onRetry={() => advanceCommandReload(refresh)}
              />
            )}
          </Match>
          <Match when={readyPage()}>
            {(page) => (
              <>
                <ReturnsTable
                  page={page()}
                  filtered={returnsQueryFiltered(current())}
                  onClearFilters={() => query.push(returnsQueryCleared(queryState()))}
                />
                <AdminPager
                  pagination={pagination}
                  page={page().pagination.page}
                  pageSize={page().pagination.page_size}
                  total={page().pagination.total}
                  label={t("settlement-return-pagination")}
                  onPageChange={(nextPage) => {
                    query.push({ ...queryState(), page: BigInt(nextPage) });
                  }}
                />
              </>
            )}
          </Match>
        </Switch>
      </section>
    </PendingCommandsContext>
  );
}

/** 应用一项筛选变化并回到第一页，避免落在新结果中不存在的深页。 */
function pushFilter(query: QueryState<ReturnsQuery>, change: (next: ReturnsQuery) => void): void {
  const next = { ...query.state() };
  change(next);
  next.page = 1n;
  query.push(next);
}

/** 下拉框取值只接受闭集；其他值（含空串）回到“不限”。 */
function closedChoice(allowed: readonly string[], value: string): string {
  return allowed.includes(value) ? value : "";
}

function ReturnsTable(props: {
  readonly page: AdminSettlementReturnListResponse;
  /** 状态、证据分类、义务种类或世界筛选是否生效；空页据此区分两种空态。 */
  readonly filtered: boolean;
  readonly onClearFilters: () => void;
}): JSX.Element {
  return (
    <Show
      when={props.page.returns.length > 0}
      fallback={
        <FilterEmptyState
          filtered={props.filtered}
          title={t("settlement-return-empty-none")}
          filteredTitle={t("settlement-return-empty")}
          onClear={props.onClearFilters}
          focusId="settlement-return-status"
        />
      }
    >
      <div class="ui-table-wrap">
        <table class="ui-table ui-card-table" aria-label={t("page-settlement-returns-title")}>
          <thead>
            <tr>
              <th scope="col">{t("settlement-return-column-received")}</th>
              <th scope="col">{t("settlement-return-column-status")}</th>
              <th scope="col">{t("settlement-return-column-location")}</th>
              <th scope="col">{t("settlement-return-column-kind")}</th>
              <th scope="col">{t("settlement-return-column-recipient")}</th>
              <th scope="col">{t("settlement-return-column-assets")}</th>
              <th scope="col">{t("settlement-return-column-match")}</th>
              <th scope="col">{t("settlement-return-column-world")}</th>
              <th scope="col">{t("settlement-return-column-case")}</th>
            </tr>
          </thead>
          <tbody>
            <For each={props.page.returns} keyed={(item) => item.return_id}>
              {(item) => <ReturnRow item={item()} />}
            </For>
          </tbody>
        </table>
      </div>
    </Show>
  );
}

function ReturnRow(props: { readonly item: AdminSettlementReturnSummaryResponse }): JSX.Element {
  const kind = createValueMemo(() =>
    props.item.obligation_kind === null
      ? t("value-empty")
      : label(kindKey, props.item.obligation_kind),
  );
  const recipient = createValueMemo(() => props.item.recipient ?? t("value-empty"));
  const assets = createValueMemo(() => assetsText(props.item));
  const classification = createValueMemo(
    () =>
      `${label(matchKey, props.item.match_state)} · ${label(reasonKey, props.item.reason_code)}`,
  );
  const shortId = createValueMemo(() => Array.from(props.item.return_id).slice(0, 8).join(""));
  return (
    <tr>
      <td data-label={t("settlement-return-column-received")}>
        <Time value={props.item.received_at} />
      </td>
      <td data-label={t("settlement-return-column-status")}>
        <span class={returnStatusBadgeClass(props.item.status)}>
          {label(statusKey, props.item.status)}
        </span>
      </td>
      <td data-label={t("settlement-return-column-location")}>
        {showsAssetLocation(props.item.status)
          ? label(locationKey, props.item.asset_location)
          : t("settlement-return-location-resent-in-transit")}
      </td>
      <td data-label={t("settlement-return-column-kind")}>{kind()}</td>
      <td data-label={t("settlement-return-column-recipient")}>
        <TruncatedText value={recipient()} portal={true} />
      </td>
      <td data-label={t("settlement-return-column-assets")}>{assets()}</td>
      <td data-label={t("settlement-return-column-match")}>
        <TruncatedText value={classification()} size="wide" portal={true} />
      </td>
      <td data-label={t("settlement-return-column-world")}>
        {adminWorldLabel(props.item.world_id)}
      </td>
      <td class="ui-card-table__wide" data-label={t("settlement-return-column-case")}>
        <Link href={`/settlement-returns/${props.item.return_id}`} title={props.item.return_id}>
          {shortId()}
        </Link>
      </td>
    </tr>
  );
}

/** 退回资产摘要：Credits、COD 与附件件数，全部来自服务端冻结证据。 */
export function assetsText(item: AdminSettlementReturnSummaryResponse): string {
  return t("settlement-return-assets-value", {
    credits: String(item.credits),
    cod: String(item.cod),
    attachments: String(item.attachment_count),
  });
}
