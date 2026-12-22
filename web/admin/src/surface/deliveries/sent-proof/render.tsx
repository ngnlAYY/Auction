// 人工 Sent 证明对话框的渲染与展示文案。

import {
  adminDeliveryEvidencePreCollectionEquipmentIds,
  adminDeliveryEvidenceRemainingEquipmentIds,
  type AdminDeliveryDetailResponse as DeliveryDetail,
  type AdminDeliveryEvidenceResponse as DeliveryEvidence,
} from "@auction/contracts/dto/admin/delivery";
import { createCell } from "@auction/web-shared/reactive/cell";
import { createValueMemo } from "@auction/web-shared/reactive/memo";
import { createTaskScope } from "@auction/web-shared/reactive/tasks";
import { Dialog } from "@auction/web-shared/ui/components/dialog";
import { KvRow } from "@auction/web-shared/ui/components/kv";
import { t } from "@auction/web-shared/ui/i18n";
import type { JSX } from "@solidjs/web";
import { createEffect, For, Show, untrack } from "solid-js";

import { useAdminSessionHost } from "../../auth/shell";
import { TextField } from "../../fields";
import { adminWorldLabel } from "../../presentation";
import { useFocusField } from "../../validation";
import { deliveryReasonError } from "../labels";
import { latestSendAttempt, selectableEvidence } from "./evidence";
import { PreviewPanel, runPreview, submitProof } from "./preview";
import {
  reviewedSentProofCanConfirm,
  type SentProofDraft,
  type SentProofIssue,
  type SentProofReview,
  type SentProofSubmission,
  sentProofDraftForEvidence,
  sentProofDraftWithEvidence,
  sentProofIssueFieldId,
  sentProofIssueMessage,
  sentProofReviewClear,
  sentProofReviewDefault,
} from "./state";
import { missingObservedIds } from "./validation";

/** 证据种类译文；未知种类原样显示。 */
export function evidenceKindLabel(kind: string): string {
  switch (kind) {
    case "mailbox_sweep":
      return t("delivery-detail-evidence-kind-mailbox-sweep");
    case "sent_reference_sighting":
      return t("delivery-detail-evidence-kind-sent-sighting");
    case "compose_discard":
      return t("delivery-detail-evidence-kind-compose-discard");
    case "sent_operator_confirmed":
      return t("delivery-detail-evidence-kind-operator-confirmed");
    default:
      return kind;
  }
}

/** 展示可以从详情证据中选用的人工证明对话框。 */
export function SentProofDialog(props: {
  readonly detail: DeliveryDetail;
  readonly busy: boolean;
  readonly blocked?: boolean;
  readonly onSubmit: (submission: SentProofSubmission) => void;
  readonly onCancel: () => void;
  readonly onStale: () => void;
}): JSX.Element {
  const host = useAdminSessionHost();
  const tasks = createTaskScope();
  const focusField = useFocusField();
  const detail = createValueMemo(() => props.detail);
  const candidates = createValueMemo<readonly DeliveryEvidence[]>(() =>
    selectableEvidence(detail()),
  );
  // 首证据只在挂载时预填一次；用 untrack 取得初始化快照，避免组件体顶层的响应式读取。
  const draft = createCell<SentProofDraft>(
    sentProofDraftForEvidence(untrack(() => candidates()[0] ?? null)),
  );
  const review = createCell<SentProofReview>(sentProofReviewDefault());
  createEffect(detail, () => {
    review.set(sentProofReviewClear(review.peek()));
  });

  const current = draft;
  const selected = createValueMemo(() => {
    const reference = current().evidenceReference;
    return candidates().find((item) => item.reference === reference) ?? null;
  });
  const attempt = createValueMemo(() => latestSendAttempt(detail()));
  const reviewState = createValueMemo(() => review());
  const localIssue = createValueMemo(() => {
    const outcome = reviewState().outcome;
    if (outcome === null || outcome.ok || outcome.error.kind !== "local") {
      return null;
    }
    return outcome.error.issue;
  });
  const fence = createValueMemo(() => detail().delivery.fencing_version);
  const reasonError = createValueMemo(() => deliveryReasonError(current().reason));
  const canConfirm = createValueMemo(() => {
    const outcome = reviewState().outcome;
    return (
      outcome?.ok &&
      reviewedSentProofCanConfirm(outcome.value, detail().delivery.id, fence()) &&
      reasonError() === null
    );
  });
  const blocked = createValueMemo(() => props.blocked === true);
  const disabled = createValueMemo(() => props.busy || blocked());
  const confirmLabel = createValueMemo(() =>
    props.busy ? t("admin-action-working") : t("delivery-sent-proof-confirm"),
  );
  const previewLabel = createValueMemo(() =>
    reviewState().pending ? t("delivery-sent-proof-previewing") : t("delivery-sent-proof-preview"),
  );

  const world = createValueMemo(() => {
    const currentAttempt = attempt();
    return currentAttempt === null ? null : adminWorldLabel(currentAttempt.world_id);
  });
  const mid = createValueMemo(() => selected()?.external_mail_id ?? null);
  const recipient = createValueMemo(() => selected()?.recipient ?? attempt()?.recipient ?? null);
  const subject = createValueMemo(() => selected()?.subject ?? attempt()?.subject ?? null);
  const originalDigest = createValueMemo(() => attempt()?.body_digest ?? null);
  const observedDigest = createValueMemo(() => selected()?.body_digest ?? null);
  const frozenIds = createValueMemo(() => attempt()?.equipment_ids ?? null);
  const observedIds = createValueMemo(() => {
    const evidence = selected();
    return evidence === null ? null : adminDeliveryEvidenceRemainingEquipmentIds(evidence);
  });
  const beforeCollection = createValueMemo(() => {
    const evidence = selected();
    return evidence === null ? null : adminDeliveryEvidencePreCollectionEquipmentIds(evidence);
  });
  const missingIds = createValueMemo(() => {
    const evidence = selected();
    const currentAttempt = attempt();
    return (
      evidence !== null &&
      currentAttempt !== null &&
      missingObservedIds(evidence, currentAttempt, current().collected)
    );
  });
  const idsMatch = createValueMemo(() => {
    const frozen = frozenIds();
    if (frozen === null) {
      return null;
    }
    const observed = observedIds();
    const before = beforeCollection();
    const observedForComparison =
      current().collected && frozen.length > 0
        ? (before ?? (observed !== null && observed.length > 0 ? observed : null))
        : observed;
    if (observedForComparison === null) {
      return null;
    }
    return (
      sameIds(observedForComparison, frozen) &&
      (before === null || sameIds(before, frozen)) &&
      (observed === null || observed.length === 0 || sameIds(observed, frozen))
    );
  });

  const triggerPreview = (): void => {
    runPreview(host, tasks, detail(), disabled(), draft, review, focusField, props.onStale);
  };

  return (
    <Dialog
      title={t("delivery-sent-proof-title")}
      closeLabel={t("delivery-cancel")}
      busy={props.busy}
      onClose={() => props.onCancel()}
    >
      <form
        class="admin-delivery-sent-proof"
        method="post"
        aria-describedby={blocked() ? "admin-sent-proof-occupied" : undefined}
        onSubmit={(event) => {
          event.preventDefault();
          if (disabled()) {
            return;
          }
          submitProof(detail().delivery.id, fence(), draft, review, props.onSubmit);
        }}
      >
        <p class="ui-panel__note">{t("delivery-sent-proof-help")}</p>
        <Show when={blocked()}>
          <p id="admin-sent-proof-occupied" class="ui-panel__note">
            {t("delivery-command-occupied")}
          </p>
        </Show>
        <label for="delivery-sent-evidence">{t("delivery-sent-proof-evidence")}</label>
        <select
          class="ui-input ui-input--select"
          id="delivery-sent-evidence"
          name="evidence_reference"
          disabled={disabled()}
          aria-invalid={fieldIsInvalid(localIssue(), "delivery-sent-evidence") ? "true" : "false"}
          aria-describedby={
            missingIds()
              ? "delivery-sent-evidence-missing-ids"
              : (fieldErrorId(localIssue(), "delivery-sent-evidence") ?? undefined)
          }
          value={current().evidenceReference}
          onChange={(event) => {
            const nextReference = event.currentTarget.value;
            const evidence =
              detail().evidence.find((item) => item.reference === nextReference) ?? null;
            draft.set(sentProofDraftWithEvidence(draft.peek(), evidence));
            review.set(sentProofReviewClear(review.peek()));
          }}
        >
          <option value="" disabled selected={current().evidenceReference === ""}>
            {t("delivery-sent-proof-evidence-placeholder")}
          </option>
          <For each={candidates()} keyed={(item) => item.reference}>
            {(item) => (
              <option
                value={item().reference}
                selected={current().evidenceReference === item().reference}
              >
                {`${evidenceKindLabel(item().kind)} · ${item().external_mail_id ?? ""}`}
              </option>
            )}
          </For>
        </select>
        {fieldError(localIssue(), "delivery-sent-evidence")}
        <Show when={missingIds()}>
          <p id="delivery-sent-evidence-missing-ids" class="ui-panel__note">
            {t("delivery-sent-proof-missing-observed-ids")}
          </p>
        </Show>
        <dl
          class="ui-kv"
          id="delivery-sent-evidence-summary"
          tabindex="-1"
          aria-describedby={
            fieldErrorId(localIssue(), "delivery-sent-evidence-summary") ?? undefined
          }
        >
          <KvRow term={t("delivery-sent-proof-world")}>{world() ?? t("value-empty")}</KvRow>
          <KvRow term={t("delivery-sent-proof-mid")}>{mid() ?? t("value-empty")}</KvRow>
          <KvRow term={t("delivery-sent-proof-recipient")}>{recipient() ?? t("value-empty")}</KvRow>
          <KvRow term={t("delivery-sent-proof-subject")}>{subject() ?? t("value-empty")}</KvRow>
          <KvRow term={t("delivery-sent-proof-original-digest")}>
            <code>{originalDigest() ?? t("value-empty")}</code>
          </KvRow>
          <KvRow term={t("delivery-sent-proof-observed-digest")}>
            <code>{observedDigest() ?? t("value-empty")}</code>
          </KvRow>
        </dl>
        {fieldError(localIssue(), "delivery-sent-evidence-summary")}
        <div class="admin-delivery-sent-proof__grid">
          <dl>
            <dt>{t("delivery-sent-proof-frozen-ids")}</dt>
            <dd>{equipmentIdsText(frozenIds())}</dd>
          </dl>
          <dl>
            <dt>{t("delivery-sent-proof-observed-ids")}</dt>
            <dd>{equipmentIdsText(observedIds())}</dd>
            <Show when={current().collected || beforeCollection() !== null}>
              <dt>{t("delivery-sent-proof-pre-collection-ids")}</dt>
              <dd>{equipmentIdsText(beforeCollection())}</dd>
            </Show>
          </dl>
        </div>
        <dl class="ui-kv">
          <KvRow term={t("delivery-sent-proof-ids-comparison")}>
            {idsComparisonText(idsMatch())}
          </KvRow>
        </dl>
        <TextField
          id="delivery-sent-sender-name"
          label={t("delivery-sent-proof-sender-name")}
          name="sender_name"
          type="text"
          required={true}
          disabled={disabled()}
          error={fieldMessage(localIssue(), "delivery-sent-sender-name")}
          errorAlert={false}
          value={current().senderName}
          onInput={(value) => {
            draft.update((next) => ({ ...next, senderName: value }));
            review.set(sentProofReviewClear(review.peek()));
          }}
        />
        <TextField
          id="delivery-sent-sender-uid"
          label={t("delivery-sent-proof-sender-uid")}
          name="sender_uid"
          type="text"
          inputmode="numeric"
          required={true}
          disabled={disabled()}
          error={fieldMessage(localIssue(), "delivery-sent-sender-uid")}
          errorAlert={false}
          value={current().senderUid}
          onInput={(value) => {
            draft.update((next) => ({ ...next, senderUid: value }));
            review.set(sentProofReviewClear(review.peek()));
          }}
        />
        <TextField
          id="delivery-sent-minute"
          label={t("delivery-sent-proof-sent-minute")}
          name="sent_minute"
          type="datetime-local"
          required={true}
          disabled={disabled()}
          error={fieldMessage(localIssue(), "delivery-sent-minute")}
          errorAlert={false}
          value={current().sentMinute}
          onInput={(value) => {
            const next = draft.peek();
            if (next.sentMinute === value) {
              return;
            }
            draft.set({ ...next, sentMinute: value, sentMinuteEdited: true });
            review.set(sentProofReviewClear(review.peek()));
          }}
        />
        <TextField
          id="delivery-sent-remaining-credits"
          label={t("delivery-sent-proof-remaining-credits")}
          name="remaining_credits"
          type="number"
          min="0"
          required={true}
          disabled={disabled()}
          error={fieldMessage(localIssue(), "delivery-sent-remaining-credits")}
          errorAlert={false}
          value={current().remainingCredits}
          onInput={(value) => {
            draft.update((next) => ({ ...next, remainingCredits: value }));
            review.set(sentProofReviewClear(review.peek()));
          }}
        />
        <TextField
          id="delivery-sent-cod-pending"
          label={t("delivery-sent-proof-cod-pending")}
          name="cod_pending"
          type="number"
          min="0"
          required={true}
          disabled={disabled()}
          error={fieldMessage(localIssue(), "delivery-sent-cod-pending")}
          errorAlert={false}
          value={current().codPending}
          onInput={(value) => {
            draft.update((next) => ({ ...next, codPending: value }));
            review.set(sentProofReviewClear(review.peek()));
          }}
        />
        <label class="admin-delivery-sent-proof__check" for="delivery-sent-collected">
          <input
            id="delivery-sent-collected"
            type="checkbox"
            name="collected"
            disabled={disabled()}
            checked={current().collected}
            onChange={(event) => {
              draft.update((next) => ({
                ...next,
                collected: event.currentTarget.checked,
              }));
              review.set(sentProofReviewClear(review.peek()));
            }}
          />
          {t("delivery-sent-proof-collected")}
        </label>
        <Show when={current().collected}>
          <TextField
            id="delivery-sent-receipt"
            label={t("delivery-sent-proof-receipt")}
            name="receipt"
            rows={3}
            disabled={disabled()}
            error={fieldMessage(localIssue(), "delivery-sent-receipt")}
            errorAlert={false}
            value={current().receipt}
            onInput={(value) => {
              draft.update((next) => ({ ...next, receipt: value }));
              review.set(sentProofReviewClear(review.peek()));
            }}
          />
        </Show>
        <TextField
          id="delivery-sent-reason"
          label={t("delivery-sent-proof-reason")}
          name="reason"
          rows={3}
          required={true}
          disabled={disabled()}
          error={reasonError()}
          errorAlert={false}
          value={current().reason}
          onInput={(value) => {
            draft.update((next) => ({ ...next, reason: value }));
          }}
        />
        <p class="ui-panel__note">{t("delivery-sent-proof-note")}</p>
        <div class="ui-dialog__actions">
          <button
            class="ui-button"
            type="button"
            disabled={disabled() || reviewState().pending || missingIds()}
            onClick={() => triggerPreview()}
          >
            {previewLabel()}
          </button>
          <button
            class="ui-button"
            type="button"
            disabled={props.busy}
            onClick={() => props.onCancel()}
          >
            {t("delivery-cancel")}
          </button>
          <button
            type="submit"
            class="ui-button ui-button--primary"
            disabled={disabled() || !canConfirm()}
          >
            {confirmLabel()}
          </button>
        </div>
        <PreviewPanel reviewState={reviewState()} busy={disabled()} review={review} />
      </form>
    </Dialog>
  );
}

function equipmentIdsText(ids: readonly string[] | null): string {
  if (ids === null) {
    return t("delivery-sent-proof-ids-unrecorded");
  }
  if (ids.length === 0) {
    return t("delivery-sent-proof-ids-empty");
  }
  return ids.join(", ");
}

function idsComparisonText(matches: boolean | null): string {
  if (matches === null) {
    return t("delivery-sent-proof-ids-unrecorded");
  }
  return matches ? t("delivery-sent-proof-ids-match") : t("delivery-sent-proof-ids-mismatch");
}

function fieldIsInvalid(issue: SentProofIssue | null, field: string): boolean {
  return issue !== null && sentProofIssueFieldId(issue) === field;
}

function fieldErrorId(issue: SentProofIssue | null, field: string): string | null {
  return fieldIsInvalid(issue, field) ? `${field}-error` : null;
}

/** 指向该控件的本地校验文案；其余控件为 `null`。 */
function fieldMessage(issue: SentProofIssue | null, field: string): string | null {
  return issue !== null && sentProofIssueFieldId(issue) === field
    ? sentProofIssueMessage(issue)
    : null;
}

function fieldError(issue: SentProofIssue | null, field: string): JSX.Element {
  const current = issue !== null && sentProofIssueFieldId(issue) === field ? issue : null;
  return (
    <Show when={current !== null}>
      <p id={`${field}-error`} class="ui-field-message ui-field-message--error">
        {current === null ? "" : sentProofIssueMessage(current)}
      </p>
    </Show>
  );
}

function sameIds(left: readonly string[], right: readonly string[]): boolean {
  return left.length === right.length && left.every((value, index) => value === right[index]);
}
