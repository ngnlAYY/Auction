// 审计筛选与表格共用的本地化枚举文案映射。

import { t } from "@auction/web-shared/ui/i18n";

/** 审计操作主体类别文案；未知取值原样回显。 */
export function auditActorTypeLabel(value: string): string {
  switch (value) {
    case "public_user":
      return t("admin-audit-actor-public-user");
    case "admin":
      return t("admin-audit-actor-admin");
    case "worker":
      return t("admin-audit-actor-worker");
    case "system":
      return t("admin-audit-actor-system");
    default:
      return value;
  }
}

/** 审计来源文案；未知取值原样回显。 */
export function auditSourceLabel(value: string): string {
  switch (value) {
    case "public":
      return t("admin-audit-source-public");
    case "admin":
      return t("admin-audit-source-admin");
    case "cli":
      return t("admin-audit-source-cli");
    case "worker":
      return t("admin-audit-source-worker");
    case "system":
      return t("admin-audit-source-system");
    default:
      return value;
  }
}

/** 审计结果文案；未知取值原样回显。 */
export function auditResultLabel(value: string): string {
  switch (value) {
    case "success":
      return t("admin-audit-result-success");
    case "rejected":
      return t("admin-audit-result-rejected");
    case "failure":
      return t("admin-audit-result-failure");
    default:
      return value;
  }
}
