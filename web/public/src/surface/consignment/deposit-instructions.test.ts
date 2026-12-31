// 寄件指引页：none/active、复制、过期刷新、签发重放与结果未知。

import { expect, jest, onTestFinished, test } from "bun:test";
import type { OwnedListingV2 } from "@auction/contracts/dto/public/consignment/listing-v2";
import { createCell } from "@auction/web-shared/reactive/cell";
import { cleanupAfterTest } from "@auction/web-shared/testing/cleanup-fixture";
import { okResponse } from "@auction/web-shared/testing/envelope-fixture";
import { createComponent } from "solid-js";
import { depositWriteRejected } from "../../api/consignment-deposit";
import { publicSessionPrimaryRevision } from "../../api/session/revision";
import type { TestElement } from "../catalog/command-scope-fixture";
import { ALICE } from "../shell/session-fixture";
import { mountPublicPage, nativeIntervals, settle, withSecondTicker } from "./page-mount-fixture";
import { loadPages } from "./pages-fixture";
import { listing, RECEIPT_V2_PATH } from "./private-fixture";
import {
  controlEvent,
  failure,
  fakeFetch,
  LISTING_A,
  type RequestRecord,
  response,
} from "./read-fixture";

const PATH = `/consignment/me/${LISTING_A}/deposit-instructions`;
const OWNED = `/api/v2/me/consignment/listings/${LISTING_A}`;
const INSTRUCTIONS = `/api/v2/me/consignment/listings/${LISTING_A}/deposit-instructions`;
const RESERVATIONS = `/api/v2/me/consignment/listings/${LISTING_A}/deposit-reservations`;
const CODE = `C1-${"A".repeat(43)}`;
const RESERVATION = "00000000-0000-4000-8000-0000000000b1";

function active(expiresAt = "2099-01-01T00:00:00Z") {
  return {
    state: "active",
    world: "main",
    bot: "FixtureBot",
    subject: "consign",
    body: CODE,
    reservation_id: RESERVATION,
    expires_at: expiresAt,
  };
}

interface Harness {
  readonly find: (match: (node: TestElement) => boolean) => TestElement | null;
  readonly text: () => string;
  readonly button: (text: string) => TestElement | null;
  readonly storage: Map<string, string>;
  readonly location: { href: string };
  readonly clipboard: string[];
  reconfirm(): void;
  dispose(): void;
}

async function mount(storage = new Map<string, string>()): Promise<Harness> {
  const clipboard: string[] = [];
  const confirmation = createCell<{ readonly revision: string | null } | null>({ revision: null });
  const { DepositInstructionsPage } = await loadPages();
  const page = await mountPublicPage({
    url: PATH,
    user: ALICE,
    localStorage: storage,
    sessionStorage: storage,
    window: { isSecureContext: true, ...nativeIntervals() },
    navigator: { clipboard: { writeText: async (text: string) => clipboard.push(text) } },
    confirmation: () => confirmation(),
    wrap: withSecondTicker,
    render: () =>
      createComponent(DepositInstructionsPage, { params: { listing_id: LISTING_A }, query: {} }),
  });
  return {
    ...page,
    storage,
    clipboard,
    reconfirm() {
      confirmation.set({ revision: publicSessionPrimaryRevision() });
    },
  };
}

function write(request: { readonly init: RequestInit | undefined }): Record<string, unknown> {
  const body = request.init?.body;
  if (typeof body !== "string") throw new Error("缺少写入正文");
  return JSON.parse(body);
}

/** 201 签发回执。 */
function reserved(commandId: unknown): Response {
  return okResponse(
    {
      schema_version: 2,
      operation: "issue_reservation",
      disposition: "reservation_issued",
      command_id: commandId,
      listing_id: LISTING_A,
      listing_version: 4,
      state: "awaiting_deposit",
      reservation_id: RESERVATION,
      expires_at: "2099-01-01T00:00:00Z",
    },
    { status: 201, code: "created" },
  );
}

interface ServeOptions {
  /** 签发写入的应答；缺省时任何签发请求都算未期望请求。 */
  readonly reserve?: (writes: number, request: RequestRecord) => Response;
  /** 是否应答原回执查询（重送前先查，查不到才原样重送）。 */
  readonly replayLookup?: boolean;
  readonly actions?: OwnedListingV2["allowed_actions"];
}

/** 本人挂单、寄件指引与签发三条路由的替身；记录签发次数与请求正文。 */
function serve(instructions: () => Response | Promise<Response>, options: ServeOptions = {}) {
  const { reserve, replayLookup = false, actions = ["issue_reservation"] } = options;
  const bodies: string[] = [];
  fakeFetch((request) => {
    const { pathname } = request.url;
    if (pathname === OWNED) {
      return response(listing("awaiting_deposit", { version: 3, allowed_actions: actions }));
    }
    if (pathname === INSTRUCTIONS) return instructions();
    if (replayLookup && pathname.startsWith(RECEIPT_V2_PATH)) {
      return failure(404, "command_not_found");
    }
    if (reserve !== undefined && pathname === RESERVATIONS) {
      bodies.push(String(request.init?.body));
      return reserve(bodies.length, request);
    }
    throw new Error(`未期望请求 ${pathname}`);
  });
  return { bodies };
}

test("none 签发后读取 active，并只把预约码留在页面内存", async () => {
  let current: unknown = { state: "none" };
  serve(() => response(current), {
    reserve: (_writes, request) => {
      const body = write(request);
      expect(body.command_id).toMatch(
        /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/u,
      );
      expect(body.expected_version).toBe(3);
      current = active();
      return reserved(body.command_id);
    },
  });
  const page = await mount();
  await settle();
  const issue = page.button("Create delivery instructions");
  expect(issue).not.toBeNull();
  controlEvent(issue, "onClick");
  await settle();
  expect(page.text()).toContain(CODE);
  expect(page.text()).toContain("FixtureBot");
  expect(page.text()).toContain("consign");
  expect(page.text()).toContain("write nothing else, or the whole mail is returned.");
  expect(page.location.href.includes(CODE)).toBe(false);
  expect([...page.storage.values()].join("").includes(CODE)).toBe(false);
  const copy = page.button("Copy code");
  expect(copy).not.toBeNull();
  controlEvent(copy, "onClick");
  await settle();
  expect(page.clipboard).toEqual([CODE]);
  expect(page.text()).toContain("Reservation code copied.");
  controlEvent(page.button("Copy recipient"), "onClick");
  await settle();
  expect(page.clipboard).toEqual([CODE, "FixtureBot"]);
  expect(page.text()).toContain("Recipient copied.");
  controlEvent(page.button("Copy subject"), "onClick");
  await settle();
  expect(page.clipboard).toEqual([CODE, "FixtureBot", "consign"]);
  expect(page.text()).toContain("Subject copied.");
});

test("过期后刷新回到 none，不再显示旧预约码", async () => {
  let current: unknown = active("2000-01-01T00:00:00Z");
  serve(() => response(current));
  const page = await mount();
  await settle();
  expect(page.text()).toContain("The deadline for sending the equipment has passed.");
  current = { state: "none" };
  controlEvent(page.button("Refresh instructions"), "onClick");
  await settle();
  expect(page.text()).toContain("No active delivery reservation.");
  expect(page.text().includes(CODE)).toBe(false);
});

test("outcome_unknown 保留同一命令与正文，只允许原样重送", async () => {
  let current: unknown = { state: "none" };
  const { bodies } = serve(() => response(current), {
    replayLookup: true,
    reserve: (writes, request) => {
      if (writes === 1) return failure(503, "outcome_unknown");
      current = active();
      return reserved(write(request).command_id);
    },
  });
  const page = await mount();
  await settle();
  controlEvent(page.button("Create delivery instructions"), "onClick");
  await settle();
  expect(page.text()).toContain("Checking the result of your last submission");
  const retry = page.button("Retry original request");
  expect(retry).not.toBeNull();
  controlEvent(retry, "onClick");
  await settle();
  expect(bodies).toHaveLength(2);
  expect(bodies[1]).toBe(bodies[0]);
  expect(page.text()).toContain(CODE);
  expect(page.storage.get(`hv.consignment.pending.${ALICE.user_id}`)).toBe("null");
});

test("非可信 5xx 仍只允许原命令原样重送", async () => {
  let current: unknown = { state: "none" };
  const { bodies } = serve(() => response(current), {
    replayLookup: true,
    reserve: (writes, request) => {
      if (writes === 1) return failure(500, "unknown_error");
      current = active();
      return reserved(write(request).command_id);
    },
  });
  const page = await mount();
  await settle();
  controlEvent(page.button("Create delivery instructions"), "onClick");
  await settle();
  expect(page.text()).toContain("Retry original request");
  controlEvent(page.button("Retry original request"), "onClick");
  await settle();
  expect(bodies).toHaveLength(2);
  expect(bodies[1]).toBe(bodies[0]);
  expect(page.text()).toContain(CODE);
});

test("可信 mail_unavailable 结束首次提交，不保留伪未决", async () => {
  serve(() => response({ state: "none" }), {
    reserve: () => failure(503, "mail_unavailable"),
  });
  const page = await mount();
  await settle();
  controlEvent(page.button("Create delivery instructions"), "onClick");
  await settle();
  expect(page.text()).toContain("The mail account cannot accept consignments right now.");
  expect(page.storage.get(`hv.consignment.pending.${ALICE.user_id}`)).toBe("null");
  expect(page.button("Retry original request")).toBeNull();
});

test("depositWriteRejected 在重放期间不把前置守卫拒绝误判结案", () => {
  const guardErrors = [
    { status: 429, code: "rate_limited" },
    { status: 401, code: "unauthenticated" },
    { status: 409, code: "session_changed" },
    { status: 403, code: "origin_forbidden" },
    { status: 413, code: "body_too_large" },
    { status: 415, code: "unsupported_media_type" },
    { status: 400, code: "invalid_expected_user_id" },
    { status: 0, code: "command_not_sent" },
  ] as const;
  for (const op of ["issue_reservation", "withdraw_deposit"] as const) {
    for (const error of guardErrors) {
      expect(depositWriteRejected(op, error, false), `${op} 首次 ${error.code}`).toBe(true);
      expect(depositWriteRejected(op, error, true), `${op} 重放 ${error.code}`).toBe(false);
    }
    expect(depositWriteRejected(op, { status: 409, code: "stale_version" }, true)).toBe(true);
  }
});

test("预约重放遇 429 rate_limited 或 409 session_changed 时保留原 command_id 继续重试", async () => {
  let current: unknown = { state: "none" };
  const { bodies } = serve(() => response(current), {
    replayLookup: true,
    reserve: (writes, request) => {
      if (writes === 1) return failure(503, "outcome_unknown");
      if (writes === 2) return failure(429, "rate_limited");
      if (writes === 3) return failure(409, "session_changed");
      current = active();
      return reserved(write(request).command_id);
    },
  });
  const page = await mount();
  await settle();
  controlEvent(page.button("Create delivery instructions"), "onClick");
  await settle();
  const pendingKey = `hv.consignment.pending.${ALICE.user_id}`;
  const frozen = page.storage.get(pendingKey);
  expect(frozen).toBeTruthy();

  // 第二次（重放）遇 429 rate_limited：保留未决与原 command_id。
  controlEvent(page.button("Retry original request"), "onClick");
  await settle();
  expect(page.storage.get(pendingKey)).toBe(frozen);
  expect(page.button("Retry original request")).not.toBeNull();

  // 第三次（重放）遇 409 session_changed：保留未决与原 command_id，暂停至会话复核同一账号后继续重放。
  controlEvent(page.button("Retry original request"), "onClick");
  await settle();
  expect(page.storage.get(pendingKey)).toBe(frozen);
  expect(page.text()).toContain("Retry is paused until your session and identity are confirmed.");
  page.reconfirm();
  await settle();

  // 第四次（重放）成功。
  controlEvent(page.button("Retry original request"), "onClick");
  await settle();
  expect(bodies).toHaveLength(4);
  expect(new Set(bodies).size).toBe(1);
  expect(page.storage.get(pendingKey)).toBe("null");
  expect(page.text()).toContain(CODE);
});

test.each([
  [["issue_reservation"], true],
  [[], false],
] as const)(
  "签发与重签按钮只在 allowed_actions 含 issue_reservation 时渲染：%j",
  async (actions, shown) => {
    let current: unknown = { state: "none" };
    serve(() => response(current), { actions: [...actions] });
    const page = await mount();
    await settle();
    expect(page.button("Create delivery instructions") !== null).toBe(shown);
    current = active();
    window.dispatchEvent(new Event("focus"));
    await settle();
    expect(page.text()).toContain(CODE);
    expect(page.button("Replace delivery instructions") !== null).toBe(shown);
  },
);

test("活跃指引订阅 SecondTickerContext 与 estimatedNow：到点后无需刷新即切换为已过期", async () => {
  jest.useFakeTimers();
  onTestFinished(() => jest.useRealTimers());
  const start = Date.parse("2026-11-20T00:00:00Z");
  jest.setSystemTime(start);
  const expiresAt = "2026-11-20T00:00:02Z";
  serve(() => response(active(expiresAt)));
  const page = await mount();
  await settle();
  expect(page.text()).toContain(CODE);
  jest.advanceTimersByTime(2_000);
  await settle();
  expect(page.text()).toContain("The deadline for sending the equipment has passed.");
  expect(page.text().includes(CODE)).toBe(false);
});

test("窗口恢复焦点后台刷新不清空已显示的寄件指引", async () => {
  const deferred = Promise.withResolvers<Response>();
  let reads = 0;
  serve(() => {
    reads += 1;
    return reads === 1 ? response(active()) : deferred.promise;
  });
  const page = await mount();
  cleanupAfterTest(() => deferred.resolve(response({ state: "none" })));
  await settle();
  expect(page.text()).toContain(CODE);
  window.dispatchEvent(new Event("focus"));
  await settle();
  expect(reads).toBe(2);
  expect(page.text()).toContain(CODE);
  deferred.resolve(response({ state: "none" }));
  await settle();
  expect(page.text()).toContain("No active delivery reservation.");
});

test("刷新读到不同的预约码后撤下先前的复制提示", async () => {
  let current: unknown = active();
  serve(() => response(current));
  const page = await mount();
  await settle();
  controlEvent(page.button("Copy code"), "onClick");
  await settle();
  expect(page.text()).toContain("Reservation code copied.");
  current = { ...active(), body: `C1-${"E".repeat(43)}` };
  controlEvent(page.button("Refresh instructions"), "onClick");
  await settle();
  expect(page.text()).toContain("E".repeat(43));
  expect(page.text().includes("Reservation code copied.")).toBe(false);
});

test("与本挂单无关的未决记录不停用复制", async () => {
  const record = {
    operation: "withdraw",
    command_id: RESERVATION.replace("b1", "b2"),
    expected_user_id: ALICE.user_id,
    listing_id: "00000000-0000-4000-8000-0000000000b2",
    expected_version: 1,
  };
  serve(() => response(active()));
  const page = await mount(
    new Map([[`hv.consignment.pending.${ALICE.user_id}`, JSON.stringify(record)]]),
  );
  await settle();
  expect(page.button("Copy code")?.attributes.disabled).toBe(false);
});
