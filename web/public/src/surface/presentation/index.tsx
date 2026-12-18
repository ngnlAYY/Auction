// 设备专属纯展示入口；页面数据、表单草稿与命令始终由原有稳定宿主持有。
// 两种控制视图由 CSS 选择，尺寸变化不建立资源、监听器或新的命令生命周期。

import { Link, type RouteMatch } from "@auction/web-shared/router";
import { t } from "@auction/web-shared/ui/i18n";
import type { JSX } from "@solidjs/web";
import { Show, useContext } from "solid-js";

import { PublicSessionResourceContext } from "..";
import { consignmentEnabled, useConsignmentCapability } from "../consignment/capability";
import { ConsoleIcon } from "./console";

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
  const isCurrent = (...names: readonly string[]): boolean => {
    const route = props.currentRoute;
    return route.kind === "matched" && names.includes(route.name);
  };
  return (
    <>
      {/* 分组与顺序沿用桌面侧栏（概览 / 行情 / 社区），组标题复用侧栏文案；项样式与侧栏共用 console-nav 原语。 */}
      <div class="console-nav__group">
        <div class="console-nav__head">{t("console-nav-overview")}</div>
        <MenuLink
          icon="grid"
          href={props.auctionHomeHref}
          current={isCurrent("AuctionIndex", "AuctionPage")}
          label={t("nav-auctions")}
          onClickOnly={props.resetHomeQuery}
          onClick={() => props.onHome()}
        />
        <MenuLink
          icon="list"
          href={props.scopedHref("/bidlog")}
          current={isCurrent("BidLog")}
          label={t("page-bidlog-title")}
        />
        <MenuLink
          icon="package"
          href={props.scopedHref("/fulfillment")}
          current={isCurrent("Fulfillment")}
          label={t("page-fulfillment-title")}
        />
      </div>
      <div class="console-nav__group">
        <div class="console-nav__head">{t("console-nav-market")}</div>
        <Show when={consignmentEnabled(consignment())}>
          <MenuLink
            icon="package"
            href="/consignment"
            current={isCurrent("ConsignmentCatalog", "ConsignmentDetail")}
            label={t("consignment-nav")}
          />
        </Show>
        <MenuLink
          icon="clock"
          href={props.scopedHref("/auctions")}
          current={isCurrent("AuctionList")}
          label={t("nav-auction-history")}
        />
        <MenuLink
          icon="activity"
          href={props.scopedHref("/history")}
          current={isCurrent("History")}
          label={t("nav-price-history")}
        />
        <MenuLink
          icon="shield"
          href={props.scopedHref("/compensation-pool")}
          current={isCurrent("CompensationPool")}
          label={t("page-compensation-pool-title")}
        />
      </div>
      <div class="console-nav__group">
        <div class="console-nav__head">{t("console-nav-community")}</div>
        <MenuLink
          icon="message"
          href={props.scopedHref("/forum")}
          current={isCurrent("Forum")}
          label={t("nav-forum")}
        />
        <MenuLink
          icon="file"
          href={props.scopedHref("/rules")}
          current={isCurrent("Rules")}
          label={t("page-rules-title")}
        />
        <MenuLink
          icon="ban"
          href={props.scopedHref("/blacklist")}
          current={isCurrent("Blacklist")}
          label={t("nav-blacklist")}
        />
        <MenuLink
          icon="info"
          href={props.scopedHref("/about")}
          current={isCurrent("About")}
          label={t("page-about-title")}
        />
        <MenuLink
          icon="message"
          href={props.scopedHref("/feedback")}
          current={isCurrent("Feedback")}
          label={t("nav-feedback")}
        />
      </div>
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
