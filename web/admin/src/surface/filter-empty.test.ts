// 列表空态：没有数据与筛选后无结果的文案区分，以及“清除筛选”动作恢复默认查询。

import { expect, test } from "bun:test";

import { envelopeText } from "@auction/web-shared/testing/envelope-fixture";
import { returnPage } from "../api/returns-fixture";
import { loadRenderModule } from "../solid-render-fixture";
import {
  click,
  type MountedPage,
  okReply,
  type PageRequest,
  textParts,
  withPage,
} from "./browser-page-fixture";
import { alertsQueryCleared, alertsQueryFiltered } from "./query/alerts";
import { deliveriesQueryCleared, deliveriesQueryFiltered } from "./query/deliveries";
import {
  realtimeQueryEventFiltered,
  realtimeQueryFailureFiltered,
  realtimeQueryWithoutEventFilters,
  realtimeQueryWithoutFailureFilters,
} from "./query/realtime";
import { renamesQueryFiltered } from "./query/renames";
import { filterValueFromText } from "./realtime/filter-field";
import { withAdminTree } from "./settlement/settlement-tree-fixture";
import { settle, type TestElement } from "./solid-dom-fixture";

const CLEAR = "清除条件";

function pageSizeOf(request: PageRequest): number {
  return Number(request.url.searchParams.get("page_size"));
}

/** 地址栏里除分页大小以外的条件，即页面当前应用的筛选与视图。 */
function appliedQuery(page: MountedPage): [string, string][] {
  return page.address().filter(([key]) => key !== "page_size");
}

function clearButtons(page: MountedPage) {
  return page.document.querySelectorAll("button").filter((node) => node.textContent === CLEAR);
}

type PageLoader = { readonly page: () => import("@solidjs/web").JSX.Element };

async function mountEmpty(
  modulePath: string,
  address: string,
  empty: (request: PageRequest) => object,
  check: (page: MountedPage) => Promise<void>,
): Promise<void> {
  const { page } = await loadRenderModule<PageLoader>(
    new URL(modulePath, import.meta.url).pathname,
    "page",
  );
  await withPage(address, page, (request) => okReply(empty(request)), check);
}

const listEmpty = (key: string) => (request: PageRequest) => ({
  [key]: [],
  pagination: { page: 1, page_size: pageSizeOf(request), total: 0 },
});

test("users_filtered_empty_offers_clear_and_unfiltered_does_not", async () => {
  await mountEmpty("./users/index.tsx", "/users?name=nobody", listEmpty("users"), async (page) => {
    expect(textParts(page.document.roots)).toContain("没有符合当前筛选条件的记录。");
    expect(appliedQuery(page)).toEqual([["name", "nobody"]]);
    await click(page.document, CLEAR);
    expect(appliedQuery(page)).toEqual([]);
    // 清除后按默认查询重新读取，请求里不再带名称。
    const reads = page.takeRequests();
    expect(reads.at(-1)?.url.searchParams.has("name")).toBe(false);
  });
  await mountEmpty("./users/index.tsx", "/users", listEmpty("users"), (page) => {
    expect(textParts(page.document.roots)).toContain("没有找到用户。");
    expect(clearButtons(page)).toHaveLength(0);
    return Promise.resolve();
  });
});

test("mail_filtered_empty_offers_clear_and_unfiltered_does_not", async () => {
  await mountEmpty(
    "./mail/page.tsx",
    "/mail?world=main&status=failed",
    listEmpty("intakes"),
    async (page) => {
      expect(textParts(page.document.roots)).toContain("没有符合当前筛选条件的记录。");
      await click(page.document, CLEAR);
      expect(appliedQuery(page)).toEqual([]);
    },
  );
  await mountEmpty("./mail/page.tsx", "/mail", listEmpty("intakes"), (page) => {
    expect(textParts(page.document.roots)).toContain("暂无结果。");
    expect(clearButtons(page)).toHaveLength(0);
    // 窄屏隐藏表头后，排序只剩这个控件。
    expect(
      page.document
        .querySelectorAll("div")
        .filter((node) => node.getAttribute("class") === "admin-mobile-sort"),
    ).toHaveLength(1);
    return Promise.resolve();
  });
});

test("returns_filtered_empty_keeps_scope_when_clearing", async () => {
  const { page } = await loadRenderModule<PageLoader>(
    new URL("./returns/list.tsx", import.meta.url).pathname,
    "page",
  );
  const reply = {
    body: envelopeText(returnPage([], 0)),
  };
  const clears = (tree: { elements(p: (n: TestElement) => boolean): TestElement[] }) =>
    tree.elements((node) => node.tag === "button" && node.textContent === CLEAR);
  await withAdminTree(
    "/settlement-returns?scope=all&status=held&world=main&page_size=20",
    async (tree) => {
      tree.requests.installFetch([reply, reply]);
      tree.mount(page);
      await settle();
      const [clear] = clears(tree);
      if (clear === undefined) throw new Error("缺少空态清除按钮");
      clear.click();
      await settle();
      // 范围是视图模式不是筛选，清除只去掉状态与世界。
      expect([...tree.fake.location.searchParams]).toEqual([
        ["page_size", "20"],
        ["scope", "all"],
      ]);
    },
  );
  await withAdminTree("/settlement-returns?page_size=20", async (tree) => {
    tree.requests.installFetch([reply]);
    tree.mount(page);
    await settle();
    expect(clears(tree)).toHaveLength(0);
  });
});

test("audit_filtered_empty_adds_a_second_clear_next_to_the_form", async () => {
  const empty = (request: PageRequest) => ({
    records: [],
    page: 1,
    page_size: pageSizeOf(request),
    total: 0,
    has_more: false,
    next_cursor: null,
    next_cursor_token: "",
  });
  await mountEmpty("./audit/index.tsx", "/audit?actor=ghost", empty, async (page) => {
    await settle();
    expect(textParts(page.document.roots)).toContain("没有符合条件的审计记录。");
    // 表单自带一个清除按钮，空态再给一个。
    expect(clearButtons(page)).toHaveLength(2);
    const emptyStateClear = clearButtons(page)[1];
    if (emptyStateClear === undefined) throw new Error("缺少空态清除按钮");
    emptyStateClear.click();
    expect(appliedQuery(page)).toEqual([]);
  });
  await mountEmpty("./audit/index.tsx", "/audit", empty, async (page) => {
    await settle();
    expect(textParts(page.document.roots)).toContain("暂无审计记录。");
    expect(clearButtons(page)).toHaveLength(1);
  });
});

test("query_helpers_separate_filters_from_sorting_paging_and_context", () => {
  // 告警：缺省的活动状态不是筛选；清除回到缺省并回到第一页。
  expect(alertsQueryFiltered({ status: "active", page: 3n })).toBe(false);
  expect(alertsQueryFiltered({ status: "resolved", page: 1n })).toBe(true);
  expect(alertsQueryCleared()).toEqual({ status: "active", page: 1n });

  // 投递：状态与检索条件都算，排序与页码不算；清除保留排序。
  const delivery = {
    status: "",
    recipient: "",
    reference: "",
    template: "",
    category: "",
    world: "",
    createdFrom: "",
    createdTo: "",
    page: 4n,
    sort: "cod",
    direction: "desc" as const,
  };
  expect(deliveriesQueryFiltered(delivery)).toBe(false);
  expect(deliveriesQueryFiltered({ ...delivery, status: "failed" })).toBe(true);
  expect(deliveriesQueryFiltered({ ...delivery, createdTo: "2026-12-01T00:00:00Z" })).toBe(true);
  expect(deliveriesQueryCleared({ ...delivery, world: "main", status: "failed" })).toEqual({
    ...delivery,
    page: 1n,
  });

  // 改名：只有名称是筛选。
  expect(renamesQueryFiltered({ name: "", page: 2n, sort: "actor", direction: "asc" })).toBe(false);
  expect(renamesQueryFiltered({ name: "a", page: 1n, sort: "", direction: "asc" })).toBe(true);
});

test("realtime_filters_clear_per_section_and_keep_other_sections", () => {
  const base = {
    eventStream: filterValueFromText(""),
    eventKind: filterValueFromText(""),
    eventPage: 3n,
    failureStream: filterValueFromText(""),
    failureConsumer: filterValueFromText(""),
    failureCode: filterValueFromText(""),
    failureState: filterValueFromText(""),
    failurePage: 5n,
    lagPage: 2n,
    pollSeconds: 10,
  };
  expect(realtimeQueryEventFiltered(base)).toBe(false);
  expect(realtimeQueryFailureFiltered(base)).toBe(false);
  const filtered = {
    ...base,
    eventKind: filterValueFromText("bid"),
    failureState: filterValueFromText("dead_letter"),
  };
  expect(realtimeQueryEventFiltered(filtered)).toBe(true);
  expect(realtimeQueryFailureFiltered(filtered)).toBe(true);
  // 无效的历史值也算生效筛选，空态不会把它当成“没有数据”。
  expect(
    realtimeQueryEventFiltered({ ...base, eventStream: { kind: "invalid", values: ["a", "b"] } }),
  ).toBe(true);
  const eventsCleared = realtimeQueryWithoutEventFilters(filtered);
  expect(eventsCleared.eventPage).toBe(1n);
  expect(realtimeQueryEventFiltered(eventsCleared)).toBe(false);
  expect(realtimeQueryFailureFiltered(eventsCleared)).toBe(true);
  expect(eventsCleared.lagPage).toBe(2n);
  const failuresCleared = realtimeQueryWithoutFailureFilters(filtered);
  expect(failuresCleared.failurePage).toBe(1n);
  expect(realtimeQueryFailureFiltered(failuresCleared)).toBe(false);
  expect(realtimeQueryEventFiltered(failuresCleared)).toBe(true);
});
