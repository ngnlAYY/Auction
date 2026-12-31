// 购买确认页与订单详情页：金额口径、结果未知只原样重放、金额按角色显示、非本人 404。

import { expect, test } from "bun:test";
import { createCell } from "@auction/web-shared/reactive/cell";
import { okResponse } from "@auction/web-shared/testing/envelope-fixture";
import { createComponent, type Element } from "solid-js";

import type { TestElement } from "../catalog/command-scope-fixture";
import { ALICE } from "../shell/session-fixture";
import {
  buyerOrder,
  COMMAND_A,
  CONTRACT_A,
  detail,
  LISTINGS_PATH,
  ORDERS_PATH,
  sellerOrder,
} from "./order-fixture";
import { mountPublicPage } from "./page-mount-fixture";
import { loadPages } from "./pages-fixture";
import {
  controlEvent,
  failure,
  fakeFetch,
  LISTING_A,
  LISTING_B,
  response,
  STATUS_PATH,
  settle,
  status,
} from "./read-fixture";

const PURCHASE = `${LISTINGS_PATH}/${LISTING_A}/purchase`;
const RECEIPTS = "/api/v2/me/consignment/commands/";
interface Harness {
  readonly text: () => string;
  readonly button: (text: string) => TestElement | null;
  readonly find: (match: (node: TestElement) => boolean) => TestElement | null;
  readonly storage: Map<string, string>;
  readonly location: { pathname: string };
  dispose(): void;
}

type Pages = Awaited<ReturnType<typeof loadPages>>;

async function mount(
  path: string,
  page: (pages: Pages) => Element,
  storage = new Map<string, string>(),
  confirmation?: () => { readonly revision: string | null } | null,
): Promise<Harness> {
  const pages = await loadPages();
  const mounted = await mountPublicPage({
    url: path,
    user: ALICE,
    localStorage: storage,
    sessionStorage: storage,
    window: { isSecureContext: true },
    ...(confirmation === undefined ? {} : { confirmation }),
    render: () => page(pages),
  });
  return { ...mounted, storage };
}

function purchasePage(
  storage?: Map<string, string>,
  confirmation?: () => { readonly revision: string | null } | null,
) {
  return mount(
    `/consignment/listings/${LISTING_A}/purchase`,
    ({ PurchaseConfirm }) =>
      createComponent(PurchaseConfirm, { params: { listing_id: LISTING_A }, query: {} }),
    storage,
    confirmation,
  );
}

function orderPage(contractId = CONTRACT_A) {
  return mount(`/consignment/orders/${contractId}`, ({ OrderDetail }) =>
    createComponent(OrderDetail, { params: { contract_id: contractId }, query: {} }),
  );
}

function receipt(commandId: string, price: number, world: "main" | "isekai") {
  return okResponse(
    {
      schema_version: 2,
      operation: "purchase",
      disposition: "purchased",
      command_id: commandId,
      listing_id: LISTING_A,
      listing_version: 6,
      state: "sale_pending",
      contract_id: CONTRACT_A,
      contract_version: 1,
      equipment_id: "00000000-0000-4000-8000-000000000502",
      world,
      price,
      order_state: "awaiting_payment",
    },
    { status: 201, code: "created" },
  );
}

function body(request: { readonly init: RequestInit | undefined }): Record<string, unknown> {
  const text = request.init?.body;
  if (typeof text !== "string") throw new Error("缺少写入正文");
  return JSON.parse(text);
}

const purchasableStatus = () => response(status(true));

test.each([
  ["main", "COD you pay in game (Credits)101", false],
  ["isekai", "COD you pay in game (Credits)102", true],
] as const)("确认页显示标价 P；%s 的 COD 口径与载体本金", async (world, cod, carrier) => {
  const listing = detail(LISTING_A, true);
  const shown = { ...listing, summary: { ...listing.summary, world_id: world, price: 101 } };
  fakeFetch(({ url }) => (url.pathname === STATUS_PATH ? purchasableStatus() : response(shown)));
  const page = await purchasePage();
  await settle();
  expect(page.text()).toContain("Asking price (Credits)101");
  expect(page.text()).toContain(cod);
  expect(page.text().includes("Carrier Credits included1")).toBe(carrier);
  // 载体寄到主世界，装备在异世界交付。
  expect(page.text().includes("your mailbox in the Main world")).toBe(carrier);
  expect(page.text().includes("mailed to you in Isekai")).toBe(carrier);
  expect(page.button("Buy now")?.attributes.disabled).toBe(false);
});

test.each([
  ["503 outcome_unknown", () => failure(503, "outcome_unknown")],
  ["504", () => failure(504, "timeout")],
  [
    "断线",
    () => {
      throw new TypeError("测试断线");
    },
  ],
] as const)("购买遇 %s 只能原样重放同一命令，不另起新命令", async (_name, firstReply) => {
  let writes = 0;
  const bodies: string[] = [];
  fakeFetch((request) => {
    const { pathname } = request.url;
    if (pathname === STATUS_PATH) return purchasableStatus();
    // 回执查询 404 只代表当次未见，才放行原样重放。
    if (pathname.startsWith(RECEIPTS)) return failure(404, "command_not_found");
    if (pathname === PURCHASE) {
      writes += 1;
      bodies.push(String(request.init?.body));
      if (writes === 1) return firstReply();
      return receipt(String(body(request).command_id), 1234, "main");
    }
    return response(detail(LISTING_A, true));
  });
  const page = await purchasePage();
  await settle();
  controlEvent(page.button("Buy now"), "onClick");
  await settle();
  expect(writes).toBe(1);
  expect(page.text()).toContain("The result of your purchase is unknown");
  // 未决期间不能发起新购买：按钮禁用，点击不产生第二条命令。
  expect(page.button("Buy now")?.attributes.disabled).toBe(true);
  controlEvent(page.button("Buy now"), "onClick");
  await settle();
  expect(writes).toBe(1);
  controlEvent(page.button("Retry the same purchase"), "onClick");
  await settle();
  expect(writes).toBe(2);
  expect(bodies[1]).toBe(bodies[0]);
  expect(page.location.pathname).toBe(`/consignment/orders/${CONTRACT_A}`);
  expect([...page.storage.values()]).toEqual(["null"]);
});

for (const verified of [false, true]) {
  test(`购买确认的卖家一栏${verified ? "不标" : "标注"}卖家自填、未验证`, async () => {
    const listing = detail(LISTING_A, true);
    fakeFetch(({ url }) =>
      url.pathname === STATUS_PATH
        ? purchasableStatus()
        : response({ ...listing, summary: { ...listing.summary, seller_verified: verified } }),
    );
    const page = await purchasePage();
    await settle();
    expect(page.text()).toContain("Buy now");
    expect(page.text().includes("Self-reported by the seller, not verified")).toBe(!verified);
  });
}

test("确定拒绝 price_changed 结案并允许重新确认，旧命令不再重放", async () => {
  let writes = 0;
  const commands: unknown[] = [];
  fakeFetch((request) => {
    const { pathname } = request.url;
    if (pathname === STATUS_PATH) return purchasableStatus();
    if (pathname === PURCHASE) {
      writes += 1;
      commands.push(body(request).command_id);
      return failure(409, "price_changed");
    }
    return response(detail(LISTING_A, true));
  });
  const page = await purchasePage();
  await settle();
  controlEvent(page.button("Buy now"), "onClick");
  await settle();
  expect(page.text()).toContain("The asking price changed");
  expect([...page.storage.values()]).toEqual(["null"]);
  expect(page.button("Retry the same purchase")).toBeNull();
  controlEvent(page.button("Buy now"), "onClick");
  await settle();
  expect(writes).toBe(2);
  expect(commands[1]).not.toBe(commands[0]);
});

test("会话里留有未决购买时刷新页面只给原样重放，不开新购买", async () => {
  const record = {
    command_id: COMMAND_A,
    expected_user_id: ALICE.user_id,
    listing_id: LISTING_A,
    expected_version: 5,
    expected_price: 101,
  };
  const storage = new Map([
    [`hv.consignment.purchase.pending.${ALICE.user_id}`, JSON.stringify(record)],
  ]);
  const bodies: string[] = [];
  fakeFetch((request) => {
    const { pathname } = request.url;
    if (pathname === STATUS_PATH) return purchasableStatus();
    if (pathname.startsWith(RECEIPTS)) return failure(404, "command_not_found");
    if (pathname === PURCHASE) {
      bodies.push(String(request.init?.body));
      return receipt(COMMAND_A, 101, "main");
    }
    return response(detail(LISTING_A, true));
  });
  const page = await purchasePage(storage);
  await settle();
  expect(page.button("Buy now")?.attributes.disabled).toBe(true);
  controlEvent(page.button("Retry the same purchase"), "onClick");
  await settle();
  expect(JSON.parse(bodies[0] ?? "{}")).toEqual({
    command_id: COMMAND_A,
    expected_version: 5,
    expected_price: 101,
  });
});

test("本人订单页按角色显示金额：买方只见 P 与 COD，卖方另见 F 与 S", async () => {
  for (const [order, seesSplit] of [
    [buyerOrder("isekai"), false],
    [sellerOrder("main"), true],
  ] as const) {
    const transport = fakeFetch(() => response(order));
    const page = await orderPage();
    await settle();
    expect(page.text()).toContain("Asking price (Credits)101");
    expect(page.text().includes("Fee (Credits)5")).toBe(seesSplit);
    expect(page.text().includes("Seller proceeds (Credits)96")).toBe(seesSplit);
    // 买方在 isekai 的 COD 是 P + 1；卖方不付款，不显示 COD。
    expect(page.text().includes("COD you pay in game (Credits)102")).toBe(!seesSplit);
    page.dispose();
    transport.restore();
  }
});

test("非本人订单（404 listing_not_found）只显示未找到，不显示任何订单内容", async () => {
  fakeFetch((request) =>
    request.url.pathname === `${ORDERS_PATH}/${CONTRACT_A}`
      ? failure(404, "listing_not_found")
      : response(buyerOrder()),
  );
  const page = await orderPage();
  await settle();
  expect(page.text()).toContain("This order does not exist.");
  expect(page.text().includes("Asking price")).toBe(false);
});

test("地址中的订单 ID 不是规范 UUID 时按未找到处理，不发起订单读取", async () => {
  const transport = fakeFetch(() => response(buyerOrder()));
  const page = await orderPage("not-an-order");
  await settle();
  expect(page.text()).toContain("This order does not exist.");
  expect(page.button("Retry")).toBeNull();
  expect(transport.requests.filter(({ url }) => url.pathname.startsWith(ORDERS_PATH))).toEqual([]);
});

test("挂单不可购买时只说明原因，不渲染置灰的购买按钮，页面有标题与返回链接", async () => {
  const listing = detail(LISTING_A, false);
  fakeFetch(({ url }) => (url.pathname === STATUS_PATH ? purchasableStatus() : response(listing)));
  const page = await purchasePage();
  await settle();
  expect(page.text()).toContain("This listing cannot be purchased right now.");
  expect(page.button("Buy now")).toBeNull();
  // 页面有标题与返回挂单详情的链接。
  expect(page.text()).toContain("Confirm purchase");
  expect(page.text()).toContain("Listing details");
});

function pendingStorage(listingId: string) {
  const record = {
    command_id: COMMAND_A,
    expected_user_id: ALICE.user_id,
    listing_id: listingId,
    expected_version: 5,
    expected_price: 101,
  };
  return new Map([[`hv.consignment.purchase.pending.${ALICE.user_id}`, JSON.stringify(record)]]);
}

test("另一挂单的未决购买给出它的详情页链接，而不是购买页", async () => {
  fakeFetch(({ url }) => {
    if (url.pathname === STATUS_PATH) return purchasableStatus();
    if (url.pathname.startsWith(RECEIPTS)) return failure(404, "command_not_found");
    return response(detail(LISTING_A, true));
  });
  const page = await purchasePage(pendingStorage(LISTING_B));
  await settle();
  expect(
    page.find(
      (node) => node.tag === "a" && node.attributes.href === `/consignment/listings/${LISTING_B}`,
    ),
  ).not.toBeNull();
});

test("重放前的回执查询返回时已失去授权，不发送购买写入", async () => {
  const confirmation = createCell<{ readonly revision: string | null } | null>({ revision: null });
  const lookup = Promise.withResolvers<Response>();
  let lookups = 0;
  let writes = 0;
  fakeFetch(({ url }) => {
    if (url.pathname === STATUS_PATH) return purchasableStatus();
    if (url.pathname.startsWith(RECEIPTS)) {
      lookups += 1;
      return lookups === 1 ? failure(404, "command_not_found") : lookup.promise;
    }
    if (url.pathname === PURCHASE) {
      writes += 1;
      return receipt(COMMAND_A, 101, "main");
    }
    return response(detail(LISTING_A, true));
  });
  const page = await purchasePage(pendingStorage(LISTING_A), () => confirmation());
  await settle();
  controlEvent(page.button("Retry the same purchase"), "onClick");
  await settle();
  expect(lookups).toBe(2);
  confirmation.set(null);
  lookup.resolve(failure(404, "command_not_found"));
  await settle();
  expect(writes).toBe(0);
});
