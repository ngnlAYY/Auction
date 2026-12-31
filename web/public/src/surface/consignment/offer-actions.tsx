// 报价的撤回、接受与拒绝：冻结草稿的决定流程，以及报价条目共用的尾部内容与动作。

import type { ListingOfferDto } from "@auction/contracts/dto/public/consignment";
import { createUuidV4 } from "@auction/web-shared/platform/uuid";
import { createCell } from "@auction/web-shared/reactive/cell";
import { createTaskScope } from "@auction/web-shared/reactive/tasks";
import { Link } from "@auction/web-shared/router";
import { t } from "@auction/web-shared/ui/i18n";
import type { JSX } from "@solidjs/web";
import { Show } from "solid-js";

import {
  acceptListingOffer,
  interactionWriteRejected,
  rejectListingOffer,
  withdrawListingOffer,
} from "../../api/consignment-interaction";
import { CONSIGNMENT_REJECT_NOTE_MAX_BYTES, normalizeSafeNote } from "../../api/consignment-note";
import type { ConsignmentPrivateError } from "../../api/consignment-private";
import { offerCancelReasonKey } from "./labels";
import { orderHref } from "./order-labels";
import { NoteField } from "./registration-controls";

interface OfferDecisionDraft {
  readonly offerId: string;
  readonly commandId: string;
  readonly action: "withdraw" | "accept" | "reject";
  readonly note: string | null;
}

/**
 * 页内决定宿主；`busy`、`feedback`、`statusBanner` 与 `tasks` 同时供同一面板的其他写命令使用，
 * 保证同一面板一次只发送一个写命令。
 * 不变量 1：结果未知时保留冻结草稿，同一报价的同一动作原样重送。
 * `onDone` 收到受理回执涉及的订单 ID（没有订单时为 null）。
 */
export function useOfferDecision(
  host: { readonly userId: string; readonly canUse: () => boolean },
  events: {
    readonly onDone: (contractId: string | null) => void;
    readonly onRejected: () => void;
  },
) {
  const tasks = createTaskScope();
  const busy = createCell(false);
  const feedback = createCell<ConsignmentPrivateError | null>(null);
  const statusBanner = createCell<string | null>(null);
  const pending = createCell<OfferDecisionDraft | null>(null);
  const rejectTargetId = createCell<string | null>(null);
  const rejectNote = createCell("");

  const parsedRejectNote = () => normalizeSafeNote(rejectNote(), CONSIGNMENT_REJECT_NOTE_MAX_BYTES);

  const act = (offerId: string, action: OfferDecisionDraft["action"]) => {
    if (!host.canUse() || busy.peek() || !tasks.alive()) return;
    let draft = pending.peek();
    const replay = draft !== null && draft.offerId === offerId && draft.action === action;
    if (draft === null || !replay) {
      const note = parsedRejectNote();
      if (action === "reject" && !note.ok) return;
      draft = {
        offerId,
        action,
        commandId: createUuidV4(),
        note: action === "reject" && note.ok ? note.value : null,
      };
      pending.set(draft);
    }
    const frozen = draft;
    busy.set(true);
    feedback.set(null);
    statusBanner.set(null);
    tasks.spawn(async (context) => {
      const res =
        frozen.action === "withdraw"
          ? await withdrawListingOffer(
              host.userId,
              frozen.offerId,
              { command_id: frozen.commandId },
              context.signal,
            )
          : frozen.action === "accept"
            ? await acceptListingOffer(
                host.userId,
                frozen.offerId,
                { command_id: frozen.commandId },
                context.signal,
              )
            : await rejectListingOffer(
                host.userId,
                frozen.offerId,
                {
                  command_id: frozen.commandId,
                  ...(frozen.note !== null ? { decision_note: frozen.note } : {}),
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
        events.onDone("contract_id" in res.value ? res.value.contract_id : null);
      } else {
        feedback.set(res.error);
        if (interactionWriteRejected(res.error, replay)) {
          pending.set(null);
          events.onRejected();
        }
      }
    });
  };

  return {
    tasks,
    busy,
    feedback,
    statusBanner,
    act,
    hasPending: () => pending() !== null,
    /** 条目动作在发送中或有未决决定时一律停用。 */
    locked: () => busy() || pending() !== null,
    /** 结果未知、等待原样重送。 */
    unresolved: () => pending() !== null && !busy(),
    retry: () => {
      const draft = pending.peek();
      if (draft !== null) act(draft.offerId, draft.action);
    },
    rejectOpen: (offerId: string) => rejectTargetId() === offerId,
    toggleReject: (offerId: string) => {
      rejectNote.set("");
      rejectTargetId.set(rejectTargetId() === offerId ? null : offerId);
    },
    rejectNote: () => rejectNote(),
    setRejectNote: (value: string) => rejectNote.set(value),
    rejectInvalid: () => !parsedRejectNote().ok,
  };
}

/** 报价列表与条目读取的决定状态。 */
export type OfferDecision = ReturnType<typeof useOfferDecision>;

/** 报价条目在抬头与元信息之后的部分：备注、决定说明、订单链接、待处理动作与拒绝输入框。 */
export function OfferTail(props: {
  readonly offer: ListingOfferDto;
  readonly isSeller: boolean;
  readonly decision: OfferDecision;
  readonly noteIdPrefix: string;
  readonly orderLinkClass: string;
}): JSX.Element {
  return (
    <>
      <Show when={props.offer.note}>
        {(note) => <p class="public-consignment-note__body">{note()}</p>}
      </Show>
      <Show when={props.offer.decision_note}>
        {(note) => (
          <p class="public-consignment-offers__decision">
            {`${t("consignment-offer-reject-reason-prefix")} ${note()}`}
          </p>
        )}
      </Show>
      <Show when={props.offer.cancel_reason}>
        {(reason) => (
          <p class="public-consignment-offers__decision">{t(offerCancelReasonKey(reason()))}</p>
        )}
      </Show>
      <Show when={props.offer.contract_id}>
        {(contractId) => (
          <Link class={props.orderLinkClass} href={orderHref(contractId())}>
            {t("consignment-offer-view-order")}
          </Link>
        )}
      </Show>
      <Show when={props.offer.state === "pending"}>
        <div class="public-consignment-offers__actions">
          <Show when={!props.isSeller}>
            <button
              class="ui-button ui-button--sm"
              type="button"
              disabled={props.decision.locked()}
              onClick={() => props.decision.act(props.offer.offer_id, "withdraw")}
            >
              {t("consignment-offer-withdraw")}
            </button>
          </Show>
          <Show when={props.isSeller}>
            <button
              class="ui-button ui-button--sm"
              type="button"
              disabled={props.decision.locked()}
              onClick={() => props.decision.act(props.offer.offer_id, "accept")}
            >
              {t("consignment-offer-accept")}
            </button>
            <button
              class="ui-button ui-button--sm"
              type="button"
              disabled={props.decision.locked()}
              onClick={() => props.decision.toggleReject(props.offer.offer_id)}
            >
              {t("consignment-offer-reject")}
            </button>
          </Show>
        </div>
        {/* 不变量 1：结果未知时重送的是冻结说明，撤下仍可编辑的输入框，避免所见与所发不一致。 */}
        <Show
          when={
            props.isSeller &&
            props.decision.rejectOpen(props.offer.offer_id) &&
            !props.decision.unresolved()
          }
        >
          <div class="public-consignment-offers__reject-box">
            <NoteField
              id={`${props.noteIdPrefix}-${props.offer.offer_id}`}
              label={t("consignment-offer-reject-note-label")}
              value={props.decision.rejectNote()}
              maxBytes={CONSIGNMENT_REJECT_NOTE_MAX_BYTES}
              onInput={props.decision.setRejectNote}
            />
            <button
              class="ui-button ui-button--sm"
              type="button"
              disabled={props.decision.locked() || props.decision.rejectInvalid()}
              onClick={() => props.decision.act(props.offer.offer_id, "reject")}
            >
              {t("consignment-offer-reject-confirm")}
            </button>
          </div>
        </Show>
      </Show>
    </>
  );
}
