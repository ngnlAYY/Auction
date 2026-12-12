// 路由 `/consignment/offers`：登录用户的砍价中心（收到的报价 + 发出的报价）与寄售 MM 邮件通知设置。

import type { ListingOfferDto } from "@auction/contracts/dto/public/consignment";
import { createUuidV4 } from "@auction/web-shared/platform/uuid";
import { createCell } from "@auction/web-shared/reactive/cell";
import { createTaskResource } from "@auction/web-shared/reactive/resource";
import { createTaskScope } from "@auction/web-shared/reactive/tasks";
import { Link } from "@auction/web-shared/router";
import { AsyncState } from "@auction/web-shared/ui/components/async-state";
import { Notice } from "@auction/web-shared/ui/components/notice";
import { Time } from "@auction/web-shared/ui/components/time";
import { formatCreditAmount } from "@auction/web-shared/ui/format";
import { t } from "@auction/web-shared/ui/i18n";
import type { JSX } from "@solidjs/web";
import { For, Match, Show, Switch } from "solid-js";

import {
  acceptListingOffer,
  fetchMyOffers,
  interactionWriteRejected,
  rejectListingOffer,
  withdrawListingOffer,
} from "../../api/consignment-interaction";
import { CONSIGNMENT_REJECT_NOTE_MAX_BYTES, normalizeSafeNote } from "../../api/consignment-note";
import type { ConsignmentPrivateError } from "../../api/consignment-private";
import { consignmentWorldLabel } from "./filters";
import {
  listingModeKey,
  offerCancelReasonKey,
  offerStateBadgeClass,
  offerStateKey,
} from "./labels";
import { NotificationPreferencePanel } from "./notification-preference";
import { orderHref } from "./order-labels";
import {
  consignmentErrorMessage,
  ownedConsignmentHref,
  PrivateConsignmentPage,
  PrivateReadError,
} from "./private-page";
import { NoteField } from "./registration-controls";

interface PendingAction {
  readonly offerId: string;
  readonly commandId: string;
  readonly action: "accept" | "reject" | "withdraw";
  readonly note: string | null;
}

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
  const tasks = createTaskScope();
  const busy = createCell(false);
  const feedback = createCell<ConsignmentPrivateError | null>(null);
  const statusBanner = createCell<string | null>(null);
  const pending = createCell<PendingAction | null>(null);
  const rejectTargetId = createCell<string | null>(null);
  const rejectNote = createCell("");

  const parsedRejectNote = () => normalizeSafeNote(rejectNote(), CONSIGNMENT_REJECT_NOTE_MAX_BYTES);

  const act = (offerId: string, action: "accept" | "reject" | "withdraw") => {
    if (!props.canUse() || busy.peek() || !tasks.alive()) return;
    let frozen = pending.peek();
    if (frozen === null || frozen.offerId !== offerId || frozen.action !== action) {
      const note = parsedRejectNote();
      if (action === "reject" && !note.ok) return;
      frozen = {
        offerId,
        action,
        commandId: createUuidV4(),
        note: action === "reject" && note.ok ? note.value : null,
      };
      pending.set(frozen);
    }
    const active = frozen;
    busy.set(true);
    feedback.set(null);
    statusBanner.set(null);
    tasks.spawn(async (context) => {
      const res =
        active.action === "withdraw"
          ? await withdrawListingOffer(
              props.userId,
              active.offerId,
              { command_id: active.commandId },
              context.signal,
            )
          : active.action === "accept"
            ? await acceptListingOffer(
                props.userId,
                active.offerId,
                { command_id: active.commandId },
                context.signal,
              )
            : await rejectListingOffer(
                props.userId,
                active.offerId,
                {
                  command_id: active.commandId,
                  ...(active.note !== null ? { decision_note: active.note } : {}),
                },
                context.signal,
              );
      if (!context.alive()) return;
      busy.set(false);
      if (res.ok) {
        pending.set(null);
        rejectTargetId.set(null);
        rejectNote.set("");
        statusBanner.set(t("consignment-offer-updated-notice"));
        refresh.set(refresh.peek() + 1);
      } else {
        feedback.set(res.error);
        if (interactionWriteRejected(res.error)) {
          pending.set(null);
          refresh.set(refresh.peek() + 1);
        }
      }
    });
  };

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
      <Show when={feedback()}>
        {(error) => <Notice tone="danger">{consignmentErrorMessage(error())}</Notice>}
      </Show>
      <Show when={statusBanner()}>{(message) => <Notice tone="info">{message()}</Notice>}</Show>
      <Show when={pending()}>
        {(frozen) => (
          <div
            class="ui-panel ui-panel--status-warn public-consignment-account__pending"
            role="status"
          >
            <p>{t("consignment-pending")}</p>
            <button
              class="ui-button ui-button--sm"
              type="button"
              disabled={busy()}
              onClick={() => act(frozen().offerId, frozen().action)}
            >
              {t("data-retry")}
            </button>
          </div>
        )}
      </Show>
      <Switch fallback={<AsyncState kind="loading" title={t("data-loading")} detail="" />}>
        <Match when={readError()}>
          {(error) => (
            <PrivateReadError error={error()} retry={() => refresh.set(refresh.peek() + 1)} />
          )}
        </Match>
        <Match when={data()}>
          {(summary) => (
            <>
              <OfferSection
                title={t("consignment-offers-received")}
                offers={summary().received}
                isSeller={true}
                busy={busy() || pending() !== null}
                rejectTargetId={rejectTargetId()}
                rejectNote={rejectNote()}
                rejectInvalid={!parsedRejectNote().ok}
                onAccept={(id) => act(id, "accept")}
                onWithdraw={(id) => act(id, "withdraw")}
                onToggleReject={(id) => {
                  rejectNote.set("");
                  rejectTargetId.set(rejectTargetId() === id ? null : id);
                }}
                onRejectNoteInput={rejectNote.set}
                onSubmitReject={(id) => act(id, "reject")}
              />
              <OfferSection
                title={t("consignment-offers-sent")}
                offers={summary().sent}
                isSeller={false}
                busy={busy() || pending() !== null}
                rejectTargetId={null}
                rejectNote=""
                rejectInvalid={false}
                onAccept={(id) => act(id, "accept")}
                onWithdraw={(id) => act(id, "withdraw")}
                onToggleReject={() => undefined}
                onRejectNoteInput={() => undefined}
                onSubmitReject={() => undefined}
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
  readonly busy: boolean;
  readonly rejectTargetId: string | null;
  readonly rejectNote: string;
  readonly rejectInvalid: boolean;
  readonly onAccept: (id: string) => void;
  readonly onWithdraw: (id: string) => void;
  readonly onToggleReject: (id: string) => void;
  readonly onRejectNoteInput: (value: string) => void;
  readonly onSubmitReject: (id: string) => void;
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
                <Show when={item().note}>
                  {(note) => <p class="public-consignment-note__body">{note()}</p>}
                </Show>
                <Show when={item().decision_note}>
                  {(note) => (
                    <p class="public-consignment-offers__decision">
                      {`${t("consignment-offer-reject-reason-prefix")} ${note()}`}
                    </p>
                  )}
                </Show>
                <Show when={item().cancel_reason}>
                  {(reason) => (
                    <p class="public-consignment-offers__decision">
                      {t(offerCancelReasonKey(reason()))}
                    </p>
                  )}
                </Show>
                <Show when={item().contract_id}>
                  {(contractId) => (
                    <Link
                      class="ui-button ui-button--sm public-consignment-offers__order-link"
                      href={orderHref(contractId())}
                    >
                      {t("consignment-offer-view-order")}
                    </Link>
                  )}
                </Show>
                <Show when={item().state === "pending"}>
                  <div class="public-consignment-offers__actions">
                    <Show when={!props.isSeller}>
                      <button
                        class="ui-button ui-button--sm"
                        type="button"
                        disabled={props.busy}
                        onClick={() => props.onWithdraw(item().offer_id)}
                      >
                        {t("consignment-offer-withdraw")}
                      </button>
                    </Show>
                    <Show when={props.isSeller}>
                      <button
                        class="ui-button ui-button--sm"
                        type="button"
                        disabled={props.busy}
                        onClick={() => props.onAccept(item().offer_id)}
                      >
                        {t("consignment-offer-accept")}
                      </button>
                      <button
                        class="ui-button ui-button--sm"
                        type="button"
                        disabled={props.busy}
                        onClick={() => props.onToggleReject(item().offer_id)}
                      >
                        {t("consignment-offer-reject")}
                      </button>
                    </Show>
                  </div>
                  <Show when={props.isSeller && props.rejectTargetId === item().offer_id}>
                    <div class="public-consignment-offers__reject-box">
                      <NoteField
                        id={`my-reject-note-${item().offer_id}`}
                        value={props.rejectNote}
                        maxBytes={CONSIGNMENT_REJECT_NOTE_MAX_BYTES}
                        onInput={props.onRejectNoteInput}
                      />
                      <button
                        class="ui-button ui-button--sm"
                        type="button"
                        disabled={props.busy || props.rejectInvalid}
                        onClick={() => props.onSubmitReject(item().offer_id)}
                      >
                        {t("consignment-offer-reject-confirm")}
                      </button>
                    </div>
                  </Show>
                </Show>
              </li>
            )}
          </For>
        </ul>
      </Show>
    </section>
  );
}
