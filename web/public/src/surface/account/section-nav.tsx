// Public 账户页手机分区导航：横向滚动的锚点标签行，随页面常驻，不再折叠。

import { t } from "@auction/web-shared/ui/i18n";
import type { JSX } from "@solidjs/web";

import { AccountSectionLinks } from "../presentation";

/** 同页锚点标签；只在手机布局可见，桌面沿用页内各区块的自然顺序。 */
export function AccountSectionChips(): JSX.Element {
  return (
    <nav class="public-account-chips public-mobile" aria-label={t("account-section-navigation")}>
      <AccountSectionLinks />
    </nav>
  );
}
