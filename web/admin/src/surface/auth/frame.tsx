// 登录、首次设置与会话错误页共用的外框：跳过链接、精简顶栏（品牌、语言、主题）与主内容区。
// 外框只负责版式；表单、请求与会话状态仍由各页面持有。

import { ThemePicker } from "@auction/web-shared/platform/theme";
import { LanguagePicker, t } from "@auction/web-shared/ui/i18n";
import type { JSX } from "@solidjs/web";

import { ADMIN_LOCALE_CATALOG } from "../index";

/** 外框主内容区的锚点 id，跳过链接指向它。 */
export const ADMIN_AUTH_MAIN_ID = "admin-auth-main";

/** 外框的主区类名、无障碍标题与内容。 */
export interface AdminAuthFrameProps {
  /** 主区的附加类名，决定内部版式（登录卡居中或设置页分栏）。 */
  readonly mainClass: string;
  /** 主区的 aria-labelledby 目标；省略时以登录标题作为无障碍名称。 */
  readonly labelledBy?: string;
  readonly children: JSX.Element;
}

/** 渲染未认证页面的外框；顶栏沿用共享 console-ticker，不含导航与退出入口。 */
export function AdminAuthFrame(props: AdminAuthFrameProps): JSX.Element {
  return (
    <div class="admin-auth-frame">
      <a class="console-skip" href={`#${ADMIN_AUTH_MAIN_ID}`}>
        {t("skip")}
      </a>
      <header class="console-ticker">
        <div class="console-ticker__left">
          <span class="console-ticker__brand">{t("admin-brand")}</span>
        </div>
        <div class="console-ticker__right">
          <LanguagePicker label={t("language-label")} catalog={ADMIN_LOCALE_CATALOG} />
          <ThemePicker
            label={t("theme-label")}
            darkLabel={t("theme-dark")}
            lightLabel={t("theme-light")}
          />
        </div>
      </header>
      <main
        id={ADMIN_AUTH_MAIN_ID}
        class={props.mainClass}
        tabindex="-1"
        aria-labelledby={props.labelledBy}
        aria-label={props.labelledBy === undefined ? t("page-login-title") : undefined}
      >
        {props.children}
      </main>
    </div>
  );
}
