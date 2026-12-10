// 公开目录的能力门、筛选、分页、数据列表和错误状态测试。

import { expect, test } from "bun:test";
import { createComponent } from "solid-js";
import { findElement } from "../catalog/command-scope-fixture.test";
import { detail, LISTINGS_PATH, pageResponse, summary } from "./order-fixture.test";
import {
  controlEvent,
  DOMText,
  failure,
  fakeClock,
  fakeFetch,
  LISTING_A,
  LISTING_B,
  mountConsignment,
  response,
  STATUS_PATH,
  settle,
  status,
} from "./read-fixture.test";
import { loadCatalog } from "./render-fixture.test";

test.each([
  ["关闭", () => response(status(false)), "The consignment market is disabled", 0, false],
  ["开启可登记", () => response(status(true)), "Fake Oak Staff", 1, true],
  ["开启暂不可登记", () => response(status(true, false)), "Fake Oak Staff", 1, false],
  [
    "查询失败",
    () => failure(503, "consignment_unavailable"),
    "The consignment market is temporarily unavailable",
    0,
    false,
  ],
] as const)(
  "%s时按能力渲染并决定是否读取目录",
  async (_, statusReply, text, count, registerShown) => {
    const { ConsignmentCatalog } = await loadCatalog();
    const pending = Promise.withResolvers<Response>();
    let retry = false;
    const transport = fakeFetch(({ url }) =>
      url.pathname === STATUS_PATH
        ? retry
          ? response(status(true))
          : pending.promise
        : pageResponse(url, [summary()]),
    );
    const page = await mountConsignment(
      "/consignment",
      () => createComponent(ConsignmentCatalog, {}),
      true,
    );
    try {
      await settle();
      expect(page.text()).toContain("Loading");
      expect(transport.requests.map(({ url }) => url.pathname)).toEqual([STATUS_PATH]);
      pending.resolve(statusReply());
      await settle();
      expect(page.text()).toContain(text);
      expect(transport.requests.filter(({ url }) => url.pathname === LISTINGS_PATH)).toHaveLength(
        count,
      );
      // 登记入口仅在登记就绪时出现在工具栏；我的挂单与我的订单在账号弹出框，页面本身始终没有。
      const register = page.find((node) => node.attributes.href === "/consignment/new");
      expect(register !== null).toBe(registerShown);
      for (const href of ["/consignment/me", "/consignment/offers", "/consignment/orders"]) {
        expect(page.find((node) => node.attributes.href === href)).toBeNull();
      }
      if (text.includes("temporarily unavailable")) {
        retry = true;
        controlEvent(
          page.find((node) => node.tag === "button" && DOMText(node) === "Retry"),
          "onClick",
        );
        await settle();
        expect(page.text()).toContain("Fake Oak Staff");
      }
    } finally {
      page.dispose();
      transport.restore();
    }
  },
);

test("筛选由地址恢复、写回和后退，世界归外壳键，保留拍卖查询与片段", async () => {
  const { ConsignmentCatalog } = await loadCatalog();
  const transport = fakeFetch(({ url }) =>
    url.pathname === STATUS_PATH ? response(status(true)) : pageResponse(url, []),
  );
  const page = await mountConsignment(
    "/consignment?world=isekai&mode=consigned&type=sta,shd&name=a%25_%E5%89%91&consignment_page=2&bid_page=5&proxy_page=4&page_size=50#kept",
    () => createComponent(ConsignmentCatalog, {}),
  );
  const button = (text: string) =>
    page.find((node) => node.tag === "button" && DOMText(node) === text);
  const input = () => page.find((node) => node.attributes.name === "name");
  try {
    await settle();
    expect(transport.requests[1]?.url.search).toBe(
      "?world=isekai&mode=consigned&category=Staff%2CShield&q=a%25_%E5%89%91&page=2&page_size=10",
    );
    expect(input()?.attributes.value).toBe("a%_剑");
    expect(page.find((node) => node.attributes.href === "/consignment/me")).toBeNull();

    controlEvent(button("Direct sale"), "onClick");
    await settle();
    // 点击即生效并回到第一页；多选分类按规范顺序以逗号连接。
    expect(transport.requests.at(-1)?.url.search).toBe(
      "?world=isekai&mode=direct&category=Staff%2CShield&q=a%25_%E5%89%91&page=1&page_size=10",
    );
    controlEvent(input(), "onInput", "oak + %");
    expect(transport.requests.filter(({ url }) => url.pathname === LISTINGS_PATH)).toHaveLength(2);
    controlEvent(
      page.find((node) => node.attributes.class === "public-consignment-search"),
      "onSubmit",
    );
    await settle();
    expect(transport.requests.at(-1)?.url.search).toBe(
      "?world=isekai&mode=direct&category=Staff%2CShield&q=oak+%2B+%25&page=1&page_size=10",
    );
    expect(Object.fromEntries(page.location.searchParams)).toEqual({
      world: "isekai",
      mode: "direct",
      type: "sta,shd",
      name: "oak + %",
      bid_page: "5",
      proxy_page: "4",
      page_size: "50",
    });
    expect(page.location.hash).toBe("#kept");
    page.back();
    await settle();
    expect(input()?.attributes.value).toBe("a%_剑");
    expect(transport.requests.at(-1)?.url.search).toContain("mode=direct");
  } finally {
    page.dispose();
    transport.restore();
  }
});

const FAKE_EQUIPMENT_LINK = "HTTPS://example.invalid/EqUiP/42?KeY=0000000042";
const INVALID_LINK_NOTICE = "A keyword contains invalid characters";

test.each(["name"] as const)("粘贴装备链接提交 %s 时拒绝写历史和读取目录", async (field) => {
  const { ConsignmentCatalog } = await loadCatalog();
  const transport = fakeFetch(({ url }) =>
    url.pathname === STATUS_PATH ? response(status(true)) : pageResponse(url, []),
  );
  const page = await mountConsignment("/consignment?world=main&consignment_page=2", () =>
    createComponent(ConsignmentCatalog, {}),
  );
  try {
    await settle();
    expect(transport.requests.at(-1)?.url.search).toBe("?world=main&page=2&page_size=10");
    const address = page.location.href;
    const writes = page.historyWrites.length;
    const reads = () => transport.requests.filter(({ url }) => url.pathname === LISTINGS_PATH);
    const readCount = reads().length;
    controlEvent(
      page.find((node) => node.attributes.name === field),
      "onInput",
      FAKE_EQUIPMENT_LINK,
    );
    controlEvent(
      page.find((node) => node.attributes.class === "public-consignment-search"),
      "onSubmit",
    );
    await settle();
    page.focus();
    await settle();
    expect(page.location.href === address).toBe(true);
    expect(page.historyWrites).toHaveLength(writes);
    expect(reads()).toHaveLength(readCount);
    expect(transport.requests.some(({ url }) => url.searchParams.has(field))).toBe(false);
    expect(page.text()).toContain(INVALID_LINK_NOTICE);
    const clear = page.find((node) => node.tag === "button" && DOMText(node) === "Clear");
    controlEvent(clear, "onClick");
    await settle();
    expect(transport.requests.at(-1)?.url.search).toBe("?world=main&page=1&page_size=10");
    expect(page.location.search).toBe("?world=main");
  } finally {
    page.dispose();
    transport.restore();
  }
});

test.each(["name"] as const)(
  "恢复含装备链接的 %s 书签时清除地址中的凭证且不读取或回显",
  async (field) => {
    const { ConsignmentCatalog } = await loadCatalog();
    const transport = fakeFetch(({ url }) =>
      url.pathname === STATUS_PATH ? response(status(true)) : pageResponse(url, []),
    );
    const key = field;
    const params = new URLSearchParams({ world: "main", [key]: FAKE_EQUIPMENT_LINK });
    const page = await mountConsignment(`/consignment?${params}#kept`, () =>
      createComponent(ConsignmentCatalog, {}),
    );
    try {
      await settle();
      expect(page.location.searchParams.has(key)).toBe(false);
      expect(page.location.search).toBe("?world=main");
      expect(page.location.hash).toBe("#kept");
      expect(transport.requests.map(({ url }) => url.pathname)).toEqual([STATUS_PATH]);
      expect(transport.requests.some(({ url }) => url.searchParams.has(field))).toBe(false);
      expect(page.find((node) => node.attributes.name === field)?.attributes.value === "").toBe(
        true,
      );
      expect(page.text().includes(FAKE_EQUIPMENT_LINK)).toBe(false);
      expect(page.text()).toContain(INVALID_LINK_NOTICE);
      controlEvent(
        page.find((node) => node.tag === "button" && DOMText(node) === "Clear"),
        "onClick",
      );
      await settle();
      expect(transport.requests.at(-1)?.url.search).toBe("?world=main&page=1&page_size=10");
    } finally {
      page.dispose();
      transport.restore();
    }
  },
);

test("切换筛选和离开目录均中止传给 fetch 的在途请求", async () => {
  const { ConsignmentCatalog } = await loadCatalog();
  const pending = Promise.withResolvers<void>();
  const transport = fakeFetch(({ url }) =>
    url.pathname === STATUS_PATH
      ? response(status(true))
      : pending.promise.then(() => pageResponse(url, [])),
  );
  const page = await mountConsignment("/consignment", () =>
    createComponent(ConsignmentCatalog, {}),
  );
  try {
    await settle();
    const reads = () => transport.requests.filter(({ url }) => url.pathname === LISTINGS_PATH);
    expect(reads()).toHaveLength(1);
    const first = reads()[0]?.init?.signal;
    expect(first?.aborted).toBe(false);
    controlEvent(
      page.find((node) => node.attributes.name === "name"),
      "onInput",
      "oak",
    );
    controlEvent(
      page.find((node) => node.attributes.class === "public-consignment-search"),
      "onSubmit",
    );
    await settle();
    const abortedOnFilterChange = first?.aborted;
    expect(reads()).toHaveLength(2);
    const next = reads()[1];
    expect(next?.url.searchParams.get("q")).toBe("oak");
    expect(next?.init?.signal?.aborted).toBe(false);
    page.dispose();
    expect({ abortedOnFilterChange, abortedOnLeave: next?.init?.signal?.aborted }).toEqual({
      abortedOnFilterChange: true,
      abortedOnLeave: true,
    });
  } finally {
    page.dispose();
    pending.resolve();
    await settle();
    transport.restore();
  }
});

test("预设、自定义 37、翻页与非法页长只操作寄售分页", async () => {
  const { ConsignmentCatalog } = await loadCatalog();
  const transport = fakeFetch(({ url }) =>
    url.pathname === STATUS_PATH ? response(status(true)) : pageResponse(url, [summary()], 117),
  );
  const page = await mountConsignment("/consignment?bid_page=8&proxy_page=6", () =>
    createComponent(ConsignmentCatalog, {}),
  );
  const input = (name: string) => page.find((node) => node.attributes.name === name);
  const custom = () => page.find((node) => node.attributes.class === "ui-pager__custom");
  try {
    await settle();
    for (const size of [10, 20, 50, 100]) {
      expect(
        page.find((node) => node.tag === "option" && node.attributes.value === String(size)),
      ).not.toBeNull();
    }
    controlEvent(input("page_size"), "onChange", "50");
    await settle();
    expect(page.location.searchParams.get("consignment_page_size")).toBe("50");
    expect(transport.requests.at(-1)?.url.search).toBe("?page=1&page_size=50");

    controlEvent(input("custom_page_size"), "onInput", "201");
    controlEvent(custom(), "onSubmit");
    await settle();
    expect(transport.requests).toHaveLength(3);
    expect(input("custom_page_size")?.attributes["aria-invalid"]).toBe("true");

    controlEvent(input("custom_page_size"), "onInput", "37");
    controlEvent(custom(), "onSubmit");
    await settle();
    expect(transport.requests.at(-1)?.url.search).toBe("?page=1&page_size=37");
    expect(page.location.searchParams.get("consignment_page_size")).toBe("37");
    expect(input("custom_page_size")?.attributes.value).toBe("37");

    controlEvent(
      page.find((node) => node.tag === "button" && node.attributes["aria-label"] === "Next"),
      "onClick",
    );
    await settle();
    expect(page.location.searchParams.get("consignment_page")).toBe("2");
    expect(transport.requests.at(-1)?.url.search).toBe("?page=2&page_size=37");
    expect(page.location.searchParams.get("bid_page")).toBe("8");
    expect(page.location.searchParams.get("proxy_page")).toBe("6");
    expect(page.location.searchParams.has("page_size")).toBe(false);
    expect(page.location.searchParams.has("movement_page_size")).toBe(false);
  } finally {
    page.dispose();
    transport.restore();
  }
});

test("非寄售、待寄与可购列表行按状态展示告知和购买入口", async () => {
  const { ConsignmentCatalog } = await loadCatalog();
  const availableId = "00000000-0000-4000-8000-0000000000c3";
  const availableSummary = {
    ...summary(LISTING_B),
    listing_id: availableId,
    name: "Fake Obsidian Blade",
    category: "One-Handed",
    state: "available" as const,
    generation: 1,
    allowed_actions: ["purchase" as const],
    purchasable: true,
  };
  const transport = fakeFetch(({ url }) =>
    url.pathname === STATUS_PATH
      ? response(status(true))
      : pageResponse(url, [
          { ...summary(), seller_verified: false },
          summary(LISTING_B),
          availableSummary,
        ]),
  );
  const page = await mountConsignment("/consignment", () =>
    createComponent(ConsignmentCatalog, {}),
  );
  try {
    await settle();
    const table = page.find((node) => node.tag === "table");
    expect(table?.attributes.class).toBe("public-consignment-catalog__table");
    expect(page.find((node) => node.tag === "colgroup")?.attributes["data-table-layout"]).toBe(
      "public-consignment-catalog",
    );
    for (const header of [
      "Item",
      "Equipment category",
      "Level",
      "World",
      "Listing mode",
      "Seller",
      "Asking price (Credits)",
      "Status",
      "Actions",
    ]) {
      expect(DOMText(table)).toContain(header);
    }

    const direct = page.find(
      (node) => node.tag === "tr" && DOMText(node).includes("Fake Oak Staff"),
    );
    const deposit = page.find(
      (node) => node.tag === "tr" && DOMText(node).includes("Fake Iron Shield"),
    );
    const available = page.find(
      (node) => node.tag === "tr" && DOMText(node).includes("Fake Obsidian Blade"),
    );
    expect(DOMText(direct)).toContain("1,234c");
    expect(DOMText(direct)).toContain("Fake Seller · Self-reported by the seller, not verified");
    expect(DOMText(deposit)).not.toContain("not verified");
    expect(DOMText(direct)).toContain("Contact the seller in game");
    expect(DOMText(direct)).not.toContain("does not yet hold");
    expect(DOMText(deposit)).toContain("does not yet hold the equipment");
    expect(DOMText(deposit)).not.toContain("Contact the seller");
    expect(DOMText(available)).toContain("Buy now");
    expect(DOMText(available)).not.toContain("does not yet hold");
    expect(DOMText(available)).not.toContain("Contact the seller");
    const href = (listingId: string) => `/consignment/listings/${listingId}`;
    expect(page.find((node) => node.attributes.href === href(LISTING_A))).not.toBeNull();
    expect(page.find((node) => node.attributes.href === href(LISTING_B))).not.toBeNull();
    expect(
      page.find((node) => node.attributes.href === `${href(availableId)}/purchase`),
    ).not.toBeNull();
    expect(
      page.find(
        (node) =>
          node.tag === "tr" &&
          DOMText(node).includes("Fake Iron Shield") &&
          node.nodes.some((region) => findTransactionControl(region(), href(LISTING_B))),
      ),
    ).toBeNull();
    // 渲染列表时不预拉取任何单条挂单详情，各行均提供只读预览按钮。
    expect(
      transport.requests.filter(({ url }) => url.pathname.startsWith(`${LISTINGS_PATH}/`)),
    ).toEqual([]);
    expect(
      page.find(
        (node) =>
          node.tag === "tr" &&
          DOMText(node).includes("Fake Iron Shield") &&
          node.nodes.some((region) => findPreviewButton(region())),
      ),
    ).not.toBeNull();
  } finally {
    page.dispose();
    transport.restore();
  }
});

function findPreviewButton(region: unknown): boolean {
  if (Array.isArray(region)) return region.some(findPreviewButton);
  if (typeof region === "function") return findPreviewButton(region());
  if (region === null || typeof region !== "object" || !("tag" in region)) return false;
  if (
    region.tag === "button" &&
    "attributes" in region &&
    region.attributes !== null &&
    typeof region.attributes === "object" &&
    "class" in region.attributes &&
    region.attributes.class === "public-consignment-catalog__preview"
  ) {
    return true;
  }
  return "nodes" in region && Array.isArray(region.nodes) && region.nodes.some(findPreviewButton);
}

function findTransactionControl(region: unknown, detailsHref: string): boolean {
  if (Array.isArray(region))
    return region.some((node) => findTransactionControl(node, detailsHref));
  if (typeof region === "function") return findTransactionControl(region(), detailsHref);
  if (region === null || typeof region !== "object" || !("tag" in region)) return false;
  if (region.tag === "form") return true;
  if (region.tag === "button") {
    const className =
      "attributes" in region &&
      region.attributes !== null &&
      typeof region.attributes === "object" &&
      "class" in region.attributes
        ? region.attributes.class
        : undefined;
    // 只读快速预览按钮不构成交易动作控件。
    return className !== "public-consignment-catalog__preview";
  }
  if (
    region.tag === "a" &&
    "attributes" in region &&
    region.attributes !== null &&
    typeof region.attributes === "object" &&
    "href" in region.attributes
  ) {
    return region.attributes.href !== detailsHref;
  }
  return (
    "nodes" in region &&
    Array.isArray(region.nodes) &&
    region.nodes.some((node) => findTransactionControl(node, detailsHref))
  );
}

test("服务返回合法空页时保留页码和空态", async () => {
  const { ConsignmentCatalog } = await loadCatalog();
  const transport = fakeFetch(({ url }) =>
    url.pathname === STATUS_PATH ? response(status(true)) : pageResponse(url, [], 1),
  );
  const page = await mountConsignment("/consignment?consignment_page=3", () =>
    createComponent(ConsignmentCatalog, {}),
  );
  try {
    await settle();
    expect(page.text()).toContain("No listings match the selected filters");
    expect(page.location.searchParams.get("consignment_page")).toBe("3");
    expect(transport.requests).toHaveLength(2);
    expect(page.find((node) => node.tag === "table")).toBeNull();
  } finally {
    page.dispose();
    transport.restore();
  }
});

test.each([
  ["invalid_query", () => failure(400, "invalid_query"), "Try widening your filters"],
  [
    "503",
    () => failure(503, "consignment_unavailable"),
    "The consignment market is temporarily unavailable",
  ],
  [
    "transport",
    () => {
      throw new Error("fake network failure");
    },
    "Network connection failed",
  ],
] as const)("目录错误 %s 安全展示且响应恢复后可继续读取", async (_, reply, message) => {
  const { ConsignmentCatalog } = await loadCatalog();
  let resolved = false;
  const transport = fakeFetch(({ url }) => {
    if (url.pathname === STATUS_PATH) return response(status(true));
    return resolved ? pageResponse(url, [summary()]) : reply();
  });
  const page = await mountConsignment("/consignment", () =>
    createComponent(ConsignmentCatalog, {}),
  );
  try {
    await settle();
    expect(page.text()).toContain(message);
    expect(page.text()).not.toContain("fake server message");
    expect(page.text()).not.toContain("fake network failure");
    expect(page.text()).not.toContain("No listings match");
    resolved = true;
    const button = page.find(
      (node) => node.tag === "button" && ["Retry", "Clear"].includes(DOMText(node)),
    );
    controlEvent(button, "onClick");
    await settle();
    expect(page.text()).toContain("Fake Oak Staff");
  } finally {
    page.dispose();
    transport.restore();
  }
});

test("可见目录重读后撤下旧列表行，退出取消可见轮询", async () => {
  const { ConsignmentCatalog } = await loadCatalog();
  let reads = 0;
  const transport = fakeFetch(({ url }) => {
    if (url.pathname === STATUS_PATH) return response(status(true));
    reads += 1;
    return pageResponse(url, reads === 1 ? [summary()] : []);
  });
  const clock = fakeClock();
  const page = await mountConsignment("/consignment", () =>
    createComponent(ConsignmentCatalog, {}),
  );
  try {
    await settle();
    expect(page.text()).toContain("Fake Oak Staff");
    await clock.advance(30_000);
    expect(page.text()).not.toContain("Fake Oak Staff");
    expect(page.text()).toContain("No listings match the selected filters");
    expect(reads).toBe(2);
    page.focus();
    await settle();
    expect(reads).toBe(3);
    expect(clock.activeIn(30_000)).toBe(1);
    page.dispose();
    expect(clock.activeIn(30_000)).toBe(0);
    await clock.advance(30_000);
    expect(reads).toBe(3);
  } finally {
    page.dispose();
    clock.restore();
    transport.restore();
  }
});

test("非法书签不读取目录，清除筛选后才发起默认查询", async () => {
  const { ConsignmentCatalog } = await loadCatalog();
  const transport = fakeFetch(({ url }) =>
    url.pathname === STATUS_PATH ? response(status(true)) : pageResponse(url, [summary()]),
  );
  const page = await mountConsignment("/consignment?mode=direct&mode=consigned&page_size=50", () =>
    createComponent(ConsignmentCatalog, {}),
  );
  try {
    await settle();
    expect(transport.requests.map(({ url }) => url.pathname)).toEqual([STATUS_PATH]);
    expect(page.text()).toContain("Try widening your filters");
    controlEvent(
      page.find((node) => node.tag === "button" && DOMText(node) === "Clear"),
      "onClick",
    );
    await settle();
    expect(transport.requests[1]?.url.search).toBe("?page=1&page_size=10");
    expect(page.location.search).toBe("?page_size=50");
    expect(page.text()).toContain("Fake Oak Staff");
  } finally {
    page.dispose();
    transport.restore();
  }
});

test("点击列表预览按钮后才按需请求详情，支持加载、重试、跳转链接与三种关闭方式", async () => {
  const { ConsignmentCatalog } = await loadCatalog();
  const availableId = "00000000-0000-4000-8000-0000000000c3";
  const availableListing = {
    ...detail(LISTING_B, true),
    summary: {
      ...summary(LISTING_B, true),
      listing_id: availableId,
      name: "Fake Obsidian Blade",
      category: "One-Handed",
      price: 100_000,
      note: "Preview note text",
      allow_offers: true,
    },
    equipment: {
      ...detail(LISTING_B, true).equipment,
      name: "Fake Obsidian Blade",
      category: "One-Handed",
    },
  };
  const pendingDetail = Promise.withResolvers<Response>();
  let attempt = 0;
  const transport = fakeFetch(({ url }) => {
    if (url.pathname === STATUS_PATH) return response(status(true));
    if (url.pathname === LISTINGS_PATH) {
      return pageResponse(url, [summary(), availableListing.summary]);
    }
    if (url.pathname === `${LISTINGS_PATH}/${availableId}`) {
      attempt += 1;
      if (attempt === 1) return pendingDetail.promise;
      if (attempt === 2) return failure(503, "consignment_unavailable");
      return response(availableListing);
    }
    return response(detail());
  });
  const page = await mountConsignment("/consignment", () =>
    createComponent(ConsignmentCatalog, {}),
  );
  try {
    await settle();
    expect(
      transport.requests.filter(({ url }) => url.pathname.startsWith(`${LISTINGS_PATH}/`)),
    ).toEqual([]);
    expect(page.find((node) => node.attributes.role === "dialog")).toBeNull();

    const previewButton = page.find(
      (node) =>
        node.tag === "button" &&
        node.attributes.class === "public-consignment-catalog__preview" &&
        String(node.attributes["aria-label"]).includes("Fake Obsidian Blade"),
    );
    expect(previewButton).not.toBeNull();
    controlEvent(previewButton, "onClick");
    await settle();

    // 抽屉开启期间先展示加载中，且只发起 1 次按需详情请求。
    const dialog = () => page.find((node) => node.attributes.role === "dialog");
    expect(dialog()?.attributes["aria-modal"]).toBe("true");
    expect(DOMText(dialog())).toContain("Loading");
    expect(
      transport.requests
        .filter(({ url }) => url.pathname.startsWith(`${LISTINGS_PATH}/`))
        .map(({ url }) => url.pathname),
    ).toEqual([`${LISTINGS_PATH}/${availableId}`]);

    // 点击遮罩关闭并中止在途请求。
    const firstSignal = transport.requests.at(-1)?.init?.signal;
    expect(firstSignal?.aborted).toBe(false);
    controlEvent(
      page.find((node) => node.attributes.class === "public-consignment-preview__scrim"),
      "onClick",
    );
    await settle();
    expect(firstSignal?.aborted).toBe(true);
    expect(dialog()).toBeNull();

    // 再次点击打开：失败时展示错误并支持重试加载出装备属性、备注、完整价格与 CTA。
    controlEvent(previewButton, "onClick");
    await settle();
    expect(DOMText(dialog())).toContain("The consignment market is temporarily unavailable");
    const retryButton = page.find(
      (node) =>
        node.tag === "button" &&
        node.attributes.class === "ui-async-state__retry" &&
        DOMText(node) === "Retry",
    );
    controlEvent(retryButton, "onClick");
    await settle();
    const loadedText = DOMText(dialog());
    expect(loadedText).toContain("Fake Obsidian Blade");
    expect(loadedText).toContain("Fake alternative name");
    expect(loadedText).toContain("-2.25(0)");
    expect(loadedText).toContain("100K (100,000)");
    expect(loadedText).toContain("Preview note text");
    expect(loadedText).toContain("Offers open");
    expect(
      page.find(
        (node) =>
          node.tag === "a" &&
          String(node.attributes.class).includes("public-consignment-preview__action") &&
          node.attributes.href === `/consignment/listings/${availableId}`,
      ),
    ).not.toBeNull();
    expect(
      page.find(
        (node) =>
          node.tag === "a" &&
          String(node.attributes.class).includes("public-consignment-preview__action--primary") &&
          node.attributes.href === `/consignment/listings/${availableId}/purchase`,
      ),
    ).not.toBeNull();

    // Esc 键关闭抽屉。
    const keyHandler = dialog()?.attributes.onKeyDown;
    expect(typeof keyHandler).toBe("function");
    if (typeof keyHandler === "function") {
      keyHandler({ key: "Escape", repeat: false, preventDefault() {}, stopPropagation() {} });
    }
    await settle();
    expect(dialog()).toBeNull();

    // 再次打开后点击关闭按钮关闭抽屉。
    controlEvent(previewButton, "onClick");
    await settle();
    expect(dialog()).not.toBeNull();
    const closeButton = page.find(
      (node) =>
        node.tag === "button" && node.attributes.class === "public-consignment-preview__close",
    );
    expect(closeButton?.attributes.autofocus).toBe(true);
    controlEvent(closeButton, "onClick");
    await settle();
    expect(dialog()).toBeNull();
  } finally {
    page.dispose();
    pendingDetail.resolve(response(availableListing));
    transport.restore();
  }
});

test("预览抽屉收到 404 时显示不存在空态且不暴露购买入口", async () => {
  const { ConsignmentCatalog } = await loadCatalog();
  const transport = fakeFetch(({ url }) => {
    if (url.pathname === STATUS_PATH) return response(status(true));
    if (url.pathname === LISTINGS_PATH) return pageResponse(url, [summary()]);
    return failure(404, "listing_not_found");
  });
  const page = await mountConsignment("/consignment", () =>
    createComponent(ConsignmentCatalog, {}),
  );
  try {
    await settle();
    controlEvent(
      page.find(
        (node) =>
          node.tag === "button" && node.attributes.class === "public-consignment-catalog__preview",
      ),
      "onClick",
    );
    await settle();
    const dialog = page.find((node) => node.attributes.role === "dialog");
    expect(DOMText(dialog)).toContain("This listing does not exist or is no longer displayed");
    expect(
      page.find((node) => node.tag === "a" && String(node.attributes.href).includes("/purchase")),
    ).toBeNull();
    expect(
      page.find(
        (node) =>
          node.tag === "a" &&
          String(node.attributes.class).includes("public-consignment-preview__action") &&
          node.attributes.href === `/consignment/listings/${LISTING_A}`,
      ),
    ).toBeNull();
  } finally {
    page.dispose();
    transport.restore();
  }
});

function collectElements(
  node: unknown,
  match: (element: {
    readonly tag: string;
    readonly attributes: Record<string, unknown>;
    readonly nodes: readonly (() => unknown)[];
  }) => boolean,
  found: Array<{
    readonly tag: string;
    readonly attributes: Record<string, unknown>;
    readonly nodes: readonly (() => unknown)[];
  }> = [],
) {
  if (typeof node === "function") {
    return collectElements(node(), match, found);
  }
  if (Array.isArray(node)) {
    for (const item of node) {
      collectElements(item, match, found);
    }
    return found;
  }
  if (node !== null && typeof node === "object" && "tag" in node && "attributes" in node) {
    const element = node as {
      readonly tag: string;
      readonly attributes: Record<string, unknown>;
      readonly nodes: readonly (() => unknown)[];
    };
    if (match(element)) {
      found.push(element);
    }
    if (Array.isArray(element.nodes)) {
      for (const child of element.nodes) {
        collectElements(child, match, found);
      }
    }
  }
  return found;
}

test("表头点击等级与标价支持排序切换，写入地址栏并更新 aria-sort", async () => {
  const { ConsignmentCatalog } = await loadCatalog();
  const transport = fakeFetch(({ url }) =>
    url.pathname === STATUS_PATH
      ? response(status(true))
      : pageResponse(url, [summary(LISTING_A), summary(LISTING_B, true)]),
  );
  const page = await mountConsignment("/consignment", () =>
    createComponent(ConsignmentCatalog, {}),
  );
  const thByText = (text: string) =>
    page.find((node) => node.tag === "th" && DOMText(node) === text);
  const sortButton = (text: string) =>
    page.find(
      (node) =>
        node.tag === "button" &&
        node.attributes.class ===
          "public-consignment-catalog__sort-btn public-consignment-catalog__sort-btn--number" &&
        DOMText(node) === text,
    );
  try {
    await settle();
    expect(thByText("Level")?.attributes["aria-sort"]).toBe("none");
    expect(thByText("Asking price (Credits)")?.attributes["aria-sort"]).toBe("none");

    controlEvent(sortButton("Level"), "onClick");
    await settle();
    expect(page.location.searchParams.get("sort")).toBe("level_desc");
    expect(transport.requests.at(-1)?.url.search).toBe("?sort=level_desc&page=1&page_size=10");
    expect(thByText("Level")?.attributes["aria-sort"]).toBe("descending");
    expect(thByText("Asking price (Credits)")?.attributes["aria-sort"]).toBe("none");

    controlEvent(sortButton("Level"), "onClick");
    await settle();
    expect(page.location.searchParams.get("sort")).toBe("level_asc");
    expect(thByText("Level")?.attributes["aria-sort"]).toBe("ascending");

    controlEvent(sortButton("Asking price (Credits)"), "onClick");
    await settle();
    expect(page.location.searchParams.get("sort")).toBe("price_asc");
    expect(thByText("Asking price (Credits)")?.attributes["aria-sort"]).toBe("ascending");
    expect(thByText("Level")?.attributes["aria-sort"]).toBe("none");

    controlEvent(sortButton("Asking price (Credits)"), "onClick");
    await settle();
    expect(page.location.searchParams.get("sort")).toBe("price_desc");
    expect(thByText("Asking price (Credits)")?.attributes["aria-sort"]).toBe("descending");
  } finally {
    page.dispose();
    transport.restore();
  }
});

test("列设置支持逐列显隐、全选与仅保留装备列，并同步 colgroup 宽度与隐藏单元格", async () => {
  const { ConsignmentCatalog } = await loadCatalog();
  const { consignmentColumnsLoad, consignmentVisibleWidths } = await import("./columns");

  // 存储缺失或写入非法值时，一律回退默认全部 9 列可见。
  const store = new Map<string, string>();
  const fakeStorage = {
    get length() {
      return store.size;
    },
    clear: () => store.clear(),
    getItem: (key: string) => store.get(key) ?? null,
    key: (index: number) => [...store.keys()][index] ?? null,
    removeItem: (key: string) => {
      store.delete(key);
    },
    setItem: (key: string, value: string) => {
      store.set(key, value);
    },
  };

  const transport = fakeFetch(({ url }) =>
    url.pathname === STATUS_PATH ? response(status(true)) : pageResponse(url, [summary()]),
  );
  const page = await mountConsignment("/consignment", () =>
    createComponent(ConsignmentCatalog, {}),
  );
  Object.defineProperty(window, "localStorage", {
    configurable: true,
    value: fakeStorage,
  });

  try {
    store.set("hv.public.consignment-columns.v1", "0");
    expect(consignmentVisibleWidths(consignmentColumnsLoad())).toEqual([
      21, 7, 6, 6, 7, 11, 14, 15, 13,
    ]);
    store.set("hv.public.consignment-columns.v1", "9999");
    expect(consignmentVisibleWidths(consignmentColumnsLoad())).toEqual([
      21, 7, 6, 6, 7, 11, 14, 15, 13,
    ]);
    store.clear();

    await settle();
    const toggle = () =>
      page.find((node) => node.attributes.id === "public-consignment-columns-toggle");
    const colgroup = () => page.find((node) => node.tag === "colgroup");
    const cols = () => collectElements(colgroup(), (node) => node.tag === "col");
    const headers = () =>
      collectElements(
        page.find((n) => n.tag === "thead"),
        (n) => n.tag === "th",
      );

    expect(cols()).toHaveLength(9);
    expect(headers().every((th) => th.attributes.hidden !== true)).toBe(true);

    controlEvent(toggle(), "onClick");
    expect(toggle()?.attributes["aria-expanded"]).toBe("true");
    expect(
      page.find((node) => node.attributes.id === "public-consignment-column-item")?.attributes
        .disabled,
    ).toBe(true);

    // 取消 World 列后，对应 th/td 同步隐藏且 colgroup 重新归一化为 8 列。
    controlEvent(
      page.find((node) => node.attributes.id === "public-consignment-column-world"),
      "onChange",
      false,
    );
    expect(
      page.find((node) => node.tag === "th" && DOMText(node) === "World")?.attributes.hidden,
    ).toBe(true);
    expect(
      page.find((node) => node.tag === "td" && node.attributes["data-label"] === "World")
        ?.attributes.hidden,
    ).toBe(true);
    expect(cols()).toHaveLength(8);
    expect(store.get("hv.public.consignment-columns.v1")).toBe("503");

    // 取消全选时至少保留 Item 一列，其余 8 列隐藏，宽度归一化为 100%。
    controlEvent(
      page.find((node) => node.attributes.id === "public-consignment-column-all"),
      "onChange",
      false,
    );
    expect(
      page.find((node) => node.tag === "th" && DOMText(node) === "Item")?.attributes.hidden,
    ).toBe(false);
    expect(headers().filter((th) => th.attributes.hidden !== true)).toHaveLength(1);
    expect(cols()).toHaveLength(1);
    expect(consignmentVisibleWidths(consignmentColumnsLoad())).toEqual([100]);

    // 重新勾选全选恢复全部 9 列并点击遮罩关闭面板。
    controlEvent(
      page.find((node) => node.attributes.id === "public-consignment-column-all"),
      "onChange",
      true,
    );
    expect(headers().filter((th) => th.attributes.hidden !== true)).toHaveLength(9);
    controlEvent(
      page.find((node) => node.attributes.class === "public-consignment-columns__backdrop"),
      "onClick",
    );
    expect(toggle()?.attributes["aria-expanded"]).toBe("false");
  } finally {
    page.dispose();
    transport.restore();
  }
});

test("预览抽屉支持本页上下件切换与方向键导航，同步高亮行、不重复 h2 且可点击行空白预览", async () => {
  const { ConsignmentCatalog } = await loadCatalog();
  const availableId = "00000000-0000-4000-8000-0000000000c3";
  const availableListing = {
    ...detail(LISTING_B, true),
    summary: {
      ...summary(LISTING_B, true),
      listing_id: availableId,
      name: "Fake Obsidian Blade",
      category: "One-Handed",
      price: 100_000,
      note: "Preview note text",
      allow_offers: true,
    },
    equipment: {
      ...detail(LISTING_B, true).equipment,
      name: "Fake Obsidian Blade",
      category: "One-Handed",
    },
  };
  const transport = fakeFetch(({ url }) => {
    if (url.pathname === STATUS_PATH) return response(status(true));
    if (url.pathname === LISTINGS_PATH) {
      return pageResponse(url, [summary(LISTING_A), availableListing.summary]);
    }
    if (url.pathname === `${LISTINGS_PATH}/${availableId}`) {
      return response(availableListing);
    }
    return response(detail(LISTING_A));
  });
  const page = await mountConsignment("/consignment", () =>
    createComponent(ConsignmentCatalog, {}),
  );
  try {
    await settle();
    const rowA = () =>
      page.find((node) => node.tag === "tr" && DOMText(node).includes("Fake Oak Staff"));
    const rowB = () =>
      page.find((node) => node.tag === "tr" && DOMText(node).includes("Fake Obsidian Blade"));

    // 缩写价格带完整千分位 title，普通价格不设冗余 title；挂单模式渲染语义胶囊。
    const shortPrice = page.find(
      (node) =>
        node.tag === "span" &&
        node.attributes.class === "public-consignment-catalog__price-value" &&
        DOMText(node) === "100K",
    );
    const exactPrice = page.find(
      (node) =>
        node.tag === "span" &&
        node.attributes.class === "public-consignment-catalog__price-value" &&
        DOMText(node) === "1,234c",
    );
    expect(shortPrice?.attributes.title).toBe("100,000");
    expect(exactPrice?.attributes.title).toBeUndefined();
    expect(
      page.find(
        (node) =>
          node.tag === "span" &&
          String(node.attributes.class).includes("public-consignment-mode-pill--consigned"),
      ),
    ).not.toBeNull();
    expect(
      page.find(
        (node) =>
          node.tag === "span" &&
          String(node.attributes.class).includes("public-consignment-mode-pill--direct"),
      ),
    ).not.toBeNull();

    // 点击行内链接不触发行预览，点击行空白区域打开预览抽屉。
    const rowAClick = rowA()?.attributes.onClick as ((event: unknown) => void) | undefined;
    expect(typeof rowAClick).toBe("function");
    rowAClick?.({ target: { closest: () => ({}) } });
    await settle();
    expect(page.find((node) => node.attributes.role === "dialog")).toBeNull();

    rowAClick?.({ target: { closest: () => null } });
    await settle();

    const dialog = () => page.find((node) => node.attributes.role === "dialog");
    expect(dialog()).not.toBeNull();
    expect(String(rowA()?.attributes.class)).toContain("public-consignment-catalog__row--active");
    expect(String(rowB()?.attributes.class)).not.toContain(
      "public-consignment-catalog__row--active",
    );
    expect(
      page.find(
        (node) =>
          node.tag === "button" &&
          node.attributes.class === "public-consignment-catalog__preview" &&
          String(node.attributes["aria-label"]).includes("Fake Oak Staff"),
      )?.attributes["aria-pressed"],
    ).toBe("true");

    // 抽屉只渲染 1 个 h2 标题（顶栏标题），EquipmentPanel 不再重复 h2，同时保留副标题与分类徽标。
    expect(collectElements(dialog(), (node) => node.tag === "h2")).toHaveLength(1);
    expect(DOMText(dialog())).toContain("1 / 2");
    expect(DOMText(dialog())).toContain("Fake alternative name");
    expect(DOMText(dialog())).toContain("Staffs");

    const prevBtn = () =>
      page.find(
        (node) =>
          node.tag === "button" &&
          node.attributes.class === "public-consignment-preview__step" &&
          DOMText(node) === "Previous item",
      );
    const nextBtn = () =>
      page.find(
        (node) =>
          node.tag === "button" &&
          node.attributes.class === "public-consignment-preview__step" &&
          DOMText(node) === "Next item",
      );
    expect(prevBtn()?.attributes.disabled).toBe(true);
    expect(nextBtn()?.attributes.disabled).toBe(false);

    // 非可购挂单在底栏突出显示详情主按钮。
    const detailActionA = collectElements(
      dialog(),
      (node) =>
        node.tag === "a" &&
        String(node.attributes.class).includes("public-consignment-preview__action") &&
        node.attributes.href === `/consignment/listings/${LISTING_A}`,
    )[0];
    expect(String(detailActionA?.attributes.class)).toContain(
      "public-consignment-preview__action--primary",
    );

    // 点击“下一件”切换到第 2 条，高亮行同步移动，可购时“立即购买”为主按钮。
    controlEvent(nextBtn(), "onClick");
    await settle();
    expect(DOMText(dialog())).toContain("2 / 2");
    expect(DOMText(dialog())).toContain("Fake Obsidian Blade");
    expect(collectElements(dialog(), (node) => node.tag === "h2")).toHaveLength(1);
    expect(String(rowA()?.attributes.class)).not.toContain(
      "public-consignment-catalog__row--active",
    );
    expect(String(rowB()?.attributes.class)).toContain("public-consignment-catalog__row--active");
    expect(prevBtn()?.attributes.disabled).toBe(false);
    expect(nextBtn()?.attributes.disabled).toBe(true);

    const detailActionB = collectElements(
      dialog(),
      (node) =>
        node.tag === "a" &&
        String(node.attributes.class).includes("public-consignment-preview__action") &&
        node.attributes.href === `/consignment/listings/${availableId}`,
    )[0];
    expect(String(detailActionB?.attributes.class)).not.toContain(
      "public-consignment-preview__action--primary",
    );

    // 方向键 ArrowLeft / ArrowRight 可在抽屉内切换上下件。
    const keyHandler = dialog()?.attributes.onKeyDown as ((event: unknown) => void) | undefined;
    keyHandler?.({
      key: "ArrowLeft",
      altKey: false,
      ctrlKey: false,
      metaKey: false,
      shiftKey: false,
      repeat: false,
      preventDefault() {},
    });
    await settle();
    expect(DOMText(dialog())).toContain("1 / 2");
    expect(String(rowA()?.attributes.class)).toContain("public-consignment-catalog__row--active");

    keyHandler?.({
      key: "ArrowRight",
      altKey: false,
      ctrlKey: false,
      metaKey: false,
      shiftKey: false,
      repeat: false,
      preventDefault() {},
    });
    await settle();
    expect(DOMText(dialog())).toContain("2 / 2");
    expect(String(rowB()?.attributes.class)).toContain("public-consignment-catalog__row--active");
  } finally {
    page.dispose();
    transport.restore();
  }
});

test("筛选结果展示挂单总数，空态激活筛选时支持一键重置全部条件与世界", async () => {
  const { ConsignmentCatalog } = await loadCatalog();
  const transport = fakeFetch(({ url }) => {
    if (url.pathname === STATUS_PATH) return response(status(true));
    const filtered = url.searchParams.has("world") || url.searchParams.has("mode");
    return pageResponse(url, filtered ? [] : [summary()], filtered ? 0 : 1);
  });
  const page = await mountConsignment("/consignment?world=isekai&mode=direct&state=available", () =>
    createComponent(ConsignmentCatalog, {}),
  );
  try {
    await settle();
    expect(page.text()).toContain("0 listings");
    expect(page.text()).toContain("No listings match the selected filters");

    const resetInEmpty = page.find(
      (node) =>
        node.tag === "button" && node.attributes.class === "public-consignment-empty__reset",
    );
    expect(resetInEmpty).not.toBeNull();
    expect(DOMText(resetInEmpty)).toBe("Reset filters");

    controlEvent(resetInEmpty, "onClick");
    await settle();
    expect(page.location.search).toBe("");
    expect(transport.requests.at(-1)?.url.search).toBe("?page=1&page_size=10");
    expect(page.text()).toContain("1 listings");
    expect(page.text()).toContain("Fake Oak Staff");
  } finally {
    page.dispose();
    transport.restore();
  }
});

test.each([
  ["空列表", [], 0],
  ["单页列表", [summary()], 1],
  ["多页列表", [summary()], 60],
] as const)(
  "公开寄售目录在%s下保持页面级分页条直挂在目录节内且不被隐藏或外层 div 包裹",
  async (_, items, total) => {
    const { ConsignmentCatalog } = await loadCatalog();
    const transport = fakeFetch(({ url }) =>
      url.pathname === STATUS_PATH ? response(status(true)) : pageResponse(url, [...items], total),
    );
    const page = await mountConsignment("/consignment", () =>
      createComponent(ConsignmentCatalog, {}),
    );
    try {
      await settle();
      const pager = page.find(
        (node) =>
          node.tag === "nav" &&
          node.attributes.class === "ui-pager ui-pager--numbered ui-pager--page",
      );
      expect(pager).not.toBeNull();
      expect(pager?.attributes.hidden).not.toBe(true);
      expect(
        page.find(
          (node) =>
            node.tag === "div" &&
            findElement(
              node,
              (child) =>
                child.tag === "nav" &&
                child.attributes.class === "ui-pager ui-pager--numbered ui-pager--page",
            ) !== null,
        ),
      ).toBeNull();
    } finally {
      page.dispose();
      transport.restore();
    }
  },
);

test("公开寄售目录默认每页 10 条，切换页长缓存到本地且支持重进恢复、URL 覆盖、损坏回退与后退保留", async () => {
  const { ConsignmentCatalog } = await loadCatalog();
  const storage = new Map<string, string>();
  const transport = fakeFetch(({ url }) =>
    url.pathname === STATUS_PATH ? response(status(true)) : pageResponse(url, [summary()], 120),
  );
  const first = await mountConsignment(
    "/consignment",
    () => createComponent(ConsignmentCatalog, {}),
    false,
    storage,
  );
  try {
    await settle();
    expect(transport.requests.at(-1)?.url.search).toBe("?page=1&page_size=10");
    expect(storage.size).toBe(0);

    controlEvent(
      first.find((node) => node.attributes.name === "page_size"),
      "onChange",
      "50",
    );
    await settle();
    expect(transport.requests.at(-1)?.url.search).toBe("?page=1&page_size=50");
    expect(storage.get("hv.public.consignment-page-size")).toBe("50");
    expect(storage.has("hv.public.page-size")).toBe(false);

    first.back();
    await settle();
    expect(transport.requests.at(-1)?.url.search).toBe("?page=1&page_size=10");
  } finally {
    first.dispose();
  }

  const reloaded = await mountConsignment(
    "/consignment",
    () => createComponent(ConsignmentCatalog, {}),
    false,
    storage,
  );
  try {
    await settle();
    expect(transport.requests.at(-1)?.url.search).toBe("?page=1&page_size=50");
  } finally {
    reloaded.dispose();
  }

  const explicitUrl = await mountConsignment(
    "/consignment?consignment_page_size=20",
    () => createComponent(ConsignmentCatalog, {}),
    false,
    storage,
  );
  try {
    await settle();
    expect(transport.requests.at(-1)?.url.search).toBe("?page=1&page_size=20");
    expect(storage.get("hv.public.consignment-page-size")).toBe("50");
  } finally {
    explicitUrl.dispose();
  }

  storage.set("hv.public.consignment-page-size", "201");
  const corrupt = await mountConsignment(
    "/consignment",
    () => createComponent(ConsignmentCatalog, {}),
    false,
    storage,
  );
  try {
    await settle();
    expect(transport.requests.at(-1)?.url.search).toBe("?page=1&page_size=10");
  } finally {
    corrupt.dispose();
    transport.restore();
  }
});
