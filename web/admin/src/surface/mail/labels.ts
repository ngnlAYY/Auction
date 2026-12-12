// Admin 邮件入站列表的状态和闭集标签映射。

import { type BadgeTone, badgeClass } from "@auction/web-shared/ui/components/badge";
import { t } from "@auction/web-shared/ui/i18n";
import { tableValue } from "../label-table";

/** 邮件处理状态的徽标语气：已接收 ok，拒收与失败 danger，其余（待处理等）warn。 */
export function mailStatusTone(status: string): BadgeTone {
  switch (status) {
    case "accepted":
      return "ok";
    case "rejected":
    case "failed":
      return "danger";
    default:
      return "warn";
  }
}

/** 列表状态对应的徽标类名；未知状态按待处理（warn）显示。 */
export function mailStatusClass(status: string): string {
  return badgeClass(mailStatusTone(status));
}

const MAIL_KIND_LABELS: Readonly<Record<string, () => string>> = {
  equipment: () => t("admin-mail-kind-equipment"),
  bid: () => t("admin-mail-kind-bid"),
  delivery: () => t("admin-mail-kind-delivery"),
  registration: () => t("admin-mail-kind-registration"),
  rebind: () => t("admin-mail-kind-rebind"),
  rekey: () => t("admin-mail-kind-rekey"),
  unknown: () => t("admin-mail-kind-unknown"),
};

/** 邮件类别的中文标签；未知值原样显示。 */
export function mailKindLabel(kind: string): string {
  return tableValue(MAIL_KIND_LABELS, kind)?.() ?? kind;
}

/** 邮件处理状态的中文标签；未知值原样显示。 */
export function mailStatusLabel(status: string): string {
  switch (status) {
    case "accepted":
      return t("admin-mail-status-accepted");
    case "rejected":
      return t("admin-mail-status-rejected");
    case "failed":
      return t("admin-mail-status-failed");
    default:
      return status;
  }
}
