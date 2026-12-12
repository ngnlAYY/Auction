// 卖家编辑本人挂单的公开备注与允许砍价开关弹窗。

import type { OwnedListingV2 } from "@auction/contracts/dto/public/consignment/listing-v2";
import { createUuidV4 } from "@auction/web-shared/platform/uuid";
import { createCell } from "@auction/web-shared/reactive/cell";
import { createTaskScope } from "@auction/web-shared/reactive/tasks";
import { Dialog } from "@auction/web-shared/ui/components/dialog";
import { Notice } from "@auction/web-shared/ui/components/notice";
import { t } from "@auction/web-shared/ui/i18n";
import type { JSX } from "@solidjs/web";
import { Show } from "solid-js";

import { interactionWriteRejected, updateListingDetails } from "../../api/consignment-interaction";
import { CONSIGNMENT_NOTE_MAX_BYTES, normalizeSafeNote } from "../../api/consignment-note";
import type { ConsignmentPrivateError } from "../../api/consignment-private";
import { consignmentErrorMessage } from "./private-page";
import { AllowOffersField, NoteField } from "./registration-controls";

interface DetailsAttempt {
  readonly commandId: string;
  readonly expectedVersion: number;
  readonly allowOffers: boolean;
  readonly note: string | null;
}

/** 卖家在本人挂单详情弹窗中更新公开备注与允许砍价开关。 */
export function DetailsEditorDialog(props: {
  readonly userId: string;
  readonly listing: OwnedListingV2;
  readonly canUse: () => boolean;
  readonly onUpdated: () => void;
  readonly onClose: () => void;
}): JSX.Element {
  const noteDraft = createCell(props.listing.note ?? "");
  const allowOffersDraft = createCell(props.listing.allow_offers);
  const busy = createCell(false);
  const feedback = createCell<ConsignmentPrivateError | null>(null);
  const pending = createCell<DetailsAttempt | null>(null);
  const tasks = createTaskScope();

  const parsedNote = () => normalizeSafeNote(noteDraft(), CONSIGNMENT_NOTE_MAX_BYTES);

  const transmit = (attempt: DetailsAttempt) => {
    if (!props.canUse() || busy.peek() || !tasks.alive()) return;
    busy.set(true);
    feedback.set(null);
    tasks.spawn(async (context) => {
      const res = await updateListingDetails(
        props.userId,
        props.listing.listing_id,
        {
          command_id: attempt.commandId,
          expected_version: attempt.expectedVersion,
          allow_offers: attempt.allowOffers,
          note: attempt.note,
        },
        context.signal,
      );
      if (!context.alive()) return;
      busy.set(false);
      if (res.ok) {
        pending.set(null);
        props.onUpdated();
      } else {
        feedback.set(res.error);
        if (interactionWriteRejected(res.error)) {
          pending.set(null);
          if (res.error.code === "stale_version" || res.error.code === "listing_not_active") {
            props.onUpdated();
          }
        }
      }
    });
  };

  const submit = () => {
    const existing = pending.peek();
    if (existing !== null) {
      transmit(existing);
      return;
    }
    const safeNote = parsedNote();
    if (!safeNote.ok) return;
    const attempt: DetailsAttempt = {
      commandId: createUuidV4(),
      expectedVersion: props.listing.version,
      allowOffers: allowOffersDraft.peek(),
      note: safeNote.value,
    };
    pending.set(attempt);
    transmit(attempt);
  };

  return (
    <Dialog
      title={t("consignment-edit-details")}
      closeLabel={t("dialog-cancel")}
      busy={busy()}
      onClose={props.onClose}
    >
      <Show when={feedback()}>
        {(error) => <Notice tone="danger">{consignmentErrorMessage(error())}</Notice>}
      </Show>
      <Show when={pending()}>
        <div
          class="ui-panel ui-panel--status-warn public-consignment-account__pending"
          role="status"
        >
          <p>{t("consignment-pending")}</p>
          <button
            class="ui-button ui-button--primary"
            type="button"
            disabled={busy()}
            onClick={submit}
          >
            {t("data-retry")}
          </button>
        </div>
      </Show>
      <form
        class="public-consignment-account__form"
        onSubmit={(event) => {
          event.preventDefault();
          submit();
        }}
      >
        <NoteField
          id={`edit-note-${props.listing.listing_id}`}
          value={noteDraft()}
          onInput={noteDraft.set}
        />
        <AllowOffersField
          id={`edit-allow-offers-${props.listing.listing_id}`}
          checked={allowOffersDraft()}
          onChange={allowOffersDraft.set}
        />
        <button
          class="ui-button ui-button--primary"
          type="submit"
          disabled={busy() || !props.canUse() || !parsedNote().ok || pending() !== null}
        >
          {t("consignment-save-details")}
        </button>
      </form>
    </Dialog>
  );
}
