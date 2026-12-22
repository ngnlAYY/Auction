// 设备专属纯展示入口；页面数据、表单草稿与命令始终由原有稳定宿主持有。
// 两种控制视图由 CSS 选择，尺寸变化不建立资源、监听器或新的命令生命周期。

import { Link, type RouteMatch } from "@auction/web-shared/router";
import { t } from "@auction/web-shared/ui/i18n";
import type { JSX } from "@solidjs/web";
import { Show, useContext } from "solid-js";

import { PublicSessionResourceContext } from "..";
import { consignmentEnabled, useConsignmentCapability } from "../consignment/capability";
import { ConsoleIcon } from "./console";
import { isCurrentRoute, type NavEntry, navGroups } from "./nav-groups";

/** 导航目标与首页查询动作只维护一份；世界范围由外壳传入的链接生成器统一携带。 */
export function NavigationLinks(props: {
  auctionHomeHref: string;
  currentRoute: RouteMatch;
  scopedHref: (path: string) => string;
  resetHomeQuery: boolean;
  onHome: () => void;
  /** 追加在末组（无标题）里的链接，如手机外壳的设置入口。 */
  children?: JSX.Element;
}): JSX.Element {
  const session = useContext(PublicSessionResourceContext);
  const consignment = useConsignmentCapability();
  const authenticated = () => {
    const result = session();
    return result?.ok === true && result.value?.authenticated === true;
  };
  const isCurrent = (...names: readonly string[]): boolean =>
    isCurrentRoute(props.currentRoute, names);
  const renderLink = (entry: NavEntry): JSX.Element =>
    entry.path === "/" ? (
      <MenuLink
        icon={entry.icon}
        href={props.auctionHomeHref}
        current={isCurrent(...entry.routes)}
        label={t(entry.label)}
        onClickOnly={props.resetHomeQuery}
        onClick={() => props.onHome()}
      />
    ) : (
      <MenuLink
        icon={entry.icon}
        href={entry.consignment ? entry.path : props.scopedHref(entry.path)}
        current={isCurrent(...entry.routes)}
        label={t(entry.label)}
      />
    );
  return (
    <>
      {/* 分组与顺序同桌面侧栏，项样式与侧栏共用 console-nav 原语。 */}
      {navGroups(() => consignmentEnabled(consignment()), renderLink)}
      {/* 末组不带标题：登录入口在顶栏已有，匿名时这里不重复“登录”，只有已登录的“我的信息”与外壳追加的设置。 */}
      <div class="console-nav__group">
        <Show when={authenticated()}>
          <MenuLink
            icon="user"
            href={props.scopedHref("/account")}
            current={isCurrent("Me", "Account")}
            label={t("nav-my-bids")}
          />
        </Show>
        {props.children}
      </div>
    </>
  );
}

/** 手机导航菜单项：与桌面侧栏同一套 console-nav__link 与图标。 */
export function MenuLink(props: {
  readonly icon: string;
  readonly href: string;
  readonly current: boolean;
  readonly label: string;
  readonly onClickOnly?: boolean;
  readonly onClick?: () => void;
}): JSX.Element {
  return (
    <Link
      class="console-nav__link"
      href={props.href}
      aria-current={props.current ? "page" : "false"}
      onClickOnly={props.onClickOnly ?? false}
      onClick={() => props.onClick?.()}
    >
      <ConsoleIcon kind={props.icon} />
      <span class="console-nav__label">{props.label}</span>
    </Link>
  );
}

/** 同页锚点不会导航 Router，不卸载偏好表单、分页或待核对命令。 */
export function AccountSectionLinks(): JSX.Element {
  return (
    <>
      <a href="#outbid-notifications">{t("outbid-title")}</a>
      <a href="#login-duration">{t("session-duration-title")}</a>
      <a href="#account-watches-title">{t("account-watches-title")}</a>
      <a href="#account-bids-title">{t("account-bids-title")}</a>
      <a href="#account-proxies-title">{t("account-proxies-title")}</a>
    </>
  );
}
