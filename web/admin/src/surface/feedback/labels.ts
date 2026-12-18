// 反馈页的闭集标签与提交者文案；未知取值按原文显示，不静默改写。

import { t } from "@auction/web-shared/ui/i18n";

import type { AdminFeedbackEntry } from "../../api/feedback";

/** 类别的当前语言展示名。 */
export function feedbackCategoryLabel(category: string): string {
  switch (category) {
    case "problem":
      return t("feedback-category-problem");
    case "suggestion":
      return t("feedback-category-suggestion");
    default:
      return category;
  }
}

/** 处置结果的当前语言展示名。 */
export function feedbackDispositionLabel(disposition: string): string {
  switch (disposition) {
    case "resolved":
      return t("feedback-disposition-resolved");
    case "declined":
      return t("feedback-disposition-declined");
    default:
      return disposition;
  }
}

/** 提交者的单行文本：登录用户为用户名与用户 ID，访客为“访客”加自填称呼（未经核实）。 */
export function feedbackSubmitterText(entry: AdminFeedbackEntry): string {
  if (entry.submitter_kind === "user") {
    return t("feedback-submitter-user", {
      username: entry.username ?? "",
      user_id: entry.user_id ?? "",
    });
  }
  return entry.guest_name === null
    ? t("feedback-submitter-guest")
    : t("feedback-submitter-guest-named", { name: entry.guest_name });
}
