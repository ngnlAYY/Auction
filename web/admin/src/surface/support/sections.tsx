// 玩家支持汇总的分区表格：出价、成交、义务、投递与通知。
// 所有字段都来自 `auction-contracts` 的只读安全投影；页面不展示 payload、正文或凭据。
// 有既有译文映射的状态（世界、拍品状态、投递状态与类别）复用对应 helper；其余机读状态码
// 以 `code` 原样呈现，不在本页另建映射。

import type {
  AdminPlayerSupportBidResponse,
  AdminPlayerSupportBundleResponse,
  AdminPlayerSupportDealResponse,
  AdminPlayerSupportNotificationResponse,
  AdminPlayerSupportObligationResponse,
} from "@auction/contracts/dto/admin/delivery";
import { Link } from "@auction/web-shared/router";
import { AsyncState } from "@auction/web-shared/ui/components/async-state";
import { TableColumns } from "@auction/web-shared/ui/components/table-columns";
import { TruncatedText } from "@auction/web-shared/ui/components/truncated-text";
import { formatCreditAmount } from "@auction/web-shared/ui/format";
import { t } from "@auction/web-shared/ui/i18n";
import type { JSX } from "@solidjs/web";
import { type Accessor, For, Show } from "solid-js";

import type { Delivery } from "../../api/delivery/decode";
import { deliveryCategoryLabel, deliveryStatusLabel } from "../deliveries/labels";
import { adminWorldLabel, formatAdminTime, lotStatusLabel } from "../presentation";

/** 一列的表头与单元格内容；表头文案同时作为手机卡片的 `data-label`。 */
interface Column<R> {
  readonly label: () => string;
  readonly cell: (row: Accessor<R>) => JSX.Element;
}

const BID_COLUMNS: readonly Column<AdminPlayerSupportBidResponse>[] = [
  {
    label: () => t("support-lot"),
    cell: (bid) => lotLink(bid().auction_id, bid().lot_id),
  },
  {
    label: () => t("support-world"),
    cell: (bid) => adminWorldLabel(bid().world_id),
  },
  {
    label: () => t("support-lot-number"),
    cell: (bid) => bid().lot_number,
  },
  {
    label: () => t("support-amount"),
    cell: (bid) => formatCreditAmount(bid().amount),
  },
  {
    label: () => t("support-mechanism"),
    cell: (bid) => <code>{bid().mechanism}</code>,
  },
  {
    label: () => t("support-lot-status"),
    cell: (bid) => lotStatusLabel(bid().lot_status),
  },
  {
    label: () => t("support-created-at"),
    cell: (bid) => formatAdminTime(bid().created_at),
  },
];

const DEAL_COLUMNS: readonly Column<AdminPlayerSupportDealResponse>[] = [
  {
    label: () => t("support-lot"),
    cell: (deal) => lotLink(deal().auction_id, deal().lot_id),
  },
  {
    label: () => t("support-equipment"),
    cell: (deal) => <TruncatedText value={deal().equipment_name} portal={true} />,
  },
  {
    label: () => t("support-world"),
    cell: (deal) => adminWorldLabel(deal().world_id),
  },
  {
    label: () => t("support-lot-number"),
    cell: (deal) => deal().lot_number,
  },
  {
    label: () => t("support-final-price"),
    cell: (deal) => formatCreditAmount(deal().final_price),
  },
  {
    label: () => t("support-ended-at"),
    cell: (deal) => (
      <Show when={deal().effective_end_at} fallback={t("value-empty")}>
        {(at) => <>{formatAdminTime(at())}</>}
      </Show>
    ),
  },
];

const OBLIGATION_COLUMNS: readonly Column<AdminPlayerSupportObligationResponse>[] = [
  {
    label: () => t("support-obligation"),
    cell: (obligation) => <TruncatedText value={obligation().obligation_id} portal={true} />,
  },
  {
    label: () => t("support-kind"),
    cell: (obligation) => <code>{obligation().obligation_kind}</code>,
  },
  {
    label: () => t("support-world"),
    cell: (obligation) => adminWorldLabel(obligation().world_id),
  },
  {
    label: () => t("support-amount"),
    cell: (obligation) => formatCreditAmount(obligation().amount),
  },
  {
    label: () => t("support-business-state"),
    cell: (obligation) => <code>{obligation().business_state}</code>,
  },
  {
    label: () => t("support-fulfillment"),
    cell: (obligation) => (
      <>
        <Show when={obligation().fulfillment_state} fallback={t("value-empty")}>
          {(state) => <code>{state()}</code>}
        </Show>
        <Show when={obligation().fulfillment_error_code !== null}>
          <span class="ui-panel__note"> ({obligation().fulfillment_error_code})</span>
        </Show>
      </>
    ),
  },
  {
    label: () => t("support-delivery"),
    cell: (obligation) => (
      <Show when={obligation().delivery_id} fallback={t("value-empty")}>
        {(deliveryId) => (
          <Link href={`/deliveries/${deliveryId()}`}>{t("support-open-delivery")}</Link>
        )}
      </Show>
    ),
  },
];

const DELIVERY_COLUMNS: readonly Column<Delivery>[] = [
  {
    label: () => t("delivery-id"),
    cell: (delivery) => (
      <Link href={`/deliveries/${delivery().id}`}>
        {Array.from(delivery().id).slice(0, 8).join("")}
      </Link>
    ),
  },
  {
    label: () => t("delivery-to"),
    cell: (delivery) => <TruncatedText value={delivery().recipient} portal={true} />,
  },
  {
    label: () => t("delivery-template"),
    cell: (delivery) => delivery().template ?? t("value-empty"),
  },
  {
    label: () => t("delivery-category"),
    cell: (delivery) => (
      <Show when={delivery().category} fallback={t("value-empty")}>
        {(category) => <>{deliveryCategoryLabel(category())}</>}
      </Show>
    ),
  },
  {
    label: () => t("delivery-status"),
    cell: (delivery) => deliveryStatusLabel(delivery().status),
  },
  {
    label: () => t("delivery-outcome"),
    cell: (delivery) => (
      <Show
        when={delivery().retirement_reason}
        fallback={
          <Show when={delivery().suppression_reason} fallback={delivery().failure_code ?? ""}>
            {(reason) => <>{t("delivery-outcome-suppressed", { reason: reason() })}</>}
          </Show>
        }
      >
        {(reason) => <>{t("delivery-outcome-retired", { reason: reason() })}</>}
      </Show>
    ),
  },
  {
    label: () => t("support-created-at"),
    cell: (delivery) => formatAdminTime(delivery().created_at),
  },
];

const NOTIFICATION_COLUMNS: readonly Column<AdminPlayerSupportNotificationResponse>[] = [
  {
    label: () => t("support-notification"),
    cell: (notification) => <TruncatedText value={notification().notification_id} portal={true} />,
  },
  {
    label: () => t("support-channel"),
    cell: (notification) => <code>{notification().channel}</code>,
  },
  {
    label: () => t("support-kind"),
    cell: (notification) => notification().kind ?? t("value-empty"),
  },
  {
    label: () => t("delivery-status"),
    cell: (notification) => <code>{notification().state}</code>,
  },
  {
    label: () => t("delivery-outcome"),
    cell: (notification) => notification().state_reason ?? "",
  },
  {
    label: () => t("support-delivery"),
    cell: (notification) => (
      <Show when={notification().channel === "mm"} fallback={t("value-empty")}>
        <Show when={notification().delivery_id} fallback={t("value-empty")}>
          {(deliveryId) => (
            <Link href={`/deliveries/${deliveryId()}`}>{t("support-open-delivery")}</Link>
          )}
        </Show>
      </Show>
    ),
  },
  {
    label: () => t("support-created-at"),
    cell: (notification) => formatAdminTime(notification().created_at),
  },
];

/** 汇总头部：用户身份与截断提示。 */
export function summary(bundle: AdminPlayerSupportBundleResponse): JSX.Element {
  return (
    <section class="ui-section" aria-labelledby="support-summary-title">
      <h2 id="support-summary-title">{t("support-summary-title")}</h2>
      <Show
        when={bundle.user}
        fallback={<AsyncState kind="empty" variant="embedded" title={t("support-no-user")} />}
      >
        {(user) => (
          <dl class="admin-support-summary__facts">
            <dt>{t("support-user")}</dt>
            <dd>
              <TruncatedText value={user().username} portal={true} />
            </dd>
            <dt>{t("support-user-id")}</dt>
            <dd>
              <TruncatedText value={user().id} portal={true} />
            </dd>
            <dt>{t("support-user-status")}</dt>
            <dd>
              {user().status === "blacklisted"
                ? t("admin-users-status-blacklisted")
                : t("admin-users-status-active")}
            </dd>
            <Show when={user().game_player_id}>
              {(identity) => (
                <>
                  <dt>{t("support-user-game-id")}</dt>
                  <dd>
                    <TruncatedText value={identity()} portal={true} />
                  </dd>
                </>
              )}
            </Show>
          </dl>
        )}
      </Show>
      <Show when={bundle.truncated}>
        <p class="ui-panel__note" role="status">
          {t("support-truncated")}
        </p>
      </Show>
      <Show when={bundle.references.length > 0}>
        <ul class="admin-support-references">
          <For each={bundle.references} keyed={false}>
            {(reference) => <li>{`${reference().kind}: ${reference().id}`}</li>}
          </For>
        </ul>
      </Show>
    </section>
  );
}

export function bids(bids: readonly AdminPlayerSupportBidResponse[]): JSX.Element {
  return (
    <SupportSection
      id="support-bids-title"
      title={t("support-bids-title")}
      count={bids.length}
      open
    >
      <Show
        when={bids.length === 0}
        fallback={
          <ColumnTable
            layout="admin-support-bids"
            widths={[18, 10, 10, 12, 12, 18, 20]}
            rows={bids}
            columns={BID_COLUMNS}
          />
        }
      >
        <AsyncState kind="empty" variant="embedded" title={t("support-empty")} />
      </Show>
    </SupportSection>
  );
}

export function deals(deals: readonly AdminPlayerSupportDealResponse[]): JSX.Element {
  return (
    <SupportSection
      id="support-deals-title"
      title={t("support-deals-title")}
      count={deals.length}
      open
    >
      <Show
        when={deals.length === 0}
        fallback={
          <ColumnTable
            layout="admin-support-deals"
            widths={[18, 26, 10, 10, 14, 22]}
            rows={deals}
            columns={DEAL_COLUMNS}
          />
        }
      >
        <AsyncState kind="empty" variant="embedded" title={t("support-empty")} />
      </Show>
    </SupportSection>
  );
}

export function obligations(
  obligations: readonly AdminPlayerSupportObligationResponse[],
): JSX.Element {
  return (
    <SupportSection
      id="support-obligations-title"
      title={t("support-obligations-title")}
      count={obligations.length}
    >
      <Show
        when={obligations.length === 0}
        fallback={
          <ColumnTable
            layout="admin-support-obligations"
            widths={[18, 16, 10, 12, 12, 14, 18]}
            rows={obligations}
            columns={OBLIGATION_COLUMNS}
          />
        }
      >
        <AsyncState kind="empty" variant="embedded" title={t("support-empty")} />
      </Show>
    </SupportSection>
  );
}

export function deliveries(deliveries: readonly Delivery[]): JSX.Element {
  return (
    <SupportSection
      id="support-deliveries-title"
      title={t("support-deliveries-title")}
      count={deliveries.length}
    >
      <Show
        when={deliveries.length === 0}
        fallback={
          <ColumnTable
            layout="admin-support-deliveries"
            widths={[10, 20, 14, 12, 12, 12, 20]}
            rows={deliveries}
            columns={DELIVERY_COLUMNS}
          />
        }
      >
        <AsyncState kind="empty" variant="embedded" title={t("support-empty")} />
      </Show>
    </SupportSection>
  );
}

export function notifications(
  notifications: readonly AdminPlayerSupportNotificationResponse[],
): JSX.Element {
  return (
    <SupportSection
      id="support-notifications-title"
      title={t("support-notifications-title")}
      count={notifications.length}
    >
      <Show
        when={notifications.length === 0}
        fallback={
          <ColumnTable
            layout="admin-support-notifications"
            widths={[18, 10, 14, 12, 12, 18, 16]}
            rows={notifications}
            columns={NOTIFICATION_COLUMNS}
          />
        }
      >
        <AsyncState kind="empty" variant="embedded" title={t("support-empty")} />
      </Show>
    </SupportSection>
  );
}

/** 支持页各分区共用的卡片表；首列在手机卡片里整行展示。 */
function ColumnTable<R>(props: {
  readonly layout: string;
  readonly widths: readonly number[];
  readonly rows: readonly R[];
  readonly columns: readonly Column<R>[];
}): JSX.Element {
  return (
    <div class="ui-table-wrap">
      <table class="ui-table ui-card-table admin-support-table">
        <TableColumns layout={props.layout} widths={props.widths} />
        <thead>
          <tr>
            <For each={props.columns} keyed={false}>
              {(column) => <th scope="col">{column().label()}</th>}
            </For>
          </tr>
        </thead>
        <tbody>
          <For each={props.rows} keyed={false}>
            {(row) => (
              <tr>
                <For each={props.columns} keyed={false}>
                  {(column) => (
                    <td
                      class={column() === props.columns[0] ? "ui-card-table__full" : undefined}
                      data-label={column().label()}
                    >
                      {column().cell(row)}
                    </td>
                  )}
                </For>
              </tr>
            )}
          </For>
        </tbody>
      </table>
    </div>
  );
}

interface SupportSectionProps {
  readonly id: string;
  readonly title: string;
  readonly count: number;
  readonly open?: boolean;
  readonly children: JSX.Element;
}

/** 支持分区外壳：details 折叠，summary 里显示标题与条数；手机上只默认展开出价与成交。 */
function SupportSection(props: SupportSectionProps): JSX.Element {
  return (
    <section class="ui-section admin-support-section" aria-labelledby={props.id}>
      <details class="admin-support-section__details" open={props.open === true}>
        <summary class="admin-support-section__summary">
          <h2 id={props.id}>{props.title}</h2>
          <span class="admin-support-section__count">{props.count}</span>
        </summary>
        {props.children}
      </details>
    </section>
  );
}

/** 拍品 UUID 在固定列宽下会被省略；用截断文本补完整值浮层，链接本身保留唯一焦点。 */
function lotLink(auctionId: string, lotId: string): JSX.Element {
  return (
    <Link href={`/auctions/${auctionId}/lots`}>
      <TruncatedText value={lotId} focusable={false} portal={true} />
    </Link>
  );
}
