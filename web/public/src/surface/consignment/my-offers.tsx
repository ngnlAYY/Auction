// 路由 `/consignment/offers`：登录用户的砍价中心（收到的报价 + 发出的报价）与寄售 MM 邮件通知设置。

import type { ListingOfferDto } from "@auction/contracts/dto/public/consignment";
import { createCell } from "@auction/web-shared/reactive/cell";
import { createTaskResource } from "@auction/web-shared/reactive/resource";
import { Link } from "@auction/web-shared/router";
import { AsyncState } from "@auction/web-shared/ui/components/async-state";
import { Notice } from "@auction/web-shared/ui/components/notice";
import { Time } from "@auction/web-shared/ui/components/time";
import { formatCreditAmount } from "@auction/web-shared/ui/format";
import { t } from "@auction/web-shared/ui/i18n";
import type { JSX } from "@solidjs/web";
import { For, Match, Show, Switch } from "solid-js";

import { fetchMyOffers } from "../../api/consignment-interaction";
import { consignmentWorldLabel } from "./filters";
import { listingModeKey, offerStateBadgeClass, offerStateKey } from "./labels";
import { NotificationPreferencePanel } from "./notification-preference";
import { type OfferDecision, OfferTail, useOfferDecision } from "./offer-actions";
import { PendingRetryPanel } from "./pending-view";
import {
  consignmentErrorMessage,
  ownedConsignmentHref,
  PrivateConsignmentPage,
  PrivateReadError,
} from "./private-page";

/** `/consignment/offers` 页面入口。 */
export function MyOffersPage(): JSX.Element {
  return (
    <PrivateConsignmentPage title={t("consignment-offers")} account>
      {(userId, canUse) => <MyOffersView userId={userId} canUse={canUse} />}
    </PrivateConsignmentPage>
  );
}

function MyOffersView(props: {
  readonly userId: string;
  readonly canUse: () => boolean;
}): JSX.Element {
  const refresh = createCell(0);
  const read = createTaskResource(
    () => (props.canUse() ? refresh() : null),
    async (gen, context) => (gen === null ? null : fetchMyOffers(props.userId, context.signal)),
  );
  const reload = () => refresh.set(refresh.peek() + 1);
  const decision = useOfferDecision(props, { onDone: reload, onRejected: reload });

  const data = () => {
    const res = read();
    return res?.ok ? res.value : null;
  };
  const readError = () => {
    const res = read();
    return res?.ok === false ? res.error : null;
  };

  return (
    <>
      <Show when={decision.feedback()}>
        {(error) => <Notice tone="danger">{consignmentErrorMessage(error())}</Notice>}
      </Show>
      <Show when={decision.statusBanner()}>
        {(message) => <Notice tone="info">{message()}</Notice>}
      </Show>
      <Show when={decision.hasPending()}>
        <PendingRetryPanel
          busy={decision.busy()}
          label={t("data-retry")}
          buttonClass="ui-button ui-button--sm"
          onRetry={decision.retry}
        />
      </Show>
      <Switch fallback={<AsyncState kind="loading" title={t("data-loading")} detail="" />}>
        <Match when={readError()}>
          {(error) => <PrivateReadError error={error()} retry={reload} />}
        </Match>
        <Match when={data()}>
          {(summary) => (
            <>
              <OfferSection
                title={t("consignment-offers-received")}
                offers={summary().received}
                isSeller={true}
                decision={decision}
              />
              <OfferSection
                title={t("consignment-offers-sent")}
                offers={summary().sent}
                isSeller={false}
                decision={decision}
              />
            </>
          )}
        </Match>
      </Switch>
      <NotificationPreferencePanel userId={props.userId} canUse={props.canUse} />
    </>
  );
}

function OfferSection(props: {
  readonly title: string;
  readonly offers: readonly ListingOfferDto[];
  readonly isSeller: boolean;
  readonly decision: OfferDecision;
}): JSX.Element {
  return (
    <section class="ui-panel ui-panel--raised public-consignment-offers" aria-label={props.title}>
      <h2>{props.title}</h2>
      <Show
        when={props.offers.length > 0}
        fallback={
          <AsyncState kind="empty" variant="embedded" title={t("consignment-offers-empty")} />
        }
      >
        {/* biome-ignore lint/a11y/noRedundantRoles: list-style:none 保持列表语义 */}
        <ul class="public-consignment-offers__list" role="list">
          <For each={props.offers} keyed={(item) => item.offer_id}>
            {(item) => (
              <li class="ui-panel ui-panel--raised public-consignment-offers__item">
                <div class="public-consignment-offers__head">
                  <div class="public-consignment-offers__title-group">
                    <Link
                      class="public-consignment-offers__title"
                      href={
                        props.isSeller
                          ? ownedConsignmentHref(item().listing_id)
                          : `/consignment/listings/${item().listing_id}`
                      }
                    >
                      {item().equipment_name}
                    </Link>
                    <span class={offerStateBadgeClass(item().state)}>
                      {t(offerStateKey(item().state))}
                    </span>
                  </div>
                  <span class="public-consignment-offers__price">
                    <span class="public-consignment-offers__price-label">
                      {t("consignment-offer-offered-short")}
                    </span>
                    {` ${formatCreditAmount(item().offered_price)} / `}
                    <span class="public-consignment-offers__price-label">
                      {t("consignment-offer-asking-short")}
                    </span>
                    {` ${formatCreditAmount(item().listing_price)}`}
                  </span>
                </div>
                <p class="public-consignment-offers__meta">
                  {`${consignmentWorldLabel(item().world_id)} · ${t(listingModeKey(item().listing_mode))} · `}
                  <Time value={item().created_at} />
                </p>
                <OfferTail
                  offer={item()}
                  isSeller={props.isSeller}
                  decision={props.decision}
                  noteIdPrefix="my-reject-note"
                  orderLinkClass="ui-button ui-button--sm public-consignment-offers__order-link"
                />
              </li>
            )}
          </For>
        </ul>
      </Show>
    </section>
  );
}
