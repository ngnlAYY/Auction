// 运行时开关命令的状态与确认表单：外部访问暂停与寄售 MM 通知总开关共用。
// 确认冻结版本、目标值、期限和原因；结果未知时只复用首次生成的命令原样重试。

import type { RuntimeSwitchIntentDto } from "@auction/contracts/dto/admin/runtime-switches";
import { type Cell, createCell } from "@auction/web-shared/reactive/cell";
import { structuralEquals } from "@auction/web-shared/reactive/equality";
import { err, type Result } from "@auction/web-shared/result";
import { rustTrim } from "@auction/web-shared/text";
import { t } from "@auction/web-shared/ui/i18n";
import type { JSX } from "@solidjs/web";
import { Show } from "solid-js";

import { type AdminWriteFailure, writeOutcomeUnknown } from "../../api/failure";
import {
  EXTERNAL_ACCESS_PAUSE_MAX_REASON_BYTES,
  validExternalAccessPauseReason,
} from "../../api/runtime-switches";
import { FieldLiveRegion, useFieldAnnouncer } from "../field-announcement";
import {
  type CommandDelivery,
  commandDeliveryReported,
  type PendingCommands,
  setIfAlive,
} from "../pending";
import { reasonErrorText } from "./runtime-switches-values";

/** 二次确认时冻结的命令输入。 */
export interface SwitchConfirmation {
  readonly expectedRevision: number;
  /** 要切换到的开关值。 */
  readonly target: boolean;
  /** 只有定时暂停带期限。 */
  readonly expiresAt: bigint | null;
  readonly reason: string;
}

/** 执行一次冻结命令；重试时复用首次生成的正文。 */
export type SwitchExecution = (
  commandId: string,
  signal: AbortSignal,
) => Promise<Result<RuntimeSwitchIntentDto, AdminWriteFailure>>;

/** 单个开关的实体键、文案与命令构造。 */
export interface SwitchCommandSpec {
  readonly entity: string;
  readonly action: (target: boolean) => string;
  readonly doneText: () => string;
  readonly execution: (confirmation: SwitchConfirmation) => SwitchExecution;
}

/** 一张开关卡片跨快照刷新保留的状态与提交入口。 */
export interface SwitchCommandState {
  readonly pending: PendingCommands;
  readonly confirmation: Cell<SwitchConfirmation | null>;
  readonly reason: Cell<string>;
  readonly accepted: Cell<boolean>;
  submit(confirmation: SwitchConfirmation): void;
}

/** 创建开关卡片的状态与提交入口。 */
export function createSwitchCommandState(
  pending: PendingCommands,
  spec: SwitchCommandSpec,
): SwitchCommandState {
  const confirmation = createCell<SwitchConfirmation | null>(null);
  const reason = createCell("");
  const accepted = createCell(false);

  const submit = (candidate: SwitchConfirmation): void => {
    if (!structuralEquals(confirmation.peek(), candidate)) {
      return;
    }
    const execute = spec.execution(candidate);
    const acceptedByHost = pending.submitWithReceipt(
      spec.entity,
      spec.action(candidate.target),
      async (commandId, signal): Promise<Result<RuntimeSwitchIntentDto, AdminWriteFailure>> => {
        try {
          return await execute(commandId, signal);
        } catch {
          // 执行体异常按结果未知处理；异常对象与消息不进入控制台。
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
          text: spec.doneText(),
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

/** 开关的确认与提交表单。 */
export function SwitchCommandForm(props: {
  readonly state: SwitchCommandState;
  readonly entity: string;
  readonly revision: number;
  /** 开关当前是否处于开启值。 */
  readonly active: boolean;
  readonly commandRefresh: Cell<number>;
  readonly loadedGeneration: number;
  readonly formClass: string;
  readonly action: string;
  readonly titleId: string;
  readonly title: string;
  readonly note: string;
  /** 说明段之后的现状内容。 */
  readonly status: JSX.Element;
  readonly confirmText: (current: () => SwitchConfirmation) => JSX.Element;
  /** 未进入确认时排在原因之前的附加控件。 */
  readonly fields?: JSX.Element;
  readonly reasonId: string;
  readonly reasonName: string;
  /** 目标值为开启时确认键与入口键的语气。 */
  readonly turnOnTone: "danger" | "primary";
  readonly entryLabel: string;
  /** 返回 `undefined` 表示期限不可表示，不进入确认。 */
  readonly expiry: () => bigint | null | undefined;
}): JSX.Element {
  const announcer = useFieldAnnouncer();
  const reasonEdited = createCell(false);
  const reasonInvalid = createCell(false);
  const occupied = () => props.state.pending.contains(props.entity);
  const waitingForSnapshot = () => props.loadedGeneration !== props.commandRefresh();
  const draft = () => props.state.confirmation();
  const stale = (): boolean => {
    const current = draft();
    return (
      current !== null &&
      (current.expectedRevision !== props.revision || current.target === props.active)
    );
  };
  const toneClass = (target: boolean): string =>
    target === (props.turnOnTone === "danger")
      ? "ui-button ui-button--danger"
      : "ui-button ui-button--primary";
  const errorId = (): string => `${props.reasonId}-error`;

  const begin = (event: SubmitEvent): void => {
    event.preventDefault();
    if (occupied() || props.state.confirmation.peek() !== null || waitingForSnapshot()) {
      return;
    }
    const reasonText = rustTrim(props.state.reason());
    if (!validExternalAccessPauseReason(reasonText)) {
      reasonInvalid.set(true);
      announcer.invalidSubmit(props.reasonId, reasonErrorText(), true);
      return;
    }
    reasonInvalid.set(false);
    announcer.clear();
    reasonEdited.set(false);
    const expiresAt = props.expiry();
    if (expiresAt === undefined) {
      return;
    }
    props.state.accepted.set(false);
    props.state.confirmation.set({
      expectedRevision: props.revision,
      target: !props.active,
      expiresAt,
      reason: reasonText,
    });
  };

  return (
    <>
      <form
        class={`admin-runtime-switches__entry ${props.formClass}`}
        method="post"
        action={props.action}
        aria-labelledby={props.titleId}
        novalidate={true}
        onSubmit={begin}
      >
        <h3 id={props.titleId}>{props.title}</h3>
        <p class="ui-panel__note">{props.note}</p>
        {props.status}
        <Show when={draft()}>
          {(current) => (
            <>
              {props.confirmText(current)}
              <button
                class={toneClass(current().target)}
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
          {props.fields}
          <div>
            <label class="ui-field" for={props.reasonId}>
              <span class="ui-field__label">
                {t("admin-pause-reason", { maximum: EXTERNAL_ACCESS_PAUSE_MAX_REASON_BYTES })}
              </span>
              <input
                class="ui-input"
                id={props.reasonId}
                name={props.reasonName}
                type="text"
                required={true}
                disabled={occupied()}
                aria-invalid={reasonInvalid() ? "true" : "false"}
                aria-describedby={reasonInvalid() ? errorId() : undefined}
                value={props.state.reason()}
                onInput={(event) => {
                  const value = event.currentTarget.value;
                  if (reasonInvalid() && validExternalAccessPauseReason(rustTrim(value))) {
                    reasonInvalid.set(false);
                    announcer.clearField(props.reasonId);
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
                    announcer.announceOnBlur(props.reasonId, reasonErrorText());
                  }
                }}
              />
            </label>
            <Show when={reasonInvalid()}>
              <p class="ui-field__error" id={errorId()}>
                {reasonErrorText()}
              </p>
            </Show>
          </div>
          <button
            class={toneClass(!props.active)}
            type="submit"
            disabled={occupied() || waitingForSnapshot()}
          >
            {props.entryLabel}
          </button>
        </Show>
      </form>
      <FieldLiveRegion announcer={announcer} />
    </>
  );
}
