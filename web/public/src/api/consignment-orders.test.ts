// 用 Rust 契约的共享夹具核对购买、订单读取的请求目标、回执绑定与拒绝分类。

import { expect, test } from "bun:test";
import { readFileSync } from "node:fs";

import { ALICE } from "../surface/consignment/private-fixture.test";
import {
  fakeFetch,
  throwingHeaders,
  withStringifyFailure,
} from "../surface/consignment/read-fixture.test";
import { COMMAND_NOT_SENT } from "./commands";
import {
  type ConsignmentCatalogQuery,
  consignmentCatalogParams,
  levelAccepts,
} from "./consignment-catalog";
import {
  fetchConsignmentCatalogV2,
  fetchOwnedOrder,
  fetchOwnedOrders,
  type OwnedOrderQuery,
  purchaseBusinessRejected,
  purchaseConsignmentListing,
  purchaseWriteRejected,
} from "./consignment-orders";
import { registerPublicSessionCheckTrigger } from "./session";

const FIXTURES = new URL(
  "../../../../crates/auction-contracts/tests/fixtures/public/",
  import.meta.url,
);
const SIGNAL = () => new AbortController().signal;
const QUERY: OwnedOrderQuery = { role: null, world: null, state: null, page: 1, pageSize: 20 };
const PURCHASE = "/api/v2/consignment/listings/00000000-0000-4000-8000-000000000101/purchase";
const LISTING = "00000000-0000-4000-8000-000000000101";

function fixture(name: string): string {
  return readFileSync(new URL(name, FIXTURES), "utf8");
}

function json(body: string, status = 200): Response {
  return new Response(body, { status, headers: { "content-type": "application/json" } });
}

/** 共享夹具的信封码是通用的 ok；处理器真实返回 201 created，此处按真实线协议改写。 */
function createdReceipt(): string {
  const wire = JSON.parse(fixture("consignment-purchase-receipt-v2.json"));
  return JSON.stringify({ ...wire, code: "created" });
}

function request(): { command_id: string; expected_version: number; expected_price: number } {
  return JSON.parse(fixture("consignment-purchase-request-v2.json"));
}

test("购买回执与原请求逐字相符才算成功，请求体即冻结的三个字段", async () => {
  const command = request();
  const transport = fakeFetch(() => json(createdReceipt(), 201));
  try {
    const result = await purchaseConsignmentListing(ALICE.user_id, LISTING, command, SIGNAL());
    expect(result.ok).toBe(true);
    expect(transport.requests[0]?.url.pathname).toBe(PURCHASE);
    expect(JSON.parse(String(transport.requests[0]?.init?.body))).toEqual(command);
  } finally {
    transport.restore();
  }
});

test("回执答非所问（价格不同或版本未前进）按结果未知，保留原命令重放", async () => {
  const command = request();
  const transport = fakeFetch(() => json(createdReceipt(), 201));
  try {
    const priced = await purchaseConsignmentListing(
      ALICE.user_id,
      LISTING,
      { ...command, expected_price: command.expected_price + 1 },
      SIGNAL(),
    );
    const stale = await purchaseConsignmentListing(
      ALICE.user_id,
      LISTING,
      { ...command, expected_version: 6 },
      SIGNAL(),
    );
    for (const result of [priced, stale]) {
      expect(result).toEqual({ ok: false, error: { status: 201, code: "invalid_response" } });
      if (!result.ok) expect(purchaseWriteRejected(result.error)).toBe(false);
    }
  } finally {
    transport.restore();
  }
});

test("下单在置位前抛异常判未发送，fetch 之后抛异常判结果未知，都不越过判定拒绝调用方", async () => {
  const unsent = fakeFetch(() => json(createdReceipt(), 201));
  try {
    const result = await withStringifyFailure(() =>
      purchaseConsignmentListing(ALICE.user_id, LISTING, request(), SIGNAL()),
    );
    expect(result).toEqual({ ok: false, error: COMMAND_NOT_SENT });
    expect(unsent.requests).toHaveLength(0);
    if (!result.ok) expect(purchaseWriteRejected(result.error)).toBe(true);
  } finally {
    unsent.restore();
  }
  const sent = fakeFetch(() => throwingHeaders(json(createdReceipt(), 201)));
  try {
    const result = await purchaseConsignmentListing(ALICE.user_id, LISTING, request(), SIGNAL());
    expect(result).toEqual({ ok: false, error: { status: 0, code: "invalid_response" } });
    expect(sent.requests).toHaveLength(1);
    if (!result.ok) expect(purchaseWriteRejected(result.error)).toBe(false);
  } finally {
    sent.restore();
  }
});

test("只有契约配对的确定拒绝可结案；outcome_unknown、504、断线与解码失败都不可", () => {
  const decided = [
    { status: 409, code: "stale_version" },
    { status: 409, code: "price_changed" },
    { status: 403, code: "self_purchase" },
    { status: 503, code: "funding_unavailable" },
  ];
  // 处理器在调用用例前的 400 拒绝（价格、请求、路径）没有写账本，可结案。
  for (const code of ["invalid_price", "invalid_listing_request", "invalid_listing_id"]) {
    expect(purchaseWriteRejected({ status: 400, code })).toBe(true);
  }
  const undecided = [
    { status: 503, code: "outcome_unknown" },
    { status: 504, code: "timeout" },
    { status: 0, code: "network_error" },
    { status: 201, code: "invalid_response" },
    { status: 500, code: "unknown_error" },
    // 码与状态不配对不能证明首次写入已被拒绝。
    { status: 503, code: "stale_version" },
  ];
  for (const error of decided) expect(purchaseBusinessRejected(error)).toBe(true);
  for (const error of undecided) expect(purchaseWriteRejected(error)).toBe(false);
});

test("本人订单列表与详情解码；筛选或合同身份与请求不符判响应无效", async () => {
  const body = fixture("consignment-orders-v2.json");
  const transport = fakeFetch(() => json(body));
  try {
    const page = await fetchOwnedOrders(ALICE.user_id, QUERY, SIGNAL());
    expect(page.ok).toBe(true);
    // 夹具含买卖两种角色；只请求 buyer 时回显 seller 订单必须被拒绝。
    const filtered = await fetchOwnedOrders(ALICE.user_id, { ...QUERY, role: "buyer" }, SIGNAL());
    expect(filtered).toEqual({ ok: false, error: { status: 200, code: "invalid_response" } });
  } finally {
    transport.restore();
  }
  const single = fakeFetch(() => json(fixture("consignment-order-v2-buyer.json")));
  try {
    const other = await fetchOwnedOrder(
      ALICE.user_id,
      "00000000-0000-4000-8000-0000000000ee",
      SIGNAL(),
    );
    expect(other).toEqual({ ok: false, error: { status: 200, code: "invalid_response" } });
  } finally {
    single.restore();
  }
});

test("非本人订单的 404 listing_not_found 原样传出，不当作空订单", async () => {
  const transport = fakeFetch(() =>
    json(
      JSON.stringify({ code: "listing_not_found", message: "", data: null, request_id: null }),
      404,
    ),
  );
  try {
    const result = await fetchOwnedOrder(
      ALICE.user_id,
      "00000000-0000-4000-8000-000000000501",
      SIGNAL(),
    );
    expect(result).toEqual({ ok: false, error: { status: 404, code: "listing_not_found" } });
  } finally {
    transport.restore();
  }
});

test.each([
  [
    "成功外壳多出 request_id",
    () =>
      json(
        JSON.stringify({
          ...JSON.parse(fixture("consignment-order-v2-buyer.json")),
          request_id: null,
        }),
      ),
    200,
  ],
  [
    "错误外壳缺少 request_id",
    () => json(JSON.stringify({ code: "listing_not_found", message: "", data: null }), 404),
    404,
  ],
] as const)(
  "本人订单读取与写入同样要求外壳顶层键精确：%s 判响应无效",
  async (_label, reply, status) => {
    const transport = fakeFetch(reply);
    try {
      const result = await fetchOwnedOrder(
        ALICE.user_id,
        "00000000-0000-4000-8000-000000000501",
        SIGNAL(),
      );
      expect(result).toEqual({ ok: false, error: { status, code: "invalid_response" } });
    } finally {
      transport.restore();
    }
  },
);

test("下单收到 401 响应头后在读正文期间中止，仍补发延迟的 401 会话观测", async () => {
  const observed: string[] = [];
  const stop = registerPublicSessionCheckTrigger((reason) => {
    observed.push(reason);
  });
  const controller = new AbortController();
  const transport = fakeFetch(
    () =>
      new Response(
        new ReadableStream({
          start(stream) {
            stream.enqueue(new Uint8Array([1]));
          },
          pull(stream) {
            controller.abort();
            stream.error(new Error("aborted"));
          },
        }),
        { status: 401, headers: { "content-type": "application/json" } },
      ),
  );
  try {
    const result = await purchaseConsignmentListing(
      ALICE.user_id,
      LISTING,
      request(),
      controller.signal,
      () => {},
    );
    expect(result).toEqual({ ok: false, error: { status: 0, code: "network_error" } });
    expect(observed).toEqual(["authentication_failed"]);
  } finally {
    stop();
    transport.restore();
  }
});

const DEFAULT_CATALOG_QUERY: ConsignmentCatalogQuery = {
  world: null,
  mode: null,
  state: null,
  allowOffers: false,
  maxLevel: null,
  includeUnleveled: true,
  sort: "updated_desc",
  category: "",
  q: "",
  page: 1,
  pageSize: 20,
};

test("公开目录查询参数严格省略默认值并仅编码非默认筛选与排序", () => {
  expect(consignmentCatalogParams(DEFAULT_CATALOG_QUERY).toString()).toBe("page=1&page_size=20");
  expect(
    consignmentCatalogParams({
      ...DEFAULT_CATALOG_QUERY,
      world: "isekai",
      mode: "consigned",
      state: "available",
      allowOffers: true,
      maxLevel: 500,
      includeUnleveled: false,
      sort: "price_asc",
      category: "one,sta",
      q: "Oak",
      page: 2,
      pageSize: 50,
    }).toString(),
  ).toBe(
    "world=isekai&mode=consigned&state=available&allow_offers=true&max_level=500&include_unleveled=false&sort=price_asc&category=One-Handed%2CStaff&q=Oak&page=2&page_size=50",
  );
});

test("levelAccepts 按等级上限与无等级开关匹配装备等级并拒绝魂绑", () => {
  expect(levelAccepts(DEFAULT_CATALOG_QUERY, { kind: "assigned", value: 42 })).toBe(true);
  expect(levelAccepts(DEFAULT_CATALOG_QUERY, { kind: "unassigned" })).toBe(true);
  expect(levelAccepts(DEFAULT_CATALOG_QUERY, { kind: "soulbound" })).toBe(false);

  const capped: ConsignmentCatalogQuery = {
    ...DEFAULT_CATALOG_QUERY,
    maxLevel: 100,
    includeUnleveled: false,
  };
  expect(levelAccepts(capped, { kind: "assigned", value: 100 })).toBe(true);
  expect(levelAccepts(capped, { kind: "assigned", value: 101 })).toBe(false);
  expect(levelAccepts(capped, { kind: "unassigned" })).toBe(false);
});

test("fetchConsignmentCatalogV2 校验响应的 state、allow_offers 与 level 约束", async () => {
  const basePage = JSON.parse(fixture("consignment-listings-v2.json"));
  const baseItem = basePage.data.items[0];
  const makePage = (overrides: Record<string, unknown>) =>
    JSON.stringify({
      ...basePage,
      data: {
        ...basePage.data,
        page: 1,
        page_size: 20,
        items: [{ ...baseItem, ...overrides }],
      },
    });

  // 符合 state=available、allowOffers=true、maxLevel=100、includeUnleveled=false 时通过。
  const matching = fakeFetch(() =>
    json(
      makePage({
        mode: "consigned",
        state: "available",
        generation: 1,
        allowed_actions: ["purchase"],
        purchasable: true,
        allow_offers: true,
        level: { kind: "assigned", value: 42 },
      }),
    ),
  );
  try {
    const query: ConsignmentCatalogQuery = {
      ...DEFAULT_CATALOG_QUERY,
      state: "available",
      allowOffers: true,
      maxLevel: 100,
      includeUnleveled: false,
    };
    const okResult = await fetchConsignmentCatalogV2(query, SIGNAL());
    expect(okResult.ok).toBe(true);
  } finally {
    matching.restore();
  }

  // state / allow_offers / level 任一项不满足请求筛选时，失败关闭判为 invalid-response。
  const mismatchCases: readonly [string, ConsignmentCatalogQuery, Record<string, unknown>][] = [
    [
      "state 不匹配",
      { ...DEFAULT_CATALOG_QUERY, state: "available" },
      {
        mode: "direct",
        state: "displayed",
        generation: null,
        allowed_actions: [],
        purchasable: false,
      },
    ],
    [
      "allow_offers 不匹配",
      { ...DEFAULT_CATALOG_QUERY, allowOffers: true },
      { allow_offers: false },
    ],
    [
      "超过 max_level",
      { ...DEFAULT_CATALOG_QUERY, maxLevel: 40 },
      { level: { kind: "assigned", value: 42 } },
    ],
    [
      "include_unleveled=false 时返回无等级",
      { ...DEFAULT_CATALOG_QUERY, includeUnleveled: false },
      { level: { kind: "unassigned" } },
    ],
  ];
  for (const [label, query, overrides] of mismatchCases) {
    const mismatch = fakeFetch(() => json(makePage(overrides)));
    try {
      const result = await fetchConsignmentCatalogV2(query, SIGNAL());
      expect(result, label).toEqual({ ok: false, error: { kind: "invalid-response" } });
    } finally {
      mismatch.restore();
    }
  }
});
