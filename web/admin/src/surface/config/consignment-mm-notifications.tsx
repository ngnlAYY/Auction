// 寄售 MoogleMail 互动通知总开关卡片：默认关闭，仅受控管理员可线上切换，仍受个人开关约束。

import type { RuntimeSwitchListResponse } from "@auction/contracts/dto/admin/runtime-switches";
import type { Cell } from "@auction/web-shared/reactive/cell";
import { Notice } from "@auction/web-shared/ui/components/notice";
import { t } from "@auction/web-shared/ui/i18n";
import type { JSX } from "@solidjs/web";
import { Show } from "solid-js";

import {
  prepareConsignmentMmNotificationsOnce,
  submitConsignmentMmNotifications,
} from "../../api/runtime-switches";
import type { AdminSessionHost } from "../../api/session";
import type { PendingCommands } from "../pending";
import {
  createSwitchCommandState,
  SwitchCommandForm,
  type SwitchCommandState,
} from "./switch-command";

export const CONSIGNMENT_MM_NOTIFY_ENTITY = "runtime-switch:consignment_mm_notifications_enabled";
const MM_NOTIFY_REASON_ID = "admin-mm-notify-reason";

export interface ConsignmentMmNotificationsInfo {
  readonly revision: number;
  readonly enabled: boolean;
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
): SwitchCommandState {
  return createSwitchCommandState(pending, {
    entity: CONSIGNMENT_MM_NOTIFY_ENTITY,
    action: (enabled) => (enabled ? t("admin-mm-notify-enable") : t("admin-mm-notify-disable")),
    doneText: () => t("admin-mm-notify-done"),
    execution: (confirmation) => {
      let prepared: ReturnType<typeof prepareConsignmentMmNotificationsOnce> | null = null;
      return async (commandId, signal) => {
        prepared ??= prepareConsignmentMmNotificationsOnce({
          commandId,
          expectedRevision: confirmation.expectedRevision,
          enabled: confirmation.target,
          reason: confirmation.reason,
        });
        const command = prepared(commandId);
        return command.ok ? submitConsignmentMmNotifications(host, command.value, signal) : command;
      };
    },
  });
}

/** 寄售 MM 互动通知总开关的确认与提交表单。 */
export function ConsignmentMmNotificationsControl(props: {
  readonly state: SwitchCommandState;
  readonly revision: number;
  readonly enabled: boolean;
  readonly commandRefresh: Cell<number>;
  readonly loadedGeneration: number;
}): JSX.Element {
  return (
    <SwitchCommandForm
      state={props.state}
      entity={CONSIGNMENT_MM_NOTIFY_ENTITY}
      revision={props.revision}
      active={props.enabled}
      commandRefresh={props.commandRefresh}
      loadedGeneration={props.loadedGeneration}
      formClass="admin-runtime-mm-notify"
      action="/api/v1/admin/runtime-switches/consignment-mm-notifications"
      titleId="admin-runtime-mm-notify-title"
      title={t("admin-mm-notify-title")}
      note={t("admin-mm-notify-note")}
      status={
        <>
          <p>{t(props.enabled ? "admin-mm-notify-enabled" : "admin-mm-notify-disabled")}</p>
          <Show when={props.state.accepted()}>
            <Notice tone="success">{t("admin-mm-notify-done")}</Notice>
          </Show>
        </>
      }
      confirmText={(current) => (
        <p>
          {t(
            current().target ? "admin-mm-notify-confirm-enable" : "admin-mm-notify-confirm-disable",
          )}
        </p>
      )}
      reasonId={MM_NOTIFY_REASON_ID}
      reasonName="mm-notify-reason"
      turnOnTone="primary"
      entryLabel={props.enabled ? t("admin-mm-notify-disable") : t("admin-mm-notify-enable")}
      expiry={() => null}
    />
  );
}
