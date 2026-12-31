// 重新上架：入口只按 allowed_actions 出现；结果未知的命令只能原样重放同一记录。

import { expect, test } from "bun:test";
import { okResponse } from "@auction/web-shared/testing/envelope-fixture";
import { createComponent } from "solid-js";

import { COMMAND_NOT_SENT } from "../../api/commands";
import { relistConsignmentListing, relistRejected } from "../../api/consignment-relist";

import { detail } from "./order-fixture";
import { loadPages, mountPage } from "./pages-fixture";
import {
  ALICE,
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
  LISTING_B,
  type RequestRecord,
  response,
  settle,
  throwingHeaders,
  withStringifyFailure,
} from "./read-fixture";

const RELIST_PATH = `/api/v2/consignment/listings/${LISTING_A}/relist`;
const RECEIPTS = "/api/v2/me/consignment/commands/";
const RELIST = "Relist";
const RETRY = "Retry original request";
const PENDING_KEY = `hv.consignment.relist.pending.${ALICE.user_id}`;

/** 未付款收回后留在代管中的件：服务端据此给出 relist。 */
function recovered(actions: readonly ("relist" | "withdraw")[]) {
  return listing("held_off_market", {
    effective_reason: "unpaid_recovered",
    view: {
      kind: "held_off_market",
      equipment: detail().equipment,
      reason: "unpaid_recovered",
      hold_id: null,
    },
    allowed_actions: [...actions],
  });
}

function relisted(request: RequestRecord): Response {
  const command = requestBody(request);
  return response({
    schema_version: 2,
    operation: "relist",
    disposition: "relisted",
    command_id: command.command_id,
    listing_id: LISTING_A,
    listing_version: Number(command.expected_version) + 1,
    state: "available",
    price: 101,
    generation: 2,
  });
}

test.each([
  [["relist"], true],
  [["withdraw"], false],
  [[], false],
] as const)(
  "本人详情的重列入口只在 allowed_actions 含 relist 时出现：%j",
  async (actions, shown) => {
    const transport = fakeFetch(() => response(recovered(actions)));
    const page = await mountPrivate(DETAIL);
    await settle();
    expect(
      page.find((node) => node.attributes.href === `/consignment/me/${LISTING_A}/relist`) !== null,
    ).toBe(shown);
    expect(transport.requests.filter(isWrite)).toHaveLength(0);
  },
);

async function openRelist(storage?: Map<string, string>) {
  const { RelistPage } = await loadPages();
  return mountPage(
    `/consignment/me/${LISTING_A}/relist`,
    () => createComponent(RelistPage, { params: { listing_id: LISTING_A }, query: {} }),
    ALICE,
    storage,
  );
}

test("服务端未给出 relist 时页面没有提交按钮，也不发写请求", async () => {
  const transport = fakeFetch(({ url }) =>
    url.pathname === `${OWNED_PATH}/${LISTING_A}` ? response(recovered([])) : failure(404, "x"),
  );
  const page = await openRelist();
  await settle();
  expect(page.button(RELIST)).toBeNull();
  expect(transport.requests.filter(isWrite)).toHaveLength(0);
});

test("重列遇 503 结果未知：保留原记录，只原样重放同一命令，成功后清除", async () => {
  let writes = 0;
  const transport = fakeFetch((request) => {
    // 回执查询 404 只代表当次未见，才放行原样重放。
    if (request.url.pathname.startsWith(RECEIPTS)) return failure(404, "command_not_found");
    if (!isWrite(request)) return response(recovered(["relist"]));
    writes += 1;
    return writes === 1 ? failure(503, "outcome_unknown") : relisted(request);
  });
  const page = await openRelist();
  await settle();
  controlEvent(page.button(RELIST), "onClick");
  await settle();
  const first = requestBody(transport.requests.find(isWrite));
  expect(transport.requests.find(isWrite)?.url.pathname).toBe(RELIST_PATH);
  expect(first.expected_version).toBe(3);
  expect(JSON.parse(page.storage.get(PENDING_KEY) ?? "null").command_id).toBe(first.command_id);
  // 未决期间不能再发新命令。
  expect(page.button(RELIST)?.attributes.disabled).toBe(true);
  controlEvent(page.button(RETRY), "onClick");
  await settle();
  const sent = transport.requests.filter(isWrite);
  expect(sent).toHaveLength(2);
  expect(requestBody(sent[1])).toEqual(first);
  expect(page.text()).toContain("The item is on sale again.");
  expect(page.storage.get(PENDING_KEY)).toBe("null");
});

async function afterUnknown(replyToRetry: (request: RequestRecord) => Response) {
  let writes = 0;
  const transport = fakeFetch((request) => {
    // 回执查询 404 只代表当次未见，才放行原样重放。
    if (request.url.pathname.startsWith(RECEIPTS)) return failure(404, "command_not_found");
    if (!isWrite(request)) return response(recovered(["relist"]));
    writes += 1;
    return writes === 1 ? failure(503, "outcome_unknown") : replyToRetry(request);
  });
  const page = await openRelist();
  await settle();
  controlEvent(page.button(RELIST), "onClick");
  await settle();
  const first = requestBody(transport.requests.find(isWrite));
  controlEvent(page.button(RETRY), "onClick");
  await settle();
  return { page, transport, first };
}

test.each([
  [409, "session_changed"],
  [401, "unauthenticated"],
] as const)("未决重放遇 %i %s：记录保留，再次重放仍是同一 command_id", async (status, code) => {
  let guarded = true;
  const { page, transport, first } = await afterUnknown((request) =>
    guarded ? failure(status, code) : relisted(request),
  );
  expect(JSON.parse(page.storage.get(PENDING_KEY) ?? "null").command_id).toBe(first.command_id);
  guarded = false;
  controlEvent(page.button(RETRY), "onClick");
  await settle();
  const sent = transport.requests.filter(isWrite);
  expect(sent.map(requestBody).map(({ command_id }) => command_id)).toEqual([
    first.command_id,
    first.command_id,
    first.command_id,
  ]);
});

test("200 回执的 command_id 不符按 invalid_response：记录保留，不当作成功", async () => {
  const { page, first } = await afterUnknown((request) => {
    const reply = relisted(request);
    return reply.clone().status === 200
      ? okResponse(
          {
            schema_version: 2,
            operation: "relist",
            disposition: "relisted",
            command_id: "00000000-0000-4000-8000-0000000000ff",
            listing_id: LISTING_A,
            listing_version: 4,
            state: "available",
            price: 101,
            generation: 2,
          },
          { message: "ok" },
        )
      : reply;
  });
  expect(page.text()).not.toContain("The item is on sale again.");
  expect(JSON.parse(page.storage.get(PENDING_KEY) ?? "null").command_id).toBe(first.command_id);
});

test("重列在置位前抛异常判未发送，fetch 之后抛异常判结果未知，都不越过判定拒绝调用方", async () => {
  const command = { command_id: "00000000-0000-4000-8000-0000000000c1", expected_version: 3 };
  const relist = () =>
    relistConsignmentListing(ALICE.user_id, LISTING_A, command, new AbortController().signal);
  const unsent = fakeFetch(() => response({}));
  const unsentResult = await withStringifyFailure(relist);
  expect(unsentResult).toEqual({ ok: false, error: COMMAND_NOT_SENT });
  expect(unsent.requests).toHaveLength(0);
  if (!unsentResult.ok) expect(relistRejected(unsentResult.error, false)).toBe(true);
  unsent.restore();
  const sent = fakeFetch(() => throwingHeaders(response({})));
  const sentResult = await relist();
  expect(sentResult).toEqual({ ok: false, error: { status: 0, code: "invalid_response" } });
  expect(sent.requests).toHaveLength(1);
  if (!sentResult.ok) expect(relistRejected(sentResult.error, false)).toBe(false);
});

test("relistRejected 正确区分 404 consignment_disabled 与写前外壳码的首次和重放", () => {
  expect(relistRejected({ status: 404, code: "consignment_disabled" }, false)).toBe(true);
  expect(relistRejected({ status: 404, code: "consignment_disabled" }, true)).toBe(true);

  for (const code of [
    "invalid_listing_id",
    "invalid_command_id",
    "invalid_listing_request",
    "origin_forbidden",
    "body_too_large",
    "unsupported_media_type",
  ] as const) {
    const status =
      code === "origin_forbidden"
        ? 403
        : code === "body_too_large"
          ? 413
          : code === "unsupported_media_type"
            ? 415
            : 400;
    expect(relistRejected({ status, code }, false), `首次 ${code}`).toBe(true);
    expect(relistRejected({ status, code }, true), `重放 ${code}`).toBe(false);
  }
});

test("重列软关闭返回 404 consignment_disabled 时结案并清理未决槽（首次与重放）", async () => {
  for (const replayScenario of [false, true] as const) {
    let writes = 0;
    const transport = fakeFetch((request) => {
      if (request.url.pathname.startsWith(RECEIPTS)) return failure(404, "command_not_found");
      if (!isWrite(request)) return response(recovered(["relist"]));
      writes += 1;
      if (replayScenario && writes === 1) return failure(503, "outcome_unknown");
      return failure(404, "consignment_disabled");
    });
    const page = await openRelist();
    await settle();
    controlEvent(page.button(RELIST), "onClick");
    await settle();
    if (replayScenario) {
      expect(page.storage.get(PENDING_KEY)).not.toBe("null");
      controlEvent(page.button(RETRY), "onClick");
      await settle();
    }
    expect(page.storage.get(PENDING_KEY)).toBe("null");
    expect(page.button(RETRY)).toBeNull();
    expect(page.text()).toContain("The consignment market is disabled.");
    page.dispose();
    transport.restore();
  }
});

test("重放遇写前 400 invalid_listing_request 保留原未决命令，首次提交则立即结案", async () => {
  const { page, transport, first } = await afterUnknown(() =>
    failure(400, "invalid_listing_request"),
  );
  expect(JSON.parse(page.storage.get(PENDING_KEY) ?? "null").command_id).toBe(first.command_id);
  expect(page.button(RETRY)).not.toBeNull();
  page.dispose();
  transport.restore();

  fakeFetch((request) =>
    isWrite(request) ? failure(400, "invalid_listing_request") : response(recovered(["relist"])),
  );
  const firstPage = await openRelist();
  await settle();
  controlEvent(firstPage.button(RELIST), "onClick");
  await settle();
  expect(firstPage.storage.get(PENDING_KEY)).toBe("null");
  expect(firstPage.button(RETRY)).toBeNull();
});

test("未决记录属于另一挂单时，本页给出那张挂单的重列页入口且不发写请求", async () => {
  const transport = fakeFetch((request) => {
    if (request.url.pathname.startsWith(RECEIPTS)) return failure(404, "command_not_found");
    return isWrite(request) ? failure(503, "outcome_unknown") : response(recovered(["relist"]));
  });
  const first = await openRelist();
  await settle();
  controlEvent(first.button(RELIST), "onClick");
  await settle();
  const record = JSON.parse(first.storage.get(PENDING_KEY) ?? "null");
  first.dispose();

  const page = await openRelist(
    new Map([[PENDING_KEY, JSON.stringify({ ...record, listing_id: LISTING_B })]]),
  );
  await settle();
  expect(page.button(RELIST)?.attributes.disabled).toBe(true);
  expect(
    page.find((node) => node.attributes.href === `/consignment/me/${LISTING_B}/relist`),
  ).not.toBeNull();
  expect(transport.requests.filter(isWrite)).toHaveLength(1);
});

test("本地未决记录无法核实时提示不可用，而不是正在查询结果", async () => {
  const transport = fakeFetch(() => response(recovered(["relist"])));
  const page = await openRelist(new Map([[PENDING_KEY, "{broken-json"]]));
  await settle();
  expect(page.text()).toContain("Auction data is temporarily unavailable.");
  expect(page.text()).not.toContain("Checking the result of your last submission");
  expect(page.button(RELIST)?.attributes.disabled).toBe(true);
  expect(transport.requests.filter(isWrite)).toHaveLength(0);
});
