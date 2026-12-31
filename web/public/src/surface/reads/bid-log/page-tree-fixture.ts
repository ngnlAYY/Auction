// 读取页按生产 Solid 规则编译，复用离线 DOM 与 History 替身。

import { resolve } from "node:path";
import { type LocaleSession, LocaleSessionContext } from "@auction/web-shared/ui/i18n";
import { createEffect, type Element } from "solid-js";

import { solidRenderer } from "../../../../../tooling/test-solid-render";
import {
  createComponent,
  findElement,
  type TestElement,
} from "../../catalog/command-scope-fixture";
import { mountReadPage } from "../../pagination/browser-fixture";

const load = solidRenderer({
  namespace: "public-round-page-test",
  root: import.meta.dir,
  runtime: resolve(import.meta.dir, "../../shell/navigation-fixture.ts"),
  sources: [
    "index.tsx",
    "../fulfillment/index.tsx",
    "world-filter.tsx",
    "../../board/world.tsx",
    "../lot-filter.tsx",
    "../round-select.tsx",
    "../../../../../shared/src/ui/components/async-state.tsx",
    "../../../../../shared/src/ui/components/page-header.tsx",
  ],
});
const LOCALE: LocaleSession = {
  current: () => "en",
  selected: () => "en",
  isReady: () => true,
  error: () => null,
  bootstrap() {},
  switch() {},
};

/** 挂载生产页面一次；告警、按钮和请求都来自同一棵响应式页面树。 */
export async function mountRoundPage(href: string, bidLog: boolean) {
  const render = await loadRoundPage(bidLog);
  let tree: Element = null;
  const mounted = mountReadPage(href, () => {
    tree = createComponent(LocaleSessionContext, {
      value: LOCALE,
      get children() {
        return createComponent(render, {});
      },
    });
    createEffect(
      () => findElement(tree, () => false),
      () => {},
    );
  });
  return {
    ...mounted,
    find: (match: (element: TestElement) => boolean) => mounted.run(() => findElement(tree, match)),
  };
}

async function loadRoundPage(bidLog: boolean): Promise<() => Element> {
  if (bidLog) {
    const { BidLog }: typeof import(".") = await load("index.tsx");
    return BidLog;
  }
  const { Fulfillment }: typeof import("../fulfillment") = await load("../fulfillment/index.tsx");
  return Fulfillment;
}
