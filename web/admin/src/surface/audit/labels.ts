// 审计筛选与表格共用的本地化枚举文案映射。

import { t } from "@auction/web-shared/ui/i18n";
import { tableValue } from "../label-table";

const AUDIT_ACTOR_TYPE_LABELS: Readonly<Record<string, () => string>> = {
  public_user: () => t("admin-audit-actor-public-user"),
  admin: () => t("admin-audit-actor-admin"),
  worker: () => t("admin-audit-actor-worker"),
  system: () => t("admin-audit-actor-system"),
};

/** 审计操作主体类别文案；未知取值原样回显。 */
export function auditActorTypeLabel(value: string): string {
  return tableValue(AUDIT_ACTOR_TYPE_LABELS, value)?.() ?? value;
}

const AUDIT_SOURCE_LABELS: Readonly<Record<string, () => string>> = {
  public: () => t("admin-audit-source-public"),
  admin: () => t("admin-audit-source-admin"),
  cli: () => t("admin-audit-source-cli"),
  worker: () => t("admin-audit-source-worker"),
  system: () => t("admin-audit-source-system"),
};

/** 审计来源文案；未知取值原样回显。 */
export function auditSourceLabel(value: string): string {
  return tableValue(AUDIT_SOURCE_LABELS, value)?.() ?? value;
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
