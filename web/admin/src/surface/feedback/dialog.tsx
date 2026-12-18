// 反馈处置确认框：展示被处置的反馈，收集选填的内部备注。
// 处置不可撤销，也不会通知玩家；备注只对运营可见。提交与冻结由调用方负责。

import { createCell } from "@auction/web-shared/reactive/cell";
import { createValueMemo } from "@auction/web-shared/reactive/memo";
import { rustTrim } from "@auction/web-shared/text";
import { Dialog } from "@auction/web-shared/ui/components/dialog";
import { t } from "@auction/web-shared/ui/i18n";
import type { JSX } from "@solidjs/web";
import { Show } from "solid-js";

import {
  type AdminFeedbackDispositionKind,
  type AdminFeedbackEntry,
  MAX_FEEDBACK_NOTE_BYTES,
  validFeedbackNote,
} from "../../api/feedback";
import { feedbackCategoryLabel, feedbackSubmitterText } from "./labels";

const NOTE_INPUT_ID = "feedback-disposition-note";

/** 处置确认框；`onConfirm` 收到已 trim 的备注。 */
export function FeedbackDispositionDialog(props: {
  readonly entry: AdminFeedbackEntry;
  readonly disposition: AdminFeedbackDispositionKind;
  readonly blocked: boolean;
  readonly onClose: () => void;
  readonly onConfirm: (note: string) => void;
}): JSX.Element {
  const note = createCell("");
  const trimmed = createValueMemo(() => rustTrim(note()));
  const invalid = createValueMemo(() => !validFeedbackNote(trimmed()));
  const title = createValueMemo(() =>
    props.disposition === "resolved"
      ? t("feedback-dialog-title-resolve")
      : t("feedback-dialog-title-decline"),
  );
  return (
    <Dialog
      title={title()}
      closeLabel={t("feedback-cancel")}
      busy={props.blocked}
      onClose={() => props.onClose()}
    >
      <p class="admin-feedback__dialog-meta">
        {feedbackCategoryLabel(props.entry.category)} · {feedbackSubmitterText(props.entry)}
      </p>
      <div class="admin-feedback__body admin-feedback__body--preview">{props.entry.body}</div>
      <p class="ui-panel__note">{t("feedback-dialog-irreversible")}</p>
      <label class="ui-field" for={NOTE_INPUT_ID}>
        <span class="ui-field__label">{t("feedback-note-label")}</span>
        <input
          id={NOTE_INPUT_ID}
          class="ui-input"
          type="text"
          value={note()}
          aria-invalid={invalid() ? "true" : "false"}
          aria-describedby={
            invalid() ? "feedback-note-limit feedback-note-error" : "feedback-note-limit"
          }
          onInput={(event) => note.set(event.currentTarget.value)}
        />
      </label>
      <p id="feedback-note-limit" class="ui-panel__note">
        {t("feedback-note-limit", { maximum: String(MAX_FEEDBACK_NOTE_BYTES) })}
      </p>
      <Show when={invalid()}>
        <p id="feedback-note-error" class="ui-field__error" role="alert">
          {t("feedback-note-invalid", { maximum: String(MAX_FEEDBACK_NOTE_BYTES) })}
        </p>
      </Show>
      <div class="ui-dialog__actions">
        <button
          class="ui-button"
          type="button"
          disabled={props.blocked}
          autofocus
          onClick={() => props.onClose()}
        >
          {t("feedback-cancel")}
        </button>
        <button
          class={[
            "ui-button",
            props.disposition === "resolved" ? "ui-button--primary" : "ui-button--danger",
          ]}
          type="button"
          disabled={props.blocked || invalid()}
          onClick={() => {
            if (!invalid()) {
              props.onConfirm(trimmed());
            }
          }}
        >
          {t("feedback-confirm")}
        </button>
      </div>
    </Dialog>
  );
}
