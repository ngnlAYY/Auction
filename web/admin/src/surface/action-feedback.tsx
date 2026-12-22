// 页内命令回执提示：成功与失败决定样式和播报角色。

import type { JSX } from "@solidjs/web";

import {
  type AdminActionFeedback,
  adminActionFeedbackIsSuccess,
  adminActionFeedbackMessage,
} from "./presentation";

/** 一条命令回执；`success` 是成功时显示的页面文案。 */
export function ActionFeedbackNotice(props: {
  readonly feedback: AdminActionFeedback;
  readonly success: string;
}): JSX.Element {
  return (
    <p
      class={
        adminActionFeedbackIsSuccess(props.feedback)
          ? "ui-field-message ui-field-message--success"
          : "ui-field-message ui-field-message--error"
      }
      role={adminActionFeedbackIsSuccess(props.feedback) ? "status" : "alert"}
    >
      {adminActionFeedbackMessage(props.feedback, props.success)}
    </p>
  );
}
