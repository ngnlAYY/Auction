// 本人订单详情：按角色显示金额与各阶段，只读；非本人与不存在同为未找到。

import type { OrderV2 } from "@auction/contracts/dto/public/consignment/order-v2";
import { createValueMemo } from "@auction/web-shared/reactive/memo";
import type { RoutePageProps } from "@auction/web-shared/router";
import { AsyncState } from "@auction/web-shared/ui/components/async-state";
import { KvRow } from "@auction/web-shared/ui/components/kv";
import { Notice } from "@auction/web-shared/ui/components/notice";
import { Time } from "@auction/web-shared/ui/components/time";
import { formatCreditAmount } from "@auction/web-shared/ui/format";
import { t } from "@auction/web-shared/ui/i18n";
import type { JSX } from "@solidjs/web";
import { Match, Show, Switch } from "solid-js";

import { fetchOwnedOrder } from "../../api/consignment-orders";
import { validConsignmentUuid } from "../../api/consignment-private";
import { consignmentWorldLabel } from "./filters";
import { orderAmountRows } from "./order-amounts";
import { orderKindKey, orderRoleKey, orderStateKey, stageKey } from "./order-labels";
import { PrivateConsignmentPage, PrivateNotFound, PrivateReadError } from "./private-page";
import { useConsignmentRefresh } from "./refresh";
import { createResultResource } from "./result-resource";

/** 路由 `/consignment/orders/:contract_id`：认证的本人订单详情；非规范 UUID 直接按未找到处理。 */
export function OrderDetail(props: RoutePageProps): JSX.Element {
  const contractId = () => {
    const value = props.params.contract_id ?? "";
    return validConsignmentUuid(value) ? value : null;
  };
  return (
    <PrivateConsignmentPage
      title={t("consignment-order-detail")}
      heading
      back={{ label: t("consignment-orders"), href: "/consignment/orders" }}
    >
      {(userId, canUse) => (
        <Show
          when={contractId()}
          keyed
          fallback={
            <PrivateNotFound
              title={t("consignment-order-not-found")}
              href="/consignment/orders"
              label={t("consignment-orders")}
            />
          }
        >
          {(id) => <OrderView userId={userId} contractId={id} canUse={canUse} />}
        </Show>
      )}
    </PrivateConsignmentPage>
  );
}

function OrderView(props: {
  readonly userId: string;
  readonly contractId: string;
  readonly canUse: () => boolean;
}): JSX.Element {
  const request = createValueMemo(() => (props.canUse() ? { contractId: props.contractId } : null));
  const read = createResultResource(
    request,
    async (requested, signal) =>
      requested === null ? null : fetchOwnedOrder(props.userId, requested.contractId, signal),
    (requested) => props.canUse() && requested === request(),
  );
  // 订单阶段事件（consignment.order_stage_changed）没有公开订阅；页面只读权威接口，
  // 可见与恢复焦点时按固定间隔重读，不在浏览器重建订单状态机。
  useConsignmentRefresh(props.canUse, () => {
    if (props.canUse()) read.restart();
  });

  return (
    <>
      <div class="ui-toolbar">
        <button type="button" class="ui-button ui-button--sm" onClick={read.restart}>
          {t("consignment-order-refresh")}
        </button>
      </div>
      <Switch fallback={<AsyncState kind="loading" title={t("data-loading")} detail="" />}>
        <Match when={read.error()}>
          {(error) => (
            <PrivateReadError
              error={error()}
              retry={read.restart}
              notFound={{
                title: t("consignment-order-not-found"),
                href: "/consignment/orders",
                label: t("consignment-orders"),
              }}
            />
          )}
        </Match>
        <Match when={read.value()}>{(value) => <OrderBody order={value()} />}</Match>
      </Switch>
    </>
  );
}

function OrderBody(props: { readonly order: OrderV2 }): JSX.Element {
  const amounts = () => orderAmountRows(props.order);
  return (
    <section class="ui-panel public-consignment-account__detail">
      <h2>{t(orderStateKey(props.order.order_state))}</h2>
      <Show when={props.order.order_state === "reconcile"}>
        <Notice tone="info">{t("consignment-order-reconcile-note")}</Notice>
      </Show>
      <dl class="ui-kv">
        <KvRow term={t("consignment-order-kind")}>{t(orderKindKey(props.order.kind))}</KvRow>
        <KvRow term={t("consignment-order-role")}>{t(orderRoleKey(props.order.role))}</KvRow>
        <KvRow term={t("common-world")}>{consignmentWorldLabel(props.order.world)}</KvRow>
        <Show when={props.order.deadline_at}>
          {(deadline) => (
            <KvRow term={t("consignment-order-deadline")}>
              <Time value={deadline()} />
            </KvRow>
          )}
        </Show>
      </dl>
      <Show when={amounts()}>
        {(rows) => (
          <dl class="ui-kv">
            <KvRow term={t("consignment-price")}>{formatCreditAmount(rows().price)}</KvRow>
            <Show when={rows().codGross}>
              {(cod) => (
                <KvRow term={t("consignment-purchase-cod")}>{formatCreditAmount(cod())}</KvRow>
              )}
            </Show>
            {/* 手续费可为 0，只以 null 表示省略。 */}
            <Show when={rows().fee !== null}>
              <KvRow term={t("consignment-order-fee")}>{formatCreditAmount(rows().fee ?? 0)}</KvRow>
            </Show>
            <Show when={rows().sellerAmount !== null}>
              <KvRow term={t("consignment-order-seller-amount")}>
                {formatCreditAmount(rows().sellerAmount ?? 0)}
              </KvRow>
            </Show>
          </dl>
        )}
      </Show>
      <dl class="ui-kv">
        <KvRow term={t("consignment-order-stage-delivery")}>
          {t(stageKey(props.order.delivery_stage))}
        </KvRow>
        <Show when={props.order.payment_stage !== "not_applicable"}>
          <KvRow term={t("consignment-order-stage-payment")}>
            {t(stageKey(props.order.payment_stage))}
          </KvRow>
        </Show>
        <Show when={props.order.payout_stage !== "not_applicable"}>
          <KvRow term={t("consignment-order-stage-payout")}>
            {t(stageKey(props.order.payout_stage))}
          </KvRow>
        </Show>
        <Show when={props.order.refund_stage !== "not_applicable"}>
          <KvRow term={t("consignment-order-stage-refund")}>
            {t(stageKey(props.order.refund_stage))}
          </KvRow>
        </Show>
      </dl>
    </section>
  );
}
