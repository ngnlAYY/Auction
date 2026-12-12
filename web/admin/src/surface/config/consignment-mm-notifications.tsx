// 寄售 MoogleMail 互动通知总开关卡片：默认关闭，仅受控管理员可线上切换，仍受个人开关约束。

import type {
  RuntimeSwitchIntentDto,
  RuntimeSwitchListResponse,
} from "@auction/contracts/dto/admin/runtime-switches";
import { type Cell, createCell } from "@auction/web-shared/reactive/cell";
import { err, type Result } from "@auction/web-shared/result";
import { rustTrim } from "@auction/web-shared/text";
import { Notice } from "@auction/web-shared/ui/components/notice";
import { t } from "@auction/web-shared/ui/i18n";
import type { JSX } from "@solidjs/web";
import { Show } from "solid-js";

import { type AdminWriteFailure, writeOutcomeUnknown } from "../../api/failure";
import {
  type ConsignmentMmNotificationsAttempt,
  EXTERNAL_ACCESS_PAUSE_MAX_REASON_BYTES,
  prepareConsignmentMmNotificationsOnce,
  submitConsignmentMmNotifications,
  validExternalAccessPauseReason,
} from "../../api/runtime-switches";
import type { AdminSessionHost } from "../../api/session";
import {
  type CommandDelivery,
  commandDeliveryReported,
  type PendingCommands,
  setIfAlive,
} from "../pending";
import { FieldLiveRegion, useFieldAnnouncer } from "./field-announcement";
import { reasonErrorText } from "./runtime-switches-values";

export const CONSIGNMENT_MM_NOTIFY_ENTITY = "runtime-switch:consignment_mm_notifications_enabled";
const MM_NOTIFY_REASON_ID = "admin-mm-notify-reason";

export interface ConsignmentMmNotificationsInfo {
  readonly revision: number;
  readonly enabled: boolean;
}

export interface ConsignmentMmNotificationsConfirmation {
  readonly expectedRevision: number;
  readonly enabled: boolean;
  readonly reason: string;
}

export interface ConsignmentMmNotificationsState {
  readonly pending: PendingCommands;
  readonly confirmation: Cell<ConsignmentMmNotificationsConfirmation | null>;
  readonly reason: Cell<string>;
  readonly accepted: Cell<boolean>;
  submit(confirmation: ConsignmentMmNotificationsConfirmation): void;
}

/** 从运行时开关列表中提取寄售 MM 互动通知总开关意图；不存在时返回 null。 */
export function consignmentMmNotificationsState(
  data: RuntimeSwitchListResponse,
): ConsignmentMmNotificationsInfo | null {
  const intent = data.database_intent.find(
    (item) => item.name === "consignment_mm_notifications_enabled",
  );
  if (intent === undefined) {
    return null;
  }
  const enabled = intent.operation === "set" && intent.value === true;
  return { revision: intent.revision, enabled };
}

/** 创建寄售 MM 通知总开关卡片的状态与提交入口。 */
export function createConsignmentMmNotificationsState(
  host: AdminSessionHost,
  pending: PendingCommands,
): ConsignmentMmNotificationsState {
  const confirmation = createCell<ConsignmentMmNotificationsConfirmation | null>(null);
  const reason = createCell("");
  const accepted = createCell(false);

  const submit = (candidate: ConsignmentMmNotificationsConfirmation): void => {
    const current = confirmation.peek();
    if (
      current === null ||
      current.expectedRevision !== candidate.expectedRevision ||
      current.enabled !== candidate.enabled ||
      current.reason !== candidate.reason
    ) {
      return;
    }
    const action = candidate.enabled ? t("admin-mm-notify-enable") : t("admin-mm-notify-disable");
    let prepared: ReturnType<typeof prepareConsignmentMmNotificationsOnce> | null = null;
    const acceptedByHost = pending.submitWithReceipt(
      CONSIGNMENT_MM_NOTIFY_ENTITY,
      action,
      async (commandId, signal): Promise<Result<RuntimeSwitchIntentDto, AdminWriteFailure>> => {
        try {
          let prepare = prepared;
          if (prepare === null) {
            const attempt: ConsignmentMmNotificationsAttempt = {
              commandId,
              expectedRevision: candidate.expectedRevision,
              enabled: candidate.enabled,
              reason: candidate.reason,
            };
            prepare = prepareConsignmentMmNotificationsOnce(attempt);
            prepared = prepare;
          }
          const command = prepare(commandId);
          if (!command.ok) {
            return command;
          }
          return await submitConsignmentMmNotifications(host, command.value, signal);
        } catch {
          return err(writeOutcomeUnknown("network_error"));
        }
      },
      (_value, sourceAlive): CommandDelivery => {
        if (sourceAlive) {
          setIfAlive(accepted, true, () => sourceAlive);
          setIfAlive(reason, "", () => sourceAlive);
        }
        return commandDeliveryReported(sourceAlive, () => ({
          kind: "text",
          text: t("admin-mm-notify-done"),
        }));
      },
      () => undefined,
    );
    if (acceptedByHost) {
      confirmation.set(null);
    }
  };

  return { pending, confirmation, reason, accepted, submit };
}

/** 寄售 MM 互动通知总开关的确认与提交表单。 */
export function ConsignmentMmNotificationsControl(props: {
  readonly state: ConsignmentMmNotificationsState;
  readonly revision: number;
  readonly enabled: boolean;
  readonly commandRefresh: Cell<number>;
  readonly loadedGeneration: number;
}): JSX.Element {
  const announcer = useFieldAnnouncer();
  const reasonEdited = createCell(false);
  const reasonInvalid = createCell(false);
  const occupied = () => props.state.pending.contains(CONSIGNMENT_MM_NOTIFY_ENTITY);
  const waitingForSnapshot = () => props.loadedGeneration !== props.commandRefresh();
  const draft = () => props.state.confirmation();
  const stale = (): boolean => {
    const current = draft();
    return (
      current !== null &&
      (current.expectedRevision !== props.revision || current.enabled === props.enabled)
    );
  };
  const entryLabel = () =>
    props.enabled ? t("admin-mm-notify-disable") : t("admin-mm-notify-enable");

  const begin = (event: SubmitEvent): void => {
    event.preventDefault();
    if (occupied() || props.state.confirmation.peek() !== null || waitingForSnapshot()) {
      return;
    }
    const reasonText = rustTrim(props.state.reason());
    if (!validExternalAccessPauseReason(reasonText)) {
      reasonInvalid.set(true);
      announcer.invalidSubmit(MM_NOTIFY_REASON_ID, reasonErrorText(), true);
      return;
    }
    reasonInvalid.set(false);
    announcer.clear();
    reasonEdited.set(false);
    props.state.accepted.set(false);
    props.state.confirmation.set({
      expectedRevision: props.revision,
      enabled: !props.enabled,
      reason: reasonText,
    });
  };

  return (
    <>
      <form
        class="admin-runtime-switches__entry admin-runtime-mm-notify"
        method="post"
        action="/api/v1/admin/runtime-switches/consignment-mm-notifications"
        aria-labelledby="admin-runtime-mm-notify-title"
        novalidate={true}
        onSubmit={begin}
      >
        <h3 id="admin-runtime-mm-notify-title">{t("admin-mm-notify-title")}</h3>
        <p class="ui-panel__note">{t("admin-mm-notify-note")}</p>
        <p>{t(props.enabled ? "admin-mm-notify-enabled" : "admin-mm-notify-disabled")}</p>
        <Show when={props.state.accepted()}>
          <Notice tone="success">{t("admin-mm-notify-done")}</Notice>
        </Show>
        <Show when={draft()}>
          {(current) => (
            <>
              <p>
                {t(
                  current().enabled
                    ? "admin-mm-notify-confirm-enable"
                    : "admin-mm-notify-confirm-disable",
                )}
              </p>
              <button
                class={
                  current().enabled ? "ui-button ui-button--primary" : "ui-button ui-button--danger"
                }
                type="button"
                disabled={occupied() || waitingForSnapshot() || stale()}
                onClick={() => {
                  const confirmed = current();
                  if (!waitingForSnapshot() && !stale()) {
                    props.state.submit(confirmed);
                  }
                }}
              >
                {t("admin-pause-confirm")}
              </button>
              <button
                class="ui-button"
                type="button"
                onClick={() => props.state.confirmation.set(null)}
              >
                {t("admin-pause-cancel")}
              </button>
            </>
          )}
        </Show>
        <Show when={draft() === null}>
          <div>
            <label class="ui-field" for={MM_NOTIFY_REASON_ID}>
              <span class="ui-field__label">
                {t("admin-pause-reason", { maximum: EXTERNAL_ACCESS_PAUSE_MAX_REASON_BYTES })}
              </span>
              <input
                class="ui-input"
                id={MM_NOTIFY_REASON_ID}
                name="mm-notify-reason"
                type="text"
                required={true}
                disabled={occupied()}
                aria-invalid={reasonInvalid() ? "true" : "false"}
                aria-describedby={reasonInvalid() ? "admin-mm-notify-reason-error" : undefined}
                value={props.state.reason()}
                onInput={(event) => {
                  const value = event.currentTarget.value;
                  if (reasonInvalid() && validExternalAccessPauseReason(rustTrim(value))) {
                    reasonInvalid.set(false);
                    announcer.clearField(MM_NOTIFY_REASON_ID);
                  }
                  reasonEdited.set(true);
                  props.state.reason.set(value);
                }}
                onBlur={() => {
                  if (
                    reasonEdited() &&
                    !reasonInvalid() &&
                    !validExternalAccessPauseReason(rustTrim(props.state.reason()))
                  ) {
                    reasonInvalid.set(true);
                    announcer.announceOnBlur(MM_NOTIFY_REASON_ID, reasonErrorText());
                  }
                }}
              />
            </label>
            <Show when={reasonInvalid()}>
              <p class="ui-field__error" id="admin-mm-notify-reason-error">
                {reasonErrorText()}
              </p>
            </Show>
          </div>
          <button
            class={props.enabled ? "ui-button ui-button--danger" : "ui-button ui-button--primary"}
            type="submit"
            disabled={occupied() || waitingForSnapshot()}
          >
            {entryLabel()}
          </button>
        </Show>
      </form>
      <FieldLiveRegion announcer={announcer} />
    </>
  );
}
