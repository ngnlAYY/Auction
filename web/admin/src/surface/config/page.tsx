// 运行配置页面：草稿、校验、保存与事实展示。

import { PageHeader } from "@auction/web-shared/ui/components/page-header";
import { t } from "@auction/web-shared/ui/i18n";
import type { JSX } from "@solidjs/web";

import { RuntimeConfigDocument } from "./document";
import { MailTemplateCard } from "./mail-templates";
import { RuntimeSwitchCard } from "./runtime-switches";
import { AdminBusinessWorlds } from "./worlds";

export type { ConfigCommand, ConfigNotice } from "./notice";

/** 加载并展示 Admin runtime 非敏感配置。 */
export function page(): JSX.Element {
  return (
    <section class="ui-page admin-config-page" aria-labelledby="config-title">
      <PageHeader
        title={t("page-config-title")}
        headingId="config-title"
        lede={t("admin-runtime-note")}
      />
      <AdminBusinessWorlds />
      <RuntimeSwitchCard />
      <MailTemplateCard />
      <RuntimeConfigDocument />
    </section>
  );
}
