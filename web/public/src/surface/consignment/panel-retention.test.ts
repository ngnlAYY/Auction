// 公开详情与本人挂单页的面板保留：后台重读失败不丢草稿与未决命令，身份与归属决定可用入口。

import { expect, test } from "bun:test";
import { createCell } from "@auction/web-shared/reactive/cell";
import { err, ok } from "@auction/web-shared/result";
import { okResponse } from "@auction/web-shared/testing/envelope-fixture";

import type { PublicSession } from "../../api/session";
import type { PublicSessionResource } from "../index";
import { detail } from "./order-fixture";
import {
  ALICE,
  BOB,
  DETAIL,
  isWrite,
  listing,
  mountPrivate,
  OWNED_PATH,
  requestBody,
} from "./private-fixture";
import {
  controlEvent,
  failure,
  fakeFetch,
  LISTING_A,
  type RequestRecord,
  response,
  STATUS_PATH,
  settle,
  status,
} from "./read-fixture";

const PUBLIC = `/consignment/listings/${LISTING_A}`;
const PUBLIC_API = `/api/v2/consignment/listings/${LISTING_A}`;
const TS = "2026-12-06T00:00:00Z";
const OFFER_ID = "00000000-0000-4000-8000-000000000801";
const COMMENT_ID = "00000000-0000-4000-8000-000000000802";
const CONTRACT_ID = "00000000-0000-4000-8000-000000000803";

type Page = Awaited<ReturnType<typeof mountPrivate>>;

/** 可中途改写的服务端状态；`seller` 决定本人挂单读取是 200 还是 404。 */
interface World {
  state: "available" | "awaiting_deposit";
  seller: boolean;
  capability: () => Response;
  detail: () => Response;
  owned: () => Response;
  write: (request: RequestRecord) => Response;
}

const buyerComment = {
  comment_id: COMMENT_ID,
  listing_id: LISTING_A,
  thread_id: BOB.user_id,
  buyer_user_id: BOB.user_id,
  buyer_name: "Bob",
  buyer_verified: true,
  author_user_id: BOB.user_id,
  author_name: "Bob",
  author_verified: true,
  author_role: "buyer",
  body: "最低多少出？",
  created_at: TS,
};

const pendingOffer = {
  offer_id: OFFER_ID,
  listing_id: LISTING_A,
  world_id: "main",
  external_equipment_id: "42",
  equipment_name: "Fake Oak Staff",
  listing_mode: "consigned",
  listing_price: 101,
  buyer_user_id: BOB.user_id,
  buyer_name: "Bob",
  seller_user_id: ALICE.user_id,
  seller_name: "Alice",
  offered_price: 90,
  note: null,
  state: "pending",
  decision_note: null,
  cancel_reason: null,
  contract_id: null,
  expires_at: TS,
  created_at: TS,
  decided_at: null,
};

function commentCreated(request: RequestRecord): Response {
  return okResponse(
    {
      schema_version: 2,
      operation: "create_comment",
      disposition: "comment_created",
      command_id: requestBody(request).command_id,
      listing_id: LISTING_A,
      comment_id: COMMENT_ID,
      thread_id: ALICE.user_id,
      buyer_user_id: ALICE.user_id,
      author_role: "buyer",
      created_at: TS,
    },
    { status: 201, code: "created" },
  );
}

function offerAccepted(request: RequestRecord): Response {
  return response({
    schema_version: 2,
    operation: "accept_offer",
    disposition: "offer_accepted",
    command_id: requestBody(request).command_id,
    offer_id: OFFER_ID,
    listing_id: LISTING_A,
    listing_version: 4,
    state: "sale_pending",
    contract_id: CONTRACT_ID,
    contract_version: 1,
    equipment_id: "00000000-0000-4000-8000-000000000804",
    world: "main",
    price: 90,
    order_state: "awaiting_payment",
  });
}

function serve(overrides: Partial<World> = {}) {
  const world: World = {
    state: "available",
    seller: false,
    capability: () => response(status(true)),
    detail: () => {
      const base = detail(LISTING_A, true);
      return response({
        ...base,
        summary: {
          ...base.summary,
          allow_offers: true,
          ...(world.state === "awaiting_deposit"
            ? { state: world.state, generation: null, allowed_actions: [], purchasable: false }
            : {}),
        },
      });
    },
    owned: () =>
      world.seller
        ? response(
            listing(world.state, { allow_offers: true, allowed_actions: ["update_details"] }),
          )
        : failure(404, "listing_not_found"),
    write: () => failure(503, "outcome_unknown"),
    ...overrides,
  };
  const transport = fakeFetch((request) => {
    if (isWrite(request)) return world.write(request);
    switch (request.url.pathname) {
      case STATUS_PATH:
        return world.capability();
      case PUBLIC_API:
        return world.detail();
      case `${OWNED_PATH}/${LISTING_A}`:
        return world.owned();
      case `${PUBLIC_API}/comments`:
        return response({ listing_id: LISTING_A, comments: [buyerComment] });
      case `${PUBLIC_API}/offers`:
        return response({ listing_id: LISTING_A, offers: world.seller ? [pendingOffer] : [] });
      default:
        return failure(404, "not_found");
    }
  });
  return { world, writes: () => transport.requests.filter(isWrite) };
}

/** 可注入读取失败的会话与命令宿主。 */
function shellSession() {
  const session = createCell<ReturnType<PublicSessionResource>>(ok(ALICE));
  const commandOwner = createCell<string | null>(ALICE.user_id);
  const resource: PublicSessionResource = Object.assign(session, {
    state: () => "ready" as const,
    restart() {},
    cancel() {},
    clear: () => session.set(undefined),
    confirmation: () => ({ revision: null }),
  });
  return {
    shell: { session: resource, commandOwner },
    async fail() {
      session.set(err("transport"));
      await settle();
    },
    async confirm(user: PublicSession | null) {
      commandOwner.set(user?.user_id ?? null);
      session.set(ok(user));
      await settle();
    },
  };
}

const area = (page: Page, prefix: string) =>
  page.find((node) => node.tag === "textarea" && String(node.attributes.id).startsWith(prefix));
const newComment = (page: Page) => area(page, "comment-new-");
const reply = (page: Page) => area(page, "comment-reply-");
const offerInput = (page: Page) =>
  page.find((node) => node.tag === "input" && String(node.attributes.id).startsWith("offer-price"));
/** 读取恢复后页面上只剩未决留言的 Retry。 */
const retryPending = (page: Page) => page.button("Retry");

async function open(url: string, shell?: ReturnType<typeof shellSession>["shell"]): Promise<Page> {
  const page = await mountPrivate(url, ALICE, undefined, shell as never);
  await settle();
  await settle();
  expect(page.errors).toEqual([]);
  return page;
}

async function refocus(page: Page) {
  page.focus();
  await settle();
}

async function sendComment(page: Page, text: string) {
  controlEvent(newComment(page), "onInput", text);
  controlEvent(page.form("Send message"), "onSubmit");
  await settle();
}

test("公开详情后台重读失败时保留快照与草稿；确认不存在才撤下", async () => {
  const { world } = serve();
  const page = await open(PUBLIC);
  controlEvent(newComment(page), "onInput", "还没写完");
  const normal = world.detail;
  world.detail = () => failure(503, "consignment_unavailable");
  await refocus(page);
  expect(page.text()).toContain("temporarily unavailable");
  expect(page.text()).toContain("Fake Oak Staff");
  expect(newComment(page)?.attributes.value).toBe("还没写完");
  world.detail = normal;
  await refocus(page);
  expect(page.text()).not.toContain("temporarily unavailable");
  expect(newComment(page)?.attributes.value).toBe("还没写完");
  world.detail = () => failure(404, "listing_not_found");
  await refocus(page);
  expect(page.text()).not.toContain("Fake Oak Staff");
  expect(newComment(page)).toBeNull();
});

test("留言结果未知后能力读取失败，恢复后仍以原命令 ID 重送；明确关闭才撤下面板", async () => {
  const { world, writes } = serve();
  const page = await open(PUBLIC);
  await sendComment(page, "在吗");
  expect(writes()).toHaveLength(1);
  const normal = world.capability;
  world.capability = () => failure(503, "consignment_unavailable");
  await refocus(page);
  expect(page.text()).toContain("temporarily unavailable");
  world.capability = normal;
  world.write = commentCreated;
  await refocus(page);
  controlEvent(retryPending(page), "onClick");
  await settle();
  expect(writes()).toHaveLength(2);
  expect(requestBody(writes()[1])).toEqual(requestBody(writes()[0]));
  expect(retryPending(page)).toBeNull();

  world.capability = () => response(status(false));
  await refocus(page);
  expect(page.text()).toContain("The consignment market is disabled");
  expect(newComment(page)).toBeNull();
});

test("首次留言被限流可重新编辑；重放被限流时保留原命令 ID", async () => {
  const { world, writes } = serve({ write: () => failure(429, "rate_limited") });
  const page = await open(PUBLIC);
  await sendComment(page, "首次");
  expect(newComment(page)).not.toBeNull();

  world.write = () => failure(503, "outcome_unknown");
  await sendComment(page, "首次");
  world.write = () => failure(429, "rate_limited");
  controlEvent(retryPending(page), "onClick");
  await settle();
  expect(newComment(page)).toBeNull();
  world.write = commentCreated;
  controlEvent(retryPending(page), "onClick");
  await settle();
  const ids = writes().map((request) => requestBody(request).command_id);
  expect(ids).toHaveLength(4);
  expect(ids[1]).not.toBe(ids[0]);
  expect(new Set(ids.slice(1)).size).toBe(1);
});

test("公开详情会话读取失败只停止发包并保留草稿，退出后撤下", async () => {
  const { writes } = serve();
  const session = shellSession();
  const page = await open(PUBLIC, session.shell);
  controlEvent(newComment(page), "onInput", "草稿");
  await session.fail();
  const form = page.form("Send message");
  if (form !== null) controlEvent(form, "onSubmit");
  await settle();
  expect(writes()).toHaveLength(0);
  await session.confirm(ALICE);
  expect(newComment(page)?.attributes.value).toBe("草稿");
  await session.confirm(null);
  expect(newComment(page)?.attributes.value).toBe("");
});

test("公开详情识别本人挂单：不给买家表单，可回复提问；接受报价后转到订单页", async () => {
  const { world, writes } = serve({ seller: true });
  const page = await open(PUBLIC);
  expect(offerInput(page)).toBeNull();
  expect(newComment(page)).toBeNull();
  expect(reply(page)).not.toBeNull();
  world.write = offerAccepted;
  world.detail = () => failure(404, "listing_not_found");
  controlEvent(page.button("Accept offer"), "onClick");
  await settle();
  expect(writes()).toHaveLength(1);
  expect(page.location.pathname).toBe(`/consignment/orders/${CONTRACT_ID}`);
});

test("接受报价结果未知后详情 404 仍可原样重送并转到订单页；重送被拒才撤下", async () => {
  const { world, writes } = serve({ seller: true });
  const gone = () => failure(404, "listing_not_found");
  const visible = world.detail;
  const loseReceipt = async () => {
    const page = await open(PUBLIC);
    world.write = () => failure(503, "outcome_unknown");
    controlEvent(page.button("Accept offer"), "onClick");
    await settle();
    world.detail = gone;
    await refocus(page);
    expect(page.text()).toContain("Fake Oak Staff");
    return page;
  };
  const accepted = await loseReceipt();
  world.write = offerAccepted;
  controlEvent(retryPending(accepted), "onClick");
  await settle();
  expect(requestBody(writes()[1])).toEqual(requestBody(writes()[0]));
  expect(accepted.location.pathname).toBe(`/consignment/orders/${CONTRACT_ID}`);

  world.detail = visible;
  const refused = await loseReceipt();
  world.write = () => failure(409, "offer_not_pending");
  controlEvent(retryPending(refused), "onClick");
  await settle();
  expect(refused.text()).not.toContain("Fake Oak Staff");
});

test("他人挂单给出买家表单；待寄阶段只开放问答，不给砍价入口", async () => {
  const { world } = serve();
  const page = await open(PUBLIC);
  expect(offerInput(page)).not.toBeNull();
  expect(newComment(page)).not.toBeNull();
  world.state = "awaiting_deposit";
  await refocus(page);
  expect(offerInput(page)).toBeNull();
  expect(page.text()).not.toContain("Price offers");
  expect(newComment(page)).not.toBeNull();
});

test("本人待寄挂单可回复提问；重读失败保留未决回复，404 才撤下面板", async () => {
  const { world, writes } = serve({ seller: true, state: "awaiting_deposit" });
  const page = await open(DETAIL);
  controlEvent(page.button("Public Q&A comments"), "onClick");
  await settle();
  expect(page.text()).not.toContain("Price offers");
  controlEvent(reply(page), "onInput", "明天寄出");
  controlEvent(page.form("Send reply"), "onSubmit");
  await settle();
  expect(requestBody(writes()[0]).target_thread_id).toBe(BOB.user_id);

  const normal = world.owned;
  world.owned = () => failure(503, "consignment_unavailable");
  await refocus(page);
  expect(page.text()).toContain("Fake Oak Staff");
  expect(page.button("Edit note & offer setting")?.attributes.disabled).toBe(true);
  world.owned = normal;
  await refocus(page);
  controlEvent(retryPending(page), "onClick");
  await settle();
  expect(requestBody(writes()[1])).toEqual(requestBody(writes()[0]));

  world.owned = () => failure(404, "listing_not_found");
  await refocus(page);
  expect(page.text()).not.toContain("Fake Oak Staff");
  expect(page.button("Public Q&A comments")).toBeNull();
});

test("本人页会话读取失败保留面板与草稿，换号才卸载", async () => {
  serve({ seller: true, state: "awaiting_deposit" });
  const session = shellSession();
  const page = await open(DETAIL, session.shell);
  controlEvent(page.button("Public Q&A comments"), "onClick");
  await settle();
  controlEvent(reply(page), "onInput", "草稿");
  await session.fail();
  expect(page.text()).toContain("Fake Oak Staff");
  await session.confirm(ALICE);
  expect(reply(page)?.attributes.value).toBe("草稿");
  await session.confirm(BOB);
  expect(reply(page)).toBeNull();
});
