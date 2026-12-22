// 结算退件列表页：按范围、状态、证据分类、义务种类与世界筛选，分页列出案件，进入详情处理。
// 筛选与页码同步到地址栏；列表只读，所有处理动作在详情页确认后提交。

import {
  ADMIN_SETTLEMENT_RETURN_MATCH_STATES,
  ADMIN_SETTLEMENT_RETURN_OBLIGATION_KINDS,
  ADMIN_SETTLEMENT_RETURN_STATUSES,
  type AdminSettlementReturnListResponse,
  type AdminSettlementReturnSummaryResponse,
} from "@auction/contracts/dto/admin/returns";
import { WORLDS } from "@auction/contracts/dto/world";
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
import { Match, Show, Switch } from "solid-js";
import { fetchSettlementReturns } from "../../api/returns";
import { useAdminSessionHost } from "../auth/shell";
import { type Column, DataTable } from "../data-table";
import { SelectField, SelectFilter } from "../fields";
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
          <SelectField
            label={t("settlement-return-filter-scope")}
            value={current().all ? "all" : "open"}
            options={[
              ["open", t("settlement-return-scope-open")],
              ["all", t("settlement-return-scope-all")],
            ]}
            onChange={(value) => {
              pushFilter(query, (next) => {
                next.all = value === "all";
              });
            }}
          />
          <SelectFilter
            id="settlement-return-status"
            label={t("settlement-return-filter-status")}
            value={current().status}
            options={ADMIN_SETTLEMENT_RETURN_STATUSES}
            optionLabel={(status) => label(statusKey, status)}
            allLabel={t("settlement-return-filter-any")}
            onChange={(value) => {
              pushFilter(query, (next) => {
                next.status = closedChoice(ADMIN_SETTLEMENT_RETURN_STATUSES, value);
              });
            }}
          />
          <SelectFilter
            label={t("settlement-return-filter-match")}
            value={current().matchState}
            options={ADMIN_SETTLEMENT_RETURN_MATCH_STATES}
            optionLabel={(state) => label(matchKey, state)}
            allLabel={t("settlement-return-filter-any")}
            onChange={(value) => {
              pushFilter(query, (next) => {
                next.matchState = closedChoice(ADMIN_SETTLEMENT_RETURN_MATCH_STATES, value);
              });
            }}
          />
          <SelectFilter
            label={t("settlement-return-filter-kind")}
            value={current().obligationKind}
            options={ADMIN_SETTLEMENT_RETURN_OBLIGATION_KINDS}
            optionLabel={(kind) => label(kindKey, kind)}
            allLabel={t("settlement-return-filter-any")}
            onChange={(value) => {
              pushFilter(query, (next) => {
                next.obligationKind = closedChoice(ADMIN_SETTLEMENT_RETURN_OBLIGATION_KINDS, value);
              });
            }}
          />
          <SelectFilter
            label={t("settlement-return-filter-world")}
            value={current().world}
            options={WORLDS}
            optionLabel={adminWorldLabel}
            allLabel={t("settlement-return-filter-any")}
            onChange={(value) => {
              pushFilter(query, (next) => {
                next.world = closedChoice(WORLDS, value);
              });
            }}
          />
        </div>
        <Switch fallback={<AsyncState kind="loading" title={t("settlement-return-loading")} />}>
          <Match when={loadError()}>
            {(error) => (
              <AsyncState
                kind="error"
                title={adminApiErrorMessage(error().code)}
                retry={{ label: t("admin-retry"), onRetry: () => advanceCommandReload(refresh) }}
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
      <DataTable
        label={t("page-settlement-returns-title")}
        columns={RETURN_COLUMNS}
        rows={props.page.returns}
        rowKey={(item) => item.return_id}
      />
    </Show>
  );
}

const RETURN_COLUMNS: readonly Column<AdminSettlementReturnSummaryResponse>[] = [
  {
    label: () => t("settlement-return-column-received"),
    cell: (item) => <Time value={item().received_at} />,
  },
  {
    label: () => t("settlement-return-column-status"),
    cell: (item) => (
      <span class={returnStatusBadgeClass(item().status)}>{label(statusKey, item().status)}</span>
    ),
  },
  {
    label: () => t("settlement-return-column-location"),
    cell: (item) => (
      <>
        {showsAssetLocation(item().status)
          ? label(locationKey, item().asset_location)
          : t("settlement-return-location-resent-in-transit")}
      </>
    ),
  },
  {
    label: () => t("settlement-return-column-kind"),
    cell: (item) => <KindText item={item()} />,
  },
  {
    label: () => t("settlement-return-column-recipient"),
    cell: (item) => <TruncatedText value={item().recipient ?? t("value-empty")} portal={true} />,
  },
  {
    label: () => t("settlement-return-column-assets"),
    cell: (item) => <>{assetsText(item())}</>,
  },
  {
    label: () => t("settlement-return-column-match"),
    cell: (item) => (
      <TruncatedText
        value={`${label(matchKey, item().match_state)} · ${label(reasonKey, item().reason_code)}`}
        size="wide"
        portal={true}
      />
    ),
  },
  {
    label: () => t("settlement-return-column-world"),
    cell: (item) => <>{adminWorldLabel(item().world_id)}</>,
  },
  {
    label: () => t("settlement-return-column-case"),
    cellClass: "ui-card-table__wide",
    cell: (item) => (
      <Link href={`/settlement-returns/${item().return_id}`} title={item().return_id}>
        {Array.from(item().return_id).slice(0, 8).join("")}
      </Link>
    ),
  },
];

/** 义务种类；尚无义务时显示占位。 */
function KindText(props: { readonly item: AdminSettlementReturnSummaryResponse }): JSX.Element {
  return (
    <>
      {props.item.obligation_kind === null
        ? t("value-empty")
        : label(kindKey, props.item.obligation_kind)}
    </>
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
