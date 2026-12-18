// 反馈处置命令：确认时冻结反馈、处置结果与备注，首次提交与未决重试共用同一份负载。
// 一条反馈只能处置一次且没有撤销：被另一条命令抢先处置（feedback_conflict）或已不存在
// （feedback_not_found）说明列表快照已过时，此时重读列表与侧栏待办数；结果未知不重读，
// 只能在未决区以原 command_id 原样重试。

import type { Cell } from "@auction/web-shared/reactive/cell";
import { ok } from "@auction/web-shared/result";
import { t } from "@auction/web-shared/ui/i18n";

import {
  type AdminFeedbackDispositionKind,
  prepareAdminFeedbackDisposition,
  submitAdminFeedbackDisposition,
} from "../../api/feedback";
import type { AdminSessionHost } from "../../api/session";
import { type PendingCommands, setIfAlive } from "../pending";
import { advanceCommandReload } from "../pending/sources";
import type { AdminActionFeedback } from "../presentation";

/** 未决宿主的实体键；同一条反馈的处置互斥。 */
export function feedbackCommandEntity(feedbackId: string): string {
  return `feedback:${feedbackId}`;
}

/** 明确说明列表快照已过时的拒绝码；其余失败（含结果未知）不触发重读。 */
export function feedbackSnapshotStale(code: string): boolean {
  return code === "feedback_conflict" || code === "feedback_not_found";
}

/** 处置动作的名称，用于未决命令面板。 */
function feedbackActionLabel(disposition: AdminFeedbackDispositionKind): string {
  return disposition === "resolved" ? t("feedback-action-resolve") : t("feedback-action-decline");
}

/** 点击确认时冻结的处置意图；备注已 trim，空则为空串。 */
export interface FeedbackDispositionCommand {
  readonly feedbackId: string;
  readonly disposition: AdminFeedbackDispositionKind;
  readonly note: string;
}

/** 提交处置；返回 `false` 表示同一反馈已有未决命令，未登记新意图。 */
export function submitFeedbackDisposition(
  host: AdminSessionHost,
  pending: PendingCommands,
  notice: Cell<AdminActionFeedback | null>,
  refresh: Cell<number>,
  pageAlive: () => boolean,
  refreshCounts: () => void,
  command: FeedbackDispositionCommand,
): boolean {
  // 浅拷贝并冻结：首次提交与原样重试共用同一份负载，之后不再读取对话框草稿。
  const frozen: FeedbackDispositionCommand = Object.freeze({ ...command });
  const submission = prepareAdminFeedbackDisposition(
    frozen.feedbackId,
    frozen.disposition,
    frozen.note,
  );
  const submitted = pending.submit(
    feedbackCommandEntity(frozen.feedbackId),
    feedbackActionLabel(frozen.disposition),
    async (commandId, signal) => {
      const result = await submitAdminFeedbackDisposition(host, commandId, submission, signal);
      return result.ok ? ok(null) : result;
    },
    () => {
      setIfAlive(notice, { kind: "success" }, pageAlive);
      refreshCounts();
    },
    (code) => {
      if (feedbackSnapshotStale(code)) {
        advanceCommandReload(refresh);
        refreshCounts();
      }
      setIfAlive(notice, { kind: "error", code }, pageAlive);
    },
  );
  if (submitted) {
    notice.set(null);
  }
  return submitted;
}
