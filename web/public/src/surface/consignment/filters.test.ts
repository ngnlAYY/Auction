// 寄售查询只接受规格范围内的单值与规范文本；筛选工具栏与世界兜底按钮组测试。

import { expect, test } from "bun:test";
import { resolve } from "node:path";
import { createRouter, RouterContext } from "@auction/web-shared/router";
import { installFakeWindow } from "@auction/web-shared/router/test-window";
import { buildBundle } from "@auction/web-shared/ui/i18n/resource";
import { createLocaleSession, LocaleSessionContext } from "@auction/web-shared/ui/i18n/session";
import { children, createComponent, createEffect, createRoot, flush } from "solid-js";

import { solidRenderer } from "../../../../tooling/test-solid-render";
import { consignmentCatalogParams } from "../../api/consignment-catalog";
import { findElement } from "../catalog/command-scope-fixture.test";
import { CATEGORY_FILTER_FOCUS_IDS, firstVisibleFilterId } from "../filter-focus";
import { PUBLIC_ROUTES } from "../router/route";
import { WorldSwitchContext } from "../shell/contexts";
import {
  CONSIGNMENT_FILTER_FOCUS_IDS,
  CONSIGNMENT_FILTER_OPEN_ID,
  type ConsignmentFilterQuery,
  DEFAULT_CONSIGNMENT_QUERY,
  hasActiveConsignmentFilters,
  parseConsignmentQuery,
} from "./filters";
import { controlEvent, DOMText, mountConsignment, settle } from "./read-fixture.test";

function parse(search: string) {
  return parseConsignmentQuery([...new URLSearchParams(search)]);
}

const loadFiltersRenderer = solidRenderer({
  namespace: "public-consignment-filters-render",
  root: import.meta.dir,
  runtime: resolve(import.meta.dir, "./render-fixture.test.ts"),
  sources: [
    "./filter-controls.tsx",
    "./filters.tsx",
    "../board/world.tsx",
    "../presentation/desktop.tsx",
    "../presentation/mobile.tsx",
    "../router/route.ts",
    "../../../../shared/src/router/index.tsx",
    "../../../../shared/src/router/link.tsx",
  ],
});

async function loadFiltersModule() {
  const module: typeof import("./filters") = await loadFiltersRenderer("./filters.tsx");
  return module;
}

test("默认值独立于拍卖查询，合法偏移边界与表单字符原样往返", () => {
  expect(parse("world=main&page=4&page_size=10&bid_page=5&proxy_page=9")).toEqual({
    mode: null,
    state: null,
    allowOffers: false,
    maxLevel: null,
    includeUnleveled: true,
    sort: "updated_desc",
    category: "",
    q: "",
    page: 1,
    pageSize: 10,
  });
  expect(
    parse(
      "mode=direct&state=displayed&offers=true&max_level=500&include_unleveled=false&sort=price_desc&type=sta,one&name=%25_%2B&consignment_page=51&consignment_page_size=200",
    ),
  ).toEqual({
    mode: "direct",
    state: "displayed",
    allowOffers: true,
    maxLevel: 500,
    includeUnleveled: false,
    sort: "price_desc",
    // 分类按规范顺序保存，与拍卖页的 type 一致。
    category: "one,sta",
    q: "%_+",
    page: 51,
    pageSize: 200,
  });
  expect(parse("max_level=1")?.maxLevel).toBe(1);
  expect(parse("max_level=100000")?.maxLevel).toBe(100_000);
  expect(parse("include_unleveled=true")?.includeUnleveled).toBe(true);
  expect(parse("sort=expires_asc")?.sort).toBe("expires_asc");
  expect(parse("consignment_page_size=1&consignment_page=10001")?.page).toBe(10001);
  // 整串 80 个字符；按空白拆出的每段不超过 128 字节（"🗡" 占 4 字节）。
  const longest = `${"🗡".repeat(32)} ${"🗡".repeat(32)} ${"🗡".repeat(14)}`;
  expect(parse(new URLSearchParams({ name: longest }).toString())?.q).toBe(longest);
});

test("名称按成交历史页口径分词：地址栏与目录请求原样往返", () => {
  const query = parse("name=Leg+Kat%2CSta");
  expect(query?.q).toBe("Leg Kat,Sta");
  if (query === null) throw new Error("合法名称被拒绝");
  expect(consignmentCatalogParams({ ...query, world: null }).get("q")).toBe("Leg Kat,Sta");
});

test.each([
  "mode=registered_only",
  "mode=direct&mode=direct",
  "state=closed",
  "state=resolving",
  "state=available&state=displayed",
  "state=",
  "offers=false",
  "offers=1",
  "offers=",
  "offers=true&offers=true",
  "max_level=0",
  "max_level=01",
  "max_level=+10",
  "max_level=-5",
  "max_level=100001",
  "max_level=1e2",
  "max_level=",
  "max_level=10&max_level=20",
  "include_unleveled=1",
  "include_unleveled=",
  "include_unleveled=true&include_unleveled=false",
  "sort=unknown",
  "sort=",
  "sort=price_asc&sort=price_desc",
  "type=Staff",
  "type=sta,sta",
  "type=",
  "name=",
  "name=staff%0Aaxe",
  "name=staff%E2%80%A8axe",
  "consignment_page=0",
  "consignment_page=9007199254740993",
  "consignment_page=52&consignment_page_size=200",
  "consignment_page_size=201",
  "consignment_page_size=1e2",
  new URLSearchParams({ name: "a".repeat(81) }).toString(),
  // 单段超过 128 字节、只有分隔符、超过 8 个片段，都与服务端一致失败关闭。
  new URLSearchParams({ name: "🗡".repeat(33) }).toString(),
  "name=%2C",
  "name=a+b+c+d+e+f+g+h+i",
])("拒绝非法寄售查询 %s", (search) => {
  expect(parse(search)).toBeNull();
});

test.each(["://", "/EqUiP/", "/EqUip?", "kEy="])("名称拒绝内嵌凭证片段 %s", (fragment) => {
  const query = new URLSearchParams({ name: `before${fragment}after` });
  expect(parse(query.toString())).toBeNull();
});

test("hasActiveConsignmentFilters 仅在全部为缺省且无世界筛选时返回 false", () => {
  expect(hasActiveConsignmentFilters(DEFAULT_CONSIGNMENT_QUERY, null)).toBe(false);
  expect(hasActiveConsignmentFilters(DEFAULT_CONSIGNMENT_QUERY, "main")).toBe(true);
  expect(
    hasActiveConsignmentFilters({ ...DEFAULT_CONSIGNMENT_QUERY, state: "available" }, null),
  ).toBe(true);
  expect(
    hasActiveConsignmentFilters({ ...DEFAULT_CONSIGNMENT_QUERY, allowOffers: true }, null),
  ).toBe(true);
  expect(hasActiveConsignmentFilters({ ...DEFAULT_CONSIGNMENT_QUERY, maxLevel: 500 }, null)).toBe(
    true,
  );
  expect(
    hasActiveConsignmentFilters({ ...DEFAULT_CONSIGNMENT_QUERY, includeUnleveled: false }, null),
  ).toBe(true);
  expect(
    hasActiveConsignmentFilters({ ...DEFAULT_CONSIGNMENT_QUERY, sort: "price_asc" }, null),
  ).toBe(true);
});

test("useConsignmentCatalogQuery 序列化省略默认值并回写非默认新键", async () => {
  const { useConsignmentCatalogQuery } = await loadFiltersModule();
  const installed = installFakeWindow("/consignment");
  let handle: ReturnType<typeof useConsignmentCatalogQuery> | null = null;
  const dispose = createRoot((rootDispose) => {
    handle = useConsignmentCatalogQuery();
    return rootDispose;
  });
  try {
    flush();
    if (handle === null) throw new Error("未挂载寄售查询钩子");
    const queryHandle: ReturnType<typeof useConsignmentCatalogQuery> = handle;
    queryHandle.push({
      ...DEFAULT_CONSIGNMENT_QUERY,
      state: "available",
      allowOffers: true,
      maxLevel: 500,
      includeUnleveled: false,
      sort: "price_asc",
    });
    expect(installed.fake.location.search).toBe(
      "?state=available&offers=true&max_level=500&include_unleveled=false&sort=price_asc",
    );
    queryHandle.push(DEFAULT_CONSIGNMENT_QUERY);
    expect(installed.fake.location.search).toBe("");
  } finally {
    dispose();
    installed.restore();
  }
});

test("Filters 触发状态/可砍价/等级/排序/搜索清除回调与结果统计条和 onClearAll", async () => {
  const { Filters } = await loadFiltersModule();
  const applied: ConsignmentFilterQuery[] = [];
  let clearedAll = 0;
  const page = await mountConsignment("/consignment", () =>
    createComponent(Filters, {
      query: {
        ...DEFAULT_CONSIGNMENT_QUERY,
        state: "available",
        allowOffers: true,
        maxLevel: 500,
        includeUnleveled: false,
        sort: "price_asc",
        q: "Oak",
      },
      rejected: null,
      registrationReady: false,
      total: 12,
      onApply: (next) => applied.push(next),
      onReject: () => {},
      onClearAll: () => {
        clearedAll += 1;
      },
    }),
  );
  await settle();
  expect(page.text()).toContain("12 listings");
  // 手机筛选按钮显示已选条件数（与摘要栏标签条一致）；排序标签只显示取值，不带前缀。
  expect(page.text()).toContain("Filters (6)");
  // 清除筛选后的焦点接线：触控布局分类控件都隐藏时，焦点候选必须落到带 id 的“筛选”按钮上。
  const openBtn = page.find(
    (node) =>
      node.tag === "button" &&
      String(node.attributes.class).includes("public-consignment-filter-open"),
  );
  expect(openBtn?.attributes.id).toBe(CONSIGNMENT_FILTER_OPEN_ID);
  expect(
    firstVisibleFilterId(CONSIGNMENT_FILTER_FOCUS_IDS, (id) => id === CONSIGNMENT_FILTER_OPEN_ID),
  ).toBe(CONSIGNMENT_FILTER_OPEN_ID);
  expect(firstVisibleFilterId(CONSIGNMENT_FILTER_FOCUS_IDS, () => true)).toBe(
    CATEGORY_FILTER_FOCUS_IDS[0] ?? null,
  );
  expect(page.text()).not.toContain("Sort listings: ");
  expect(
    page.find((node) => node.attributes.class === "public-consignment-filter-bar"),
  ).not.toBeNull();

  // 切换状态、可砍价、排序与快速清除搜索词。
  const stateBtn = page.find(
    (node) => node.tag === "button" && DOMText(node) === "Awaiting equipment delivery",
  );
  controlEvent(stateBtn, "onClick");
  expect(applied.at(-1)?.state).toBe("awaiting_deposit");

  const offersBtn = page.find(
    (node) => node.tag === "button" && DOMText(node) === "Offers open only",
  );
  expect(offersBtn?.attributes["aria-pressed"]).toBe("true");
  controlEvent(offersBtn, "onClick");
  expect(applied.at(-1)?.allowOffers).toBe(false);

  const sortSelect = page.find((node) => node.tag === "select" && node.attributes.name === "sort");
  controlEvent(sortSelect, "onChange", "level_desc");
  expect(applied.at(-1)?.sort).toBe("level_desc");

  const searchClear = page.find(
    (node) =>
      node.tag === "button" &&
      typeof node.attributes.class === "string" &&
      node.attributes.class.includes("public-consignment-search__clear"),
  );
  controlEvent(searchClear, "onClick");
  expect(applied.at(-1)?.q).toBe("");

  // 点击一键重置触发 onClearAll。
  const resetBtn = page.find((node) => node.tag === "button" && DOMText(node) === "Clear filters");
  controlEvent(resetBtn, "onClick");
  expect(clearedAll).toBe(1);
});

test("单拍卖世界下 WorldSwitchContext.selectable 为 false 时渲染跨世界兜底按钮组并更新 world 与清除页码", async () => {
  const { Filters } = await loadFiltersModule();
  const installed = installFakeWindow("/consignment?mode=direct&consignment_page=3");
  const ftl = Bun.file(`${import.meta.dir}/../../../i18n/en.ftl`);
  const bundle = buildBundle("en", await ftl.text(), "en", null);
  if (!bundle.ok) throw new Error("测试译文加载失败");

  const mounted = createRoot((dispose) => {
    const locale = createLocaleSession(bundle.value, "en");
    const router = createRouter({ routes: PUBLIC_ROUTES });
    const tree = children(() =>
      createComponent(LocaleSessionContext, {
        value: locale,
        get children() {
          return createComponent(RouterContext, {
            value: router,
            get children() {
              return createComponent(WorldSwitchContext, {
                value: {
                  options: () => [{ value: "main", disabled: false }],
                  current: () => "main",
                  choose() {},
                  selectable: () => false,
                },
                get children() {
                  return createComponent(Filters, {
                    query: { ...DEFAULT_CONSIGNMENT_QUERY, mode: "direct", page: 3 },
                    rejected: null,
                    registrationReady: false,
                    onApply: () => {},
                    onReject: () => {},
                  });
                },
              });
            },
          });
        },
      }),
    );
    createEffect(
      () => DOMText(tree()),
      () => {},
    );
    flush();
    return { dispose, tree };
  });

  try {
    const worldNav = findElement(
      mounted.tree(),
      (node) => node.tag === "nav" && node.attributes["aria-label"] === "World",
    );
    expect(worldNav).not.toBeNull();
    const isekaiBtn = findElement(
      worldNav,
      (node) => node.tag === "button" && DOMText(node) === "Isekai",
    );
    const allBtn = findElement(
      worldNav,
      (node) => node.tag === "button" && DOMText(node) === "All worlds",
    );
    expect(isekaiBtn).not.toBeNull();
    expect(allBtn?.attributes["aria-pressed"]).toBe("true");

    controlEvent(isekaiBtn, "onClick");
    expect(installed.fake.location.searchParams.get("world")).toBe("isekai");
    expect(installed.fake.location.searchParams.has("consignment_page")).toBe(false);
    expect(installed.fake.location.searchParams.get("mode")).toBe("direct");

    controlEvent(allBtn, "onClick");
    expect(installed.fake.location.searchParams.has("world")).toBe(false);
  } finally {
    mounted.dispose();
    flush();
    installed.restore();
  }
});

test("Filters 等级上限校验/微任务失焦防冲突、标签逐项移除与未传 onClearAll 时的缺省重置", async () => {
  const { Filters } = await loadFiltersModule();
  const applied: ConsignmentFilterQuery[] = [];
  const page = await mountConsignment("/consignment", () =>
    createComponent(Filters, {
      query: { ...DEFAULT_CONSIGNMENT_QUERY, maxLevel: 200, includeUnleveled: false },
      rejected: null,
      registrationReady: false,
      onApply: (next) => applied.push(next),
      onReject: () => {},
    }),
  );
  await settle();
  const maxInput = page.find(
    (node) => node.tag === "input" && node.attributes.name === "max_level",
  );
  const unleveledCheck = page.find(
    (node) => node.tag === "input" && node.attributes.name === "include_unleveled",
  );
  expect(maxInput?.attributes.value).toBe("200");
  // “不显示无等级”的标签文案直接写“不含无等级”，不再是含混的“显示无等级装备：不允许”。
  expect(page.text()).toContain("Excludes unleveled");
  expect(page.text()).not.toContain("Not allowed");

  // 非法等级（如 "0"）拒绝调用 onApply 并显示错误提示。
  controlEvent(maxInput, "onInput", "0");
  controlEvent(maxInput, "onBlur");
  await Promise.resolve();
  flush();
  expect(applied).toHaveLength(0);
  expect(
    page.find((node) => node.attributes.id === "public-consignment-level-error"),
  ).not.toBeNull();

  // 合法等级失焦后接复选框切换，只在 change 合并提交一次。
  controlEvent(maxInput, "onInput", "350");
  controlEvent(maxInput, "onBlur");
  controlEvent(unleveledCheck, "onChange", true);
  await Promise.resolve();
  flush();
  expect(applied).toHaveLength(1);
  expect(applied[0]).toMatchObject({ maxLevel: 350, includeUnleveled: true, page: 1 });

  // 逐项移除标签：点击 max_level 芯片的移除按钮。
  const removeMax = page.find(
    (node) =>
      node.tag === "button" &&
      typeof node.attributes.class === "string" &&
      node.attributes.class.includes("public-consignment-filter-chip") &&
      node.attributes["aria-label"] === "Remove filter: Level limit",
  );
  controlEvent(removeMax, "onClick");
  expect(applied.at(-1)?.maxLevel).toBeNull();

  // 未传 onClearAll 时点击重置按钮应回退调用 onApply(DEFAULT_CONSIGNMENT_QUERY)。
  const resetBtn = page.find((node) => node.tag === "button" && DOMText(node) === "Clear filters");
  controlEvent(resetBtn, "onClick");
  expect(applied.at(-1)).toEqual(DEFAULT_CONSIGNMENT_QUERY);
});
