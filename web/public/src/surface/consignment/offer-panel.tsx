// 寄售与非寄售挂单的砍价面板：买家可发起或撤回报价，卖家可查看并同意/拒绝报价。

import type { ListingOfferDto } from "@auction/contracts/dto/public/consignment";
import { createUuidV4 } from "@auction/web-shared/platform/uuid";
import { createCell } from "@auction/web-shared/reactive/cell";
import { createTaskResource } from "@auction/web-shared/reactive/resource";
import { Link } from "@auction/web-shared/router";
import { AsyncState } from "@auction/web-shared/ui/components/async-state";
import { Notice } from "@auction/web-shared/ui/components/notice";
import { Time } from "@auction/web-shared/ui/components/time";
import { formatCreditAmount } from "@auction/web-shared/ui/format";
import { t } from "@auction/web-shared/ui/i18n";
import type { JSX } from "@solidjs/web";
import { createEffect, For, Match, Show, Switch } from "solid-js";

import {
  createListingOffer,
  fetchListingOffers,
  interactionWriteRejected,
} from "../../api/consignment-interaction";
import { CONSIGNMENT_NOTE_MAX_BYTES, normalizeSafeNote } from "../../api/consignment-note";
import { offerStateBadgeClass, offerStateKey } from "./labels";
import { type OfferDecision, OfferTail, useOfferDecision } from "./offer-actions";
import { orderHref } from "./order-labels";
import { PendingRetryPanel } from "./pending-view";
import { consignmentErrorMessage, PrivateReadError } from "./private-page";
import { NoteField } from "./registration-controls";
import { listingPrice } from "./registration-input";

interface OfferCreateDraft {
  readonly commandId: string;
  readonly price: number;
  readonly note: string | null;
}

/** 挂单砍价列表与买家/卖家交互动作；`isSeller` 为未指定时按返回记录的 `seller_user_id` 推断。 */
export function ListingOffersPanel(props: {
  readonly userId: string;
  readonly listingId: string;
  readonly listingPrice: number;
  readonly allowOffers: boolean;
  readonly canCreateOffer: boolean;
  readonly isSeller?: boolean | undefined;
  readonly canUse: () => boolean;
  readonly onMutated: () => void;
  /** 接受报价生成订单后的去处；给出时由调用页接管，不再显示订单链接，也不触发重读。 */
  readonly onAccepted?: (contractId: string) => void;
  /** 报价决定是否仍在发送或结果未知；面板卸载时回到 false。 */
  readonly onDecisionPending?: (pending: boolean) => void;
}): JSX.Element {
  const version = createCell(0);
  const offers = createTaskResource(
    () => (props.canUse() ? ([props.listingId, version()] as const) : null),
    async (requested, context) =>
      requested === null ? null : fetchListingOffers(props.userId, requested[0], context.signal),
  );
  const acceptedContractId = createCell<string | null>(null);

  const offerPriceInput = createCell("");
  const offerNoteInput = createCell("");
  const createDraft = createCell<OfferCreateDraft | null>(null);

  const list = () => {
    const res = offers();
    return res?.ok ? res.value.offers : null;
  };
  const readError = () => {
    const res = offers();
    return res?.ok === false ? res.error : null;
  };
  const inferredSeller = () => {
    if (props.isSeller !== undefined) return props.isSeller;
    return list()?.some((row) => row.seller_user_id === props.userId) ?? false;
  };
  const hasMyPendingOffer = () =>
    (list() ?? []).some((row) => row.buyer_user_id === props.userId && row.state === "pending");

  const parsedPrice = () => listingPrice(offerPriceInput(), 1, props.listingPrice - 1);
  const priceInvalid = () => offerPriceInput() !== "" && parsedPrice() === null;
  const priceHintId = () => `offer-price-${props.listingId}-hint`;
  const priceErrorId = () => `offer-price-${props.listingId}-error`;
  const parsedCreateNote = () => normalizeSafeNote(offerNoteInput(), CONSIGNMENT_NOTE_MAX_BYTES);

  const reloadAll = () => {
    version.set(version.peek() + 1);
    props.onMutated();
  };
  const decision = useOfferDecision(props, {
    onDone: (contractId) => {
      if (contractId !== null && props.onAccepted !== undefined) {
        props.onAccepted(contractId);
        return;
      }
      if (contractId !== null) acceptedContractId.set(contractId);
      reloadAll();
    },
    onRejected: () => version.set(version.peek() + 1),
  });
  createEffect(
    () => decision.hasPending(),
    (pending) => {
      if (!pending) return;
      const report = props.onDecisionPending;
      report?.(true);
      return () => report?.(false);
    },
  );
  // 发起报价与决定报价共用同一组发送状态。
  const { tasks, busy, feedback, statusBanner } = decision;

  const submitCreate = () => {
    if (!props.canUse() || busy.peek() || !tasks.alive()) return;
    let draft = createDraft.peek();
    const replay = draft !== null;
    if (draft === null) {
      const amount = parsedPrice();
      const note = parsedCreateNote();
      if (amount === null || !note.ok) return;
      draft = { commandId: createUuidV4(), price: amount, note: note.value };
      createDraft.set(draft);
    }
    const frozen = draft;
    busy.set(true);
    feedback.set(null);
    statusBanner.set(null);
    tasks.spawn(async (context) => {
      const res = await createListingOffer(
        props.userId,
        props.listingId,
        {
          command_id: frozen.commandId,
          offered_price: frozen.price,
          ...(frozen.note !== null ? { note: frozen.note } : {}),
        },
        context.signal,
      );
      if (!context.alive()) return;
      busy.set(false);
      if (res.ok) {
        createDraft.set(null);
        offerPriceInput.set("");
        offerNoteInput.set("");
        statusBanner.set(t("consignment-offer-created-notice"));
        reloadAll();
      } else {
        feedback.set(res.error);
        if (interactionWriteRejected(res.error, replay)) createDraft.set(null);
      }
    });
  };

  return (
    <section
      class="ui-panel ui-panel--raised public-consignment-offers"
      aria-label={t("consignment-offers-section")}
    >
      <h3>{t("consignment-offers-section")}</h3>
      <Show when={feedback()}>
        {(error) => <Notice tone="danger">{consignmentErrorMessage(error())}</Notice>}
      </Show>
      <Show when={statusBanner()}>{(message) => <Notice tone="info">{message()}</Notice>}</Show>
      <Show when={acceptedContractId()}>
        {(contractId) => (
          <Notice tone="info">
            <Link class="ui-button ui-button--sm" href={orderHref(contractId())}>
              {t("consignment-offer-view-order")}
            </Link>
          </Notice>
        )}
      </Show>
      <Show when={createDraft()}>
        {(draft) => (
          <PendingRetryPanel
            busy={busy()}
            label={`${t("data-retry")} (${formatCreditAmount(draft().price)})`}
            buttonClass="ui-button ui-button--sm"
            onRetry={submitCreate}
          />
        )}
      </Show>
      <Show when={decision.hasPending()}>
        <PendingRetryPanel
          busy={busy()}
          label={t("data-retry")}
          buttonClass="ui-button ui-button--sm"
          onRetry={decision.retry}
        />
      </Show>
      <Switch fallback={<AsyncState kind="loading" title={t("data-loading")} detail="" />}>
        <Match when={readError()}>
          {(error) => (
            <PrivateReadError error={error()} retry={() => version.set(version.peek() + 1)} />
          )}
        </Match>
        <Match when={list()}>
          {(rows) => (
            <>
              <Show
                when={rows().length > 0}
                fallback={
                  <AsyncState
                    kind="empty"
                    variant="embedded"
                    title={t("consignment-offers-empty")}
                  />
                }
              >
                {/* biome-ignore lint/a11y/noRedundantRoles: list-style:none 保持列表语义 */}
                <ul class="public-consignment-offers__list" role="list">
                  <For each={rows()} keyed={(item) => item.offer_id}>
                    {(item) => (
                      <OfferRow offer={item()} isSeller={inferredSeller()} decision={decision} />
                    )}
                  </For>
                </ul>
              </Show>
              <Show
                when={
                  !inferredSeller() &&
                  props.allowOffers &&
                  props.canCreateOffer &&
                  !hasMyPendingOffer() &&
                  props.listingPrice > 1 &&
                  createDraft() === null
                }
              >
                <form
                  class="public-consignment-account__form public-consignment-offers__form"
                  onSubmit={(event) => {
                    event.preventDefault();
                    submitCreate();
                  }}
                >
                  <h4>{t("consignment-offer-create-title")}</h4>
                  <div class="public-consignment-register__field">
                    <label for={`offer-price-${props.listingId}`}>
                      {t("consignment-offer-price-label")}
                    </label>
                    <input
                      id={`offer-price-${props.listingId}`}
                      class="ui-input public-consignment-register__numeric-input"
                      inputmode="numeric"
                      autocomplete="off"
                      placeholder={t("consignment-price-placeholder")}
                      aria-invalid={priceInvalid() ? "true" : "false"}
                      aria-describedby={
                        priceInvalid() ? `${priceHintId()} ${priceErrorId()}` : priceHintId()
                      }
                      value={offerPriceInput()}
                      onInput={(event) => offerPriceInput.set(event.currentTarget.value)}
                    />
                    <p id={priceHintId()} class="ui-field__hint">
                      {t("consignment-offer-price-hint", {
                        max: formatCreditAmount(props.listingPrice - 1),
                      })}
                    </p>
                    <Show when={priceInvalid()}>
                      <p id={priceErrorId()} class="ui-field__error" role="alert">
                        {t("consignment-price-not-lower")}
                      </p>
                    </Show>
                  </div>
                  <NoteField
                    id={`offer-note-${props.listingId}`}
                    label={t("consignment-offer-note-label")}
                    value={offerNoteInput()}
                    onInput={offerNoteInput.set}
                  />
                  <button
                    class="ui-button ui-button--primary"
                    type="submit"
                    disabled={
                      busy() || !props.canUse() || parsedPrice() === null || !parsedCreateNote().ok
                    }
                  >
                    {t("consignment-offer-submit")}
                  </button>
                </form>
              </Show>
            </>
          )}
        </Match>
      </Switch>
    </section>
  );
}

function OfferRow(props: {
  readonly offer: ListingOfferDto;
  readonly isSeller: boolean;
  readonly decision: OfferDecision;
}): JSX.Element {
  return (
    <li class="ui-panel ui-panel--raised public-consignment-offers__item">
      <div class="public-consignment-offers__head">
        <strong class="public-consignment-offers__price">
          {formatCreditAmount(props.offer.offered_price)}
        </strong>
        <span class={offerStateBadgeClass(props.offer.state)}>
          {t(offerStateKey(props.offer.state))}
        </span>
      </div>
      <p class="public-consignment-offers__meta">
        {`${props.offer.buyer_name} · `}
        <Time value={props.offer.created_at} />
      </p>
      <OfferTail
        offer={props.offer}
        isSeller={props.isSeller}
        decision={props.decision}
        noteIdPrefix="reject-note"
        orderLinkClass="ui-button ui-button--sm"
      />
    </li>
  );
}
