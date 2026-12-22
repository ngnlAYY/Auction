// 主导航的分组表：桌面侧栏与手机菜单共用目标、顺序、图标、标题与当前页判定，链接外观由外壳给出。

import type { RouteMatch } from "@auction/web-shared/router";
import { t } from "@auction/web-shared/ui/i18n";
import type { JSX } from "@solidjs/web";
import { Show } from "solid-js";

export interface NavEntry {
  readonly icon: string;
  readonly path: string;
  readonly label: string;
  /** 这些路由算作本入口的当前页。 */
  readonly routes: readonly string[];
  /** 寄售入口：按能力显隐，地址不带世界范围。 */
  readonly consignment?: true;
}

const GROUPS: readonly { readonly head: string; readonly entries: readonly NavEntry[] }[] = [
  {
    head: "console-nav-overview",
    entries: [
      { icon: "grid", path: "/", label: "nav-auctions", routes: ["AuctionIndex", "AuctionPage"] },
      { icon: "list", path: "/bidlog", label: "page-bidlog-title", routes: ["BidLog"] },
      {
        icon: "package",
        path: "/fulfillment",
        label: "page-fulfillment-title",
        routes: ["Fulfillment"],
      },
    ],
  },
  {
    head: "console-nav-market",
    entries: [
      {
        icon: "package",
        path: "/consignment",
        label: "consignment-nav",
        routes: ["ConsignmentCatalog", "ConsignmentDetail"],
        consignment: true,
      },
      { icon: "clock", path: "/auctions", label: "nav-auction-history", routes: ["AuctionList"] },
      { icon: "activity", path: "/history", label: "nav-price-history", routes: ["History"] },
      {
        icon: "shield",
        path: "/compensation-pool",
        label: "page-compensation-pool-title",
        routes: ["CompensationPool"],
      },
    ],
  },
  {
    head: "console-nav-community",
    entries: [
      { icon: "message", path: "/forum", label: "nav-forum", routes: ["Forum"] },
      { icon: "file", path: "/rules", label: "page-rules-title", routes: ["Rules"] },
      { icon: "ban", path: "/blacklist", label: "nav-blacklist", routes: ["Blacklist"] },
      { icon: "info", path: "/about", label: "page-about-title", routes: ["About"] },
      { icon: "message", path: "/feedback", label: "nav-feedback", routes: ["Feedback"] },
    ],
  },
];

export function isCurrentRoute(route: RouteMatch, names: readonly string[]): boolean {
  return route.kind === "matched" && names.includes(route.name);
}

/** 在组件体内直接调用：分组与条目是固定表，只有链接属性与寄售门控随响应式值变化。 */
export function navGroups(
  consignmentShown: () => boolean,
  renderLink: (entry: NavEntry) => JSX.Element,
): JSX.Element[] {
  return GROUPS.map((group) => (
    <div class="console-nav__group">
      <div class="console-nav__head">{t(group.head)}</div>
      {group.entries.map((entry) =>
        entry.consignment ? (
          <Show when={consignmentShown()}>{renderLink(entry)}</Show>
        ) : (
          renderLink(entry)
        ),
      )}
    </div>
  ));
}
