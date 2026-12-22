// 购买确认页：核对标价与 COD 口径，提交冻结的购买命令；结果未知时只允许原样重放。

import type { ListingDetailV2 } from "@auction/contracts/dto/public/consignment/listing-v2";
import { createValueMemo } from "@auction/web-shared/reactive/memo";
import { Link, type RoutePageProps, useRouter } from "@auction/web-shared/router";
import { AsyncState } from "@auction/web-shared/ui/components/async-state";
import { KvRow } from "@auction/web-shared/ui/components/kv";
import { Notice } from "@auction/web-shared/ui/components/notice";
import { formatCreditAmount } from "@auction/web-shared/ui/format";
import { t } from "@auction/web-shared/ui/i18n";
import type { JSX } from "@solidjs/web";
import { Match, Show, Switch } from "solid-js";

import { commandErrorOutcomeUncertain } from "../../api/commands";
import { fetchConsignmentDetailV2, purchaseBusinessRejected } from "../../api/consignment-orders";
import type { ConsignmentPrivateError } from "../../api/consignment-private";
import { consignmentEnabled, useConsignmentCapability } from "./capability";
import { EquipmentPanel } from "./detail";
import { consignmentWorldLabel } from "./filters";
import { purchaseQuote } from "./order-amounts";
import { orderHref, purchaseErrorKey, purchaseHref } from "./order-labels";
import { consignmentErrorMessage, PrivateConsignmentPage } from "./private-page";
import { type PurchasePending, usePurchasePending } from "./purchase-pending";
import { ConsignmentCapabilityGate, ConsignmentReadNotice, SellerName } from "./read-view";
import { useConsignmentRefresh } from "./refresh";
import { createResultResource } from "./result-resource";

/** 路由 `/consignment/listings/:listing_id/purchase`：认证买家的购买确认页。 */
export function PurchaseConfirm(props: RoutePageProps): JSX.Element {
  return (
    <PrivateConsignmentPage
      title={t("consignment-purchase-title")}
      heading
      back={{
        label: t("consignment-detail"),
        href: `/consignment/listings/${props.params.listing_id ?? ""}`,
      }}
    >
      {(_userId, canUse) => (
        <PurchasePanel listingId={props.params.listing_id ?? ""} canUse={canUse} />
      )}
    </PrivateConsignmentPage>
  );
}

function purchaseErrorMessage(error: ConsignmentPrivateError): string {
  // 不变量 1：结果未知不得读成失败，页面只提示原样重放。
  if (!purchaseBusinessRejected(error) && commandErrorOutcomeUncertain(error))
    return t("consignment-purchase-unknown");
  const key = purchaseErrorKey(error.code);
  return key === null ? consignmentErrorMessage(error) : t(key);
}

function PurchasePanel(props: {
  readonly listingId: string;
  readonly canUse: () => boolean;
}): JSX.Element {
  const router = useRouter();
  const capability = useConsignmentCapability();
  const enabled = createValueMemo(() => consignmentEnabled(capability()));
  const request = createValueMemo(() => (enabled() ? { listingId: props.listingId } : null));
  const read = createResultResource(
    request,
    async (requested, signal) =>
      requested === null ? null : fetchConsignmentDetailV2(requested.listingId, signal),
    (requested) => requested === request(),
  );
  const pending = usePurchasePending(props.canUse, (receipt) =>
    router.push(orderHref(receipt.contract_id)),
  );
  const refresh = () => {
    capability.refresh();
    if (enabled() && !pending.busy()) read.restart();
  };
  useConsignmentRefresh(enabled, refresh);

  return (
    <>
      <PurchaseRecovery pending={pending} canUse={props.canUse()} listingId={props.listingId} />
      <ConsignmentCapabilityGate capability={capability()} onRetry={() => capability.refresh()}>
        <Switch fallback={<AsyncState kind="loading" title={t("data-loading")} detail="" />}>
          <Match when={read.error()}>
            {(error) => <ConsignmentReadNotice error={error()} onRetry={refresh} />}
          </Match>
          <Match when={read.value()}>
            {(value) => (
              <PurchaseSummary
                detail={value()}
                disabled={!value().summary.purchasable || !props.canUse() || pending.blocked()}
                onConfirm={() => {
                  const { listing_id, version, price } = value().summary;
                  pending.submit({ listing_id, expected_version: version, expected_price: price });
                }}
              />
            )}
          </Match>
        </Switch>
      </ConsignmentCapabilityGate>
    </>
  );
}

/** 未决购买的恢复入口：只读取冻结记录原样重放，从不分配新命令 ID。 */
function PurchaseRecovery(props: {
  readonly pending: PurchasePending;
  readonly canUse: boolean;
  readonly listingId: string;
}): JSX.Element {
  return (
    <>
      <Show when={props.pending.record()}>
        {(record) => (
          <section
            class="ui-panel ui-panel--status-warn public-consignment-account__pending"
            aria-label={t("consignment-purchase-unknown")}
          >
            <p role="status">
              {props.pending.busy() ? t("data-loading") : t("consignment-purchase-unknown")}
            </p>
            <button
              class="ui-button"
              type="button"
              disabled={props.pending.busy() || !props.canUse}
              onClick={() => props.pending.retry()}
            >
              {t("consignment-purchase-retry")}
            </button>
            <Show when={record().listing_id !== props.listingId}>
              <Link class="ui-button" href={purchaseHref(record().listing_id)}>
                {t("consignment-detail")}
              </Link>
            </Show>
          </section>
        )}
      </Show>
      <Show when={props.pending.error()}>
        {(error) => <Notice tone="danger">{purchaseErrorMessage(error())}</Notice>}
      </Show>
    </>
  );
}

function PurchaseSummary(props: {
  readonly detail: ListingDetailV2;
  readonly disabled: boolean;
  readonly onConfirm: () => void;
}): JSX.Element {
  const summary = () => props.detail.summary;
  const quote = () => purchaseQuote(summary().world_id, summary().price);
  return (
    <article class="ui-panel public-consignment-listing public-consignment-listing--purchase">
      <EquipmentPanel equipment={props.detail.equipment} />
      <dl class="ui-kv">
        <div class="ui-kv__row">
          <dt class="ui-kv__term">{t("consignment-seller")}</dt>
          <SellerName listing={summary()} />
        </div>
        <KvRow term={t("consignment-world")}>{consignmentWorldLabel(summary().world_id)}</KvRow>
        <KvRow term={t("consignment-price")}>{formatCreditAmount(quote().price)}</KvRow>
        <Show when={quote().carrierCredit > 0}>
          <KvRow term={t("consignment-purchase-carrier")}>
            {formatCreditAmount(quote().carrierCredit)}
          </KvRow>
        </Show>
        <KvRow term={t("consignment-purchase-cod")}>{formatCreditAmount(quote().codGross)}</KvRow>
      </dl>
      <Notice tone="info">
        {summary().world_id === "isekai"
          ? t("consignment-purchase-explain-isekai")
          : t("consignment-purchase-explain-main")}
      </Notice>
      {/* 不可购买时不渲染按钮，只说明原因，避免出现无法操作的置灰主按钮。 */}
      <Show
        when={summary().purchasable}
        fallback={<Notice tone="warning">{t("consignment-purchase-unavailable")}</Notice>}
      >
        <button
          type="button"
          class="ui-button ui-button--primary"
          disabled={props.disabled}
          onClick={() => props.onConfirm()}
        >
          {t("consignment-purchase-action")}
        </button>
      </Show>
    </article>
  );
}
