// 设备专属纯展示入口；页面数据、表单草稿与命令始终由原有稳定宿主持有。
// 两种控制视图由 CSS 选择，尺寸变化不建立资源、监听器或新的命令生命周期。

import { Link, type RouteMatch } from "@auction/web-shared/router";
import { t } from "@auction/web-shared/ui/i18n";
import type { JSX } from "@solidjs/web";
import { Show, useContext } from "solid-js";

import { PublicSessionResourceContext } from "..";
import { consignmentEnabled, useConsignmentCapability } from "../consignment/capability";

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
      {/* 分组与顺序沿用桌面侧栏（概览 / 行情 / 社区），组标题复用侧栏文案；组内由样式排成两列。 */}
      <div class="public-shell__nav-group">
        <span class="public-shell__nav-head">{t("console-nav-overview")}</span>
        <Link
          href={props.auctionHomeHref}
          aria-current={isCurrent("AuctionIndex", "AuctionPage") ? "page" : "false"}
          onClickOnly={props.resetHomeQuery}
          onClick={() => props.onHome()}
        >
          {t("nav-auctions")}
        </Link>
        <Link
          href={props.scopedHref("/bidlog")}
          aria-current={isCurrent("BidLog") ? "page" : "false"}
        >
          {t("page-bidlog-title")}
        </Link>
        <Link
          href={props.scopedHref("/fulfillment")}
          aria-current={isCurrent("Fulfillment") ? "page" : "false"}
        >
          {t("page-fulfillment-title")}
        </Link>
      </div>
      <div class="public-shell__nav-group">
        <span class="public-shell__nav-head">{t("console-nav-market")}</span>
        <Show when={consignmentEnabled(consignment())}>
          <Link
            href="/consignment"
            aria-current={isCurrent("ConsignmentCatalog", "ConsignmentDetail") ? "page" : "false"}
          >
            {t("consignment-nav")}
          </Link>
        </Show>
        <Link
          href={props.scopedHref("/auctions")}
          aria-current={isCurrent("AuctionList") ? "page" : "false"}
        >
          {t("nav-auction-history")}
        </Link>
        <Link
          href={props.scopedHref("/history")}
          aria-current={isCurrent("History") ? "page" : "false"}
        >
          {t("nav-price-history")}
        </Link>
        <Link
          href={props.scopedHref("/compensation-pool")}
          aria-current={isCurrent("CompensationPool") ? "page" : "false"}
        >
          {t("page-compensation-pool-title")}
        </Link>
      </div>
      <div class="public-shell__nav-group">
        <span class="public-shell__nav-head">{t("console-nav-community")}</span>
        <Link
          href={props.scopedHref("/forum")}
          aria-current={isCurrent("Forum") ? "page" : "false"}
        >
          {t("nav-forum")}
        </Link>
        <Link
          href={props.scopedHref("/rules")}
          aria-current={isCurrent("Rules") ? "page" : "false"}
        >
          {t("page-rules-title")}
        </Link>
        <Link
          href={props.scopedHref("/blacklist")}
          aria-current={isCurrent("Blacklist") ? "page" : "false"}
        >
          {t("nav-blacklist")}
        </Link>
        <Link
          href={props.scopedHref("/about")}
          aria-current={isCurrent("About") ? "page" : "false"}
        >
          {t("page-about-title")}
        </Link>
      </div>
      {/* 末组不带标题：登录入口在顶栏已有，匿名时这里不重复“登录”，只有已登录的“我的信息”与外壳追加的设置。 */}
      <div class="public-shell__nav-group">
        <Show when={authenticated()}>
          <Link
            href={props.scopedHref("/account")}
            aria-current={isCurrent("Me", "Account") ? "page" : "false"}
          >
            {t("nav-my-bids")}
          </Link>
        </Show>
        {props.children}
      </div>
    </>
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
