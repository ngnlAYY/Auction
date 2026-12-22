// 寄售页的 Solid 编译和 DOM 替身，保留原有响应式作用域与实际事件绑定。

import { mock } from "bun:test";
import { resolve } from "node:path";
import { createEffect } from "solid-js";

import { solidRenderer } from "../../../../tooling/test-solid-render";
import type { TestElement } from "../catalog/command-scope-fixture";

export { createEffect as effect, createMemo as memo, merge as mergeProps } from "solid-js";
export {
  createComponent,
  createElement,
  createTextNode,
  insert,
  insertNode,
  ref,
  setProp,
} from "../catalog/command-scope-fixture";

// 抽屉经 Portal 渲染到 document.body；替身 DOM 没有 document，Portal 就地透传子节点。
mock.module("@solidjs/web", () => ({
  Portal: (props: { readonly children: unknown }) => props.children,
}));

const pageChunks = new Map(
  ["catalog", "detail", "registration", "owned", "owned-detail"].map((page) => [
    resolve(import.meta.dir, `./${page}.tsx`),
    page,
  ]),
);
const pageChunkRequests: string[] = [];
const load = solidRenderer({
  namespace: "public-consignment-render",
  root: import.meta.dir,
  runtime: import.meta.path,
  sources: [
    "./filter-controls.tsx",
    "./offer-actions.tsx",
    "./pager.tsx",
    "./capability.ts",
    "./columns.tsx",
    "../catalog/columns/index.tsx",
    "./filters.tsx",
    "./preview-drawer.tsx",
    "./pending-view.tsx",
    "./private-page.tsx",
    "./account-list.tsx",
    "./read-view.tsx",
    "./offer-panel.tsx",
    "./comments-panel.tsx",
    "./registration-controls.tsx",
    "../presentation/index.tsx",
    "../presentation/console.tsx",
    "../presentation/mobile.tsx",
    "../presentation/nav-groups.tsx",
    "../router/route.ts",
    "../../../../shared/src/router/index.tsx",
    "../../../../shared/src/router/link.tsx",
    "../../../../shared/src/router/outlet.tsx",
    "../../../../shared/src/ui/components/async-state.tsx",
    "../../../../shared/src/ui/components/dialog.tsx",
    "../../../../shared/src/ui/components/kv.tsx",
    "../../../../shared/src/ui/components/drawer.tsx",
    "../../../../shared/src/ui/components/notice.tsx",
    "../../../../shared/src/ui/components/page-header.tsx",
    "../../../../shared/src/ui/components/pager/index.tsx",
    "../../../../shared/src/ui/components/pager/size.tsx",
    "../../../../shared/src/ui/components/table-columns.tsx",
    "../../../../shared/src/ui/components/time.tsx",
    "../../../../shared/src/ui/components/truncated-text/index.tsx",
    ...pageChunks.keys(),
  ],
  // 寄售页面分块的动态导入经 observePageChunk 计数。
  dynamicImport: (dependency, target) => {
    const page = pageChunks.get(dependency);
    if (page === undefined) return `import(${target})`;
    return `observePageChunk(${JSON.stringify(page)}, () => import(${target}))`;
  },
  prelude: `import { observePageChunk } from ${JSON.stringify(import.meta.path)};\n`,
});

export async function loadDetail() {
  const module: typeof import("./detail") = await load("./detail.tsx");
  return module;
}

export async function loadCatalog() {
  const module: typeof import("./catalog") = await load("./catalog.tsx");
  return module;
}

/** 编译真实砍价面板及其模板子树。 */
export async function loadOffersPanel() {
  const module: typeof import("./offer-panel") = await load("./offer-panel.tsx");
  return module;
}

/** 编译导航和路由出口，但不预先执行寄售页面加载器。 */
export async function loadNavigation() {
  const { NavigationLinks }: typeof import("../presentation") = await load(
    "../presentation/index.tsx",
  );
  const { ConsoleSidebar }: typeof import("../presentation/console") = await load(
    "../presentation/console.tsx",
  );
  const { Navigation }: typeof import("../presentation/mobile") = await load(
    "../presentation/mobile.tsx",
  );
  const { RouteOutlet }: { RouteOutlet: typeof import("@auction/web-shared/router").RouteOutlet } =
    await load("../../../../shared/src/router/outlet.tsx");
  const { PUBLIC_PAGES }: typeof import("../router/route") = await load("../router/route.ts");
  return { NavigationLinks, ConsoleSidebar, Navigation, RouteOutlet, PUBLIC_PAGES };
}

/** 保留 Link 透传属性的响应式更新。 */
export function spread(element: TestElement, sources: readonly Record<string, unknown>[]): void {
  createEffect(
    () => Object.assign({}, ...sources),
    (attributes) => {
      Object.assign(element.attributes, attributes);
    },
  );
}

/** 每次动态导入请求都计数，包括已经在 Bun 缓存中的页面。 */
export function observePageChunk<T>(page: string, load: () => Promise<T>): Promise<T> {
  pageChunkRequests.push(page);
  return load();
}

/** 返回截至当前的寄售页面动态导入请求快照。 */
export function requestedPageChunks(): readonly string[] {
  return [...pageChunkRequests];
}
