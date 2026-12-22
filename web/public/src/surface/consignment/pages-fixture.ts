// 权利、重列、损失回执、购买确认、订单与本人详情及寄件指引页的测试夹具：独立的 Solid 编译与挂载，
// 不经生产路由表；渲染运行期与共享组件源码清单供其他寄售页夹具复用。

import type { Element } from "solid-js";

import { solidRenderer } from "../../../../tooling/test-solid-render";
import { ALICE } from "../shell/session-fixture";
import { mountPublicPage, nativeIntervals, settle, withSecondTicker } from "./page-mount-fixture";

export { createEffect as effect, createMemo as memo, merge as mergeProps } from "solid-js";
export {
  createComponent,
  insert,
  insertNode,
  setProp,
} from "../catalog/command-scope-fixture";
export { createElement, createTextNode, ref, spread } from "../shell/navigation-fixture";
export { ALICE };

/** 寄售页编译都要带上的共享组件源码。 */
export const SHARED_SOURCES: readonly string[] = [
  "../../../../shared/src/router/index.tsx",
  "../../../../shared/src/router/link.tsx",
  "../../../../shared/src/ui/components/async-state.tsx",
  "../../../../shared/src/ui/components/notice.tsx",
  "../../../../shared/src/ui/components/page-header.tsx",
  "../../../../shared/src/ui/components/drawer.tsx",
  "../../../../shared/src/ui/components/dialog.tsx",
  "../../../../shared/src/ui/components/kv.tsx",
  "../../../../shared/src/ui/components/time.tsx",
];

const load = solidRenderer({
  namespace: "p7p1-render",
  root: import.meta.dir,
  runtime: import.meta.path,
  sources: [
    "./filter-controls.tsx",
    "./rights.tsx",
    "./relist.tsx",
    "./loss-receipt.tsx",
    "./purchase-confirm.tsx",
    "./order-detail.tsx",
    "./owned-detail.tsx",
    "./deposit-instructions.tsx",
    "./pending-view.tsx",
    "./detail.tsx",
    "./read-view.tsx",
    "./filters.tsx",
    "./private-page.tsx",
    ...SHARED_SOURCES,
  ],
});

export async function loadPages() {
  const { RightsPage }: typeof import("./rights") = await load("./rights.tsx");
  const { RelistPage }: typeof import("./relist") = await load("./relist.tsx");
  const { LossReceiptPage }: typeof import("./loss-receipt") = await load("./loss-receipt.tsx");
  const { PurchaseConfirm }: typeof import("./purchase-confirm") =
    await load("./purchase-confirm.tsx");
  const { OwnedDetail }: typeof import("./owned-detail") = await load("./owned-detail.tsx");
  const { DepositInstructionsPage }: typeof import("./deposit-instructions") = await load(
    "./deposit-instructions.tsx",
  );
  const { OrderDetail }: typeof import("./order-detail") = await load("./order-detail.tsx");
  return {
    OrderDetail,
    RightsPage,
    RelistPage,
    LossReceiptPage,
    PurchaseConfirm,
    OwnedDetail,
    DepositInstructionsPage,
  };
}

export function sessionMemory() {
  return new Map<string, string>();
}

/** 挂载页面；用户为空表示未登录，权利页不依赖登录。 */
export async function mountPage(
  initialUrl: string,
  render: () => Element,
  user: typeof ALICE | null = ALICE,
  storage = sessionMemory(),
) {
  const page = await mountPublicPage({
    url: initialUrl,
    render,
    user,
    sessionStorage: storage,
    window: { isSecureContext: false, ...nativeIntervals() },
    wrap: withSecondTicker,
  });
  return { ...page, storage };
}

export { settle };
