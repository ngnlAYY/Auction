// Public 静态服务说明页。
// 旧版 `/status` 只说明 Public surface 的用途；健康检查和实时事件仍由机器 API 与页头连接
// 状态承担，不在这里重复暴露诊断表或建立第二条订阅。

import { t } from "@auction/web-shared/ui/i18n";
import type { JSX } from "@solidjs/web";

export function page(): JSX.Element {
  return (
    <section class="public-status-page" aria-label={t("page-status-title")}>
      {/* 手机顶栏只显示场次，页面名由这里的标题给出；桌面端侧栏已高亮当前页。 */}
      <h1 class="public-settings-page__title public-mobile">{t("page-status-title")}</h1>
      <p>{t("page-status-note")}</p>
    </section>
  );
}
