// 寄件指引页：none/active、复制、过期刷新、签发重放与结果未知。

import { expect, jest, onTestFinished, test } from "bun:test";
import { readFileSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { SecondTickerContext, useSecondTicker } from "@auction/web-shared/platform/clock";
import { createCell } from "@auction/web-shared/reactive/cell";
import { ok } from "@auction/web-shared/result";
import { createRouter, RouterContext } from "@auction/web-shared/router";
import { installFakeWindow } from "@auction/web-shared/router/test-window";
import { buildBundle } from "@auction/web-shared/ui/i18n/resource";
import { createLocaleSession, LocaleSessionContext } from "@auction/web-shared/ui/i18n/session";
import { transform } from "@solidjs/compiler";
import { children, createComponent, createEffect, createRoot, flush } from "solid-js";
import { depositWriteRejected } from "../../api/consignment-deposit";
import { publicSessionPrimaryRevision } from "../../api/session/revision";
import { findElement, type TestElement } from "../catalog/command-scope-fixture.test";
import {
  PublicCommandOwnerContext,
  type PublicSessionResource,
  PublicSessionResourceContext,
  type PublicSessionResult,
} from "../index";
import { ALICE } from "../shell/session-fixture";
import { listing, RECEIPT_V2_PATH } from "./private-fixture.test";
import {
  controlEvent,
  DOMText,
  failure,
  fakeFetch,
  LISTING_A,
  response,
  settle,
} from "./read-fixture.test";

const PATH = `/consignment/me/${LISTING_A}/deposit-instructions`;
const OWNED = `/api/v2/me/consignment/listings/${LISTING_A}`;
const INSTRUCTIONS = `/api/v2/me/consignment/listings/${LISTING_A}/deposit-instructions`;
const RESERVATIONS = `/api/v2/me/consignment/listings/${LISTING_A}/deposit-reservations`;
const CODE = `C1-${"A".repeat(43)}`;
const RESERVATION = "00000000-0000-4000-8000-0000000000b1";
const NAMESPACE = "public-consignment-deposit-render";
const SOURCES = new Set(
  [
    "./deposit-instructions.tsx",
    "./private-page.tsx",
    "./pending-view.tsx",
    "./filters.tsx",
    "../../../../shared/src/router/index.tsx",
    "../../../../shared/src/router/link.tsx",
    "../../../../shared/src/ui/components/async-state.tsx",
    "../../../../shared/src/ui/components/dialog.tsx",
    "../../../../shared/src/ui/components/time.tsx",
  ].map((path) => resolve(import.meta.dir, path)),
);
const stripTypes = new Bun.Transpiler({ loader: "ts" });
let rendererRegistered = false;

function registerRenderer(): void {
  if (rendererRegistered) return;
  Bun.plugin({
    name: NAMESPACE,
    setup(build) {
      build.onResolve({ filter: /.*/u, namespace: NAMESPACE }, ({ path }) => ({
        path,
        namespace: NAMESPACE,
      }));
      build.onLoad({ filter: /.*/u, namespace: NAMESPACE }, ({ path }) => {
        if (!SOURCES.has(path)) throw new Error(`未登记寄件指引测试组件 ${path}`);
        const source = readFileSync(path, "utf8").replace(/^import "[^"\n]+\.css";$/gmu, "");
        const code = path.endsWith(".tsx")
          ? transform(source, {
              filename: path,
              generate: "universal",
              moduleName: import.meta.path,
            }).code
          : source;
        const contents = stripTypes
          .transformSync(code)
          .replace(/(\bfrom |\bimport\()"([^"\n]+)"/gu, (_match, prefix, specifier) => {
            const dependency = Bun.resolveSync(specifier, dirname(path));
            return `${prefix}${JSON.stringify(SOURCES.has(dependency) ? `${NAMESPACE}:${dependency}` : dependency)}`;
          });
        return { contents, loader: "js" };
      });
    },
  });
  rendererRegistered = true;
}

async function loadPage(): Promise<typeof import("./deposit-instructions")> {
  const path = resolve(import.meta.dir, "deposit-instructions.tsx");
  if (!SOURCES.has(path)) throw new Error("寄件指引页未登记");
  registerRenderer();
  return import(`${NAMESPACE}:${path}`) as Promise<typeof import("./deposit-instructions")>;
}

export { createEffect as effect, createMemo as memo } from "solid-js";
export {
  createComponent,
  insert,
  insertNode,
  setProp,
} from "../catalog/command-scope-fixture.test";
export { createElement, createTextNode, ref, spread } from "../shell/navigation-fixture.test";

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
  const installed = installFakeWindow(PATH);
  const clipboard: string[] = [];
  const previousNavigator = Object.getOwnPropertyDescriptor(globalThis, "navigator");
  const before = Object.getOwnPropertyDescriptor(globalThis, "document");
  try {
    Object.defineProperty(globalThis, "navigator", {
      configurable: true,
      value: { clipboard: { writeText: async (text: string) => clipboard.push(text) } },
    });
    const fakeStorage = {
      getItem: (key: string) => storage.get(key) ?? null,
      setItem: (key: string, value: string) => storage.set(key, value),
      removeItem: (key: string) => storage.delete(key),
    };
    Object.assign(installed.fake, {
      isSecureContext: true,
      localStorage: fakeStorage,
      sessionStorage: fakeStorage,
      setInterval: globalThis.setInterval.bind(globalThis),
      clearInterval: globalThis.clearInterval.bind(globalThis),
    });
    Object.defineProperty(globalThis, "document", {
      configurable: true,
      value: Object.assign(new EventTarget(), { hidden: false }),
    });
    const ftl = await Bun.file(
      `${import.meta.dir}/../../../../../crates/auction-web-public/i18n/en.ftl`,
    ).text();
    const bundle = buildBundle("en", ftl, "en", null);
    if (!bundle.ok) throw new Error("夹具译文加载失败");
    const session = createCell<PublicSessionResult | undefined>(ok(ALICE));
    const owner = createCell<string | null>(ALICE.user_id);
    const confirmation = createCell<{ readonly revision: string | null } | null>({
      revision: null,
    });
    const authority: PublicSessionResource & {
      confirmation: () => { readonly revision: string | null } | null;
    } = Object.assign(session, {
      state: () => "ready" as const,
      restart() {},
      cancel() {},
      clear: () => session.set(undefined),
      confirmation: () => confirmation(),
    });
    const pageModule = await loadPage();
    const page = createRoot((dispose) => {
      const { DepositInstructionsPage } = pageModule;
      const locale = createLocaleSession(bundle.value, "en");
      const router = createRouter({ routes: [] });
      const tree = children(() =>
        createComponent(LocaleSessionContext, {
          value: locale,
          get children() {
            return createComponent(RouterContext, {
              value: router,
              get children() {
                return createComponent(PublicSessionResourceContext, {
                  value: authority,
                  get children() {
                    return createComponent(PublicCommandOwnerContext, {
                      value: owner,
                      get children() {
                        return createComponent(SecondTickerContext, {
                          value: useSecondTicker(),
                          get children() {
                            return createComponent(DepositInstructionsPage, {
                              params: { listing_id: LISTING_A },
                              query: {},
                            });
                          },
                        });
                      },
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
    const restoreEnv = () => {
      if (before === undefined) Reflect.deleteProperty(globalThis, "document");
      else Object.defineProperty(globalThis, "document", before);
      if (previousNavigator === undefined) Reflect.deleteProperty(globalThis, "navigator");
      else Object.defineProperty(globalThis, "navigator", previousNavigator);
      installed.restore();
    };
    const find = (match: (node: TestElement) => boolean) => findElement(page.tree(), match);
    return {
      find,
      text: () => DOMText(page.tree()),
      button: (text: string) => find((node) => node.tag === "button" && DOMText(node) === text),
      storage,
      location: installed.fake.location,
      clipboard,
      reconfirm() {
        confirmation.set({ revision: publicSessionPrimaryRevision() });
      },
      dispose() {
        page.dispose();
        flush();
        restoreEnv();
      },
    };
  } catch (error) {
    if (before === undefined) Reflect.deleteProperty(globalThis, "document");
    else Object.defineProperty(globalThis, "document", before);
    if (previousNavigator === undefined) Reflect.deleteProperty(globalThis, "navigator");
    else Object.defineProperty(globalThis, "navigator", previousNavigator);
    installed.restore();
    throw error;
  }
}

function write(request: { readonly init: RequestInit | undefined }): Record<string, unknown> {
  const body = request.init?.body;
  if (typeof body !== "string") throw new Error("缺少写入正文");
  return JSON.parse(body);
}

test("none 签发后读取 active，并只把预约码留在页面内存", async () => {
  let current: unknown = { state: "none" };
  const transport = fakeFetch((request) => {
    if (request.url.pathname === OWNED) {
      return response(
        listing("awaiting_deposit", { version: 3, allowed_actions: ["issue_reservation"] }),
      );
    }
    if (request.url.pathname === INSTRUCTIONS) return response(current);
    if (request.url.pathname === RESERVATIONS) {
      const body = write(request);
      expect(body.command_id).toMatch(
        /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/u,
      );
      expect(body.expected_version).toBe(3);
      current = active();
      return Response.json(
        {
          code: "created",
          message: "",
          data: {
            schema_version: 2,
            operation: "issue_reservation",
            disposition: "reservation_issued",
            command_id: body.command_id,
            listing_id: LISTING_A,
            listing_version: 4,
            state: "awaiting_deposit",
            reservation_id: RESERVATION,
            expires_at: "2099-01-01T00:00:00Z",
          },
        },
        { status: 201 },
      );
    }
    throw new Error(`未期望请求 ${request.url.pathname}`);
  });
  const page = await mount();
  try {
    await settle();
    const issue = page.button("Create delivery instructions");
    expect(issue).not.toBeNull();
    controlEvent(issue, "onClick");
    await settle();
    expect(page.text()).toContain(CODE);
    expect(page.text()).toContain("FixtureBot");
    expect(page.text()).toContain("consign");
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
  } finally {
    page.dispose();
    transport.restore();
  }
});

test("过期后刷新回到 none，不再显示旧预约码", async () => {
  let current: unknown = active("2000-01-01T00:00:00Z");
  const transport = fakeFetch((request) => {
    if (request.url.pathname === OWNED) {
      return response(
        listing("awaiting_deposit", { version: 3, allowed_actions: ["issue_reservation"] }),
      );
    }
    if (request.url.pathname === INSTRUCTIONS) return response(current);
    throw new Error(`未期望请求 ${request.url.pathname}`);
  });
  const page = await mount();
  try {
    await settle();
    expect(page.text()).toContain("The deadline for sending the equipment has passed.");
    current = { state: "none" };
    controlEvent(page.button("Refresh instructions"), "onClick");
    await settle();
    expect(page.text()).toContain("No active delivery reservation.");
    expect(page.text().includes(CODE)).toBe(false);
  } finally {
    page.dispose();
    transport.restore();
  }
});

test("outcome_unknown 保留同一命令与正文，只允许原样重送", async () => {
  let current: unknown = { state: "none" };
  let writes = 0;
  const bodies: string[] = [];
  const transport = fakeFetch((request) => {
    if (request.url.pathname === OWNED) {
      return response(
        listing("awaiting_deposit", { version: 3, allowed_actions: ["issue_reservation"] }),
      );
    }
    if (request.url.pathname === INSTRUCTIONS) return response(current);
    // 重送前先查原回执：查不到才原样重送。
    if (request.url.pathname.startsWith(RECEIPT_V2_PATH)) return failure(404, "command_not_found");
    if (request.url.pathname === RESERVATIONS) {
      writes += 1;
      bodies.push(String(request.init?.body));
      if (writes === 1) return failure(503, "outcome_unknown");
      current = active();
      const body = write(request);
      return Response.json(
        {
          code: "created",
          message: "",
          data: {
            schema_version: 2,
            operation: "issue_reservation",
            disposition: "reservation_issued",
            command_id: body.command_id,
            listing_id: LISTING_A,
            listing_version: 4,
            state: "awaiting_deposit",
            reservation_id: RESERVATION,
            expires_at: "2099-01-01T00:00:00Z",
          },
        },
        { status: 201 },
      );
    }
    throw new Error(`未期望请求 ${request.url.pathname}`);
  });
  const page = await mount();
  try {
    await settle();
    controlEvent(page.button("Create delivery instructions"), "onClick");
    await settle();
    expect(page.text()).toContain("Checking the result of your last submission");
    const retry = page.button("Retry original request");
    expect(retry).not.toBeNull();
    controlEvent(retry, "onClick");
    await settle();
    expect(writes).toBe(2);
    expect(bodies[1]).toBe(bodies[0]);
    expect(page.text()).toContain(CODE);
    expect(page.storage.get(`hv.consignment.pending.${ALICE.user_id}`)).toBe("null");
  } finally {
    page.dispose();
    transport.restore();
  }
});

test("非可信 5xx 仍只允许原命令原样重送", async () => {
  let current: unknown = { state: "none" };
  let writes = 0;
  const bodies: string[] = [];
  const transport = fakeFetch((request) => {
    if (request.url.pathname === OWNED) {
      return response(
        listing("awaiting_deposit", { version: 3, allowed_actions: ["issue_reservation"] }),
      );
    }
    if (request.url.pathname === INSTRUCTIONS) return response(current);
    if (request.url.pathname.startsWith(RECEIPT_V2_PATH)) return failure(404, "command_not_found");
    if (request.url.pathname === RESERVATIONS) {
      writes += 1;
      bodies.push(String(request.init?.body));
      if (writes === 1) return failure(500, "unknown_error");
      current = active();
      const body = write(request);
      return Response.json(
        {
          code: "created",
          message: "",
          data: {
            schema_version: 2,
            operation: "issue_reservation",
            disposition: "reservation_issued",
            command_id: body.command_id,
            listing_id: LISTING_A,
            listing_version: 4,
            state: "awaiting_deposit",
            reservation_id: RESERVATION,
            expires_at: "2099-01-01T00:00:00Z",
          },
        },
        { status: 201 },
      );
    }
    throw new Error(`未期望请求 ${request.url.pathname}`);
  });
  const page = await mount();
  try {
    await settle();
    controlEvent(page.button("Create delivery instructions"), "onClick");
    await settle();
    expect(page.text()).toContain("Retry original request");
    controlEvent(page.button("Retry original request"), "onClick");
    await settle();
    expect(writes).toBe(2);
    expect(bodies[1]).toBe(bodies[0]);
    expect(page.text()).toContain(CODE);
  } finally {
    page.dispose();
    transport.restore();
  }
});

test("可信 mail_unavailable 结束首次提交，不保留伪未决", async () => {
  const transport = fakeFetch((request) => {
    if (request.url.pathname === OWNED) {
      return response(
        listing("awaiting_deposit", { version: 3, allowed_actions: ["issue_reservation"] }),
      );
    }
    if (request.url.pathname === INSTRUCTIONS) return response({ state: "none" });
    if (request.url.pathname === RESERVATIONS) return failure(503, "mail_unavailable");
    throw new Error(`未期望请求 ${request.url.pathname}`);
  });
  const page = await mount();
  try {
    await settle();
    controlEvent(page.button("Create delivery instructions"), "onClick");
    await settle();
    expect(page.text()).toContain("The mail account cannot accept consignments right now.");
    expect(page.storage.get(`hv.consignment.pending.${ALICE.user_id}`)).toBe("null");
    expect(page.button("Retry original request")).toBeNull();
  } finally {
    page.dispose();
    transport.restore();
  }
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
  let writes = 0;
  const bodies: string[] = [];
  const transport = fakeFetch((request) => {
    if (request.url.pathname === OWNED) {
      return response(
        listing("awaiting_deposit", { version: 3, allowed_actions: ["issue_reservation"] }),
      );
    }
    if (request.url.pathname === INSTRUCTIONS) return response(current);
    if (request.url.pathname.startsWith(RECEIPT_V2_PATH)) return failure(404, "command_not_found");
    if (request.url.pathname === RESERVATIONS) {
      writes += 1;
      bodies.push(String(request.init?.body));
      if (writes === 1) return failure(503, "outcome_unknown");
      if (writes === 2) return failure(429, "rate_limited");
      if (writes === 3) return failure(409, "session_changed");
      current = active();
      const body = write(request);
      return Response.json(
        {
          code: "created",
          message: "",
          data: {
            schema_version: 2,
            operation: "issue_reservation",
            disposition: "reservation_issued",
            command_id: body.command_id,
            listing_id: LISTING_A,
            listing_version: 4,
            state: "awaiting_deposit",
            reservation_id: RESERVATION,
            expires_at: "2099-01-01T00:00:00Z",
          },
        },
        { status: 201 },
      );
    }
    throw new Error(`未期望请求 ${request.url.pathname}`);
  });
  const page = await mount();
  try {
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
    expect(writes).toBe(4);
    expect(new Set(bodies).size).toBe(1);
    expect(page.storage.get(pendingKey)).toBe("null");
    expect(page.text()).toContain(CODE);
  } finally {
    page.dispose();
    transport.restore();
  }
});

test("allowed_actions 不含 issue_reservation 时不渲染签发或重签按钮", async () => {
  let current: unknown = { state: "none" };
  const transport = fakeFetch((request) => {
    if (request.url.pathname === OWNED) {
      return response(listing("awaiting_deposit", { version: 3, allowed_actions: [] }));
    }
    if (request.url.pathname === INSTRUCTIONS) return response(current);
    throw new Error(`未期望请求 ${request.url.pathname}`);
  });
  const page = await mount();
  try {
    await settle();
    expect(page.button("Create delivery instructions")).toBeNull();
    current = active();
    window.dispatchEvent(new Event("focus"));
    await settle();
    expect(page.text()).toContain(CODE);
    expect(page.button("Issue a new reservation")).toBeNull();
  } finally {
    page.dispose();
    transport.restore();
  }
});

test("活跃指引订阅 SecondTickerContext 与 estimatedNow：到点后无需刷新即切换为已过期", async () => {
  jest.useFakeTimers();
  onTestFinished(() => jest.useRealTimers());
  const start = Date.parse("2026-11-20T00:00:00Z");
  jest.setSystemTime(start);
  const expiresAt = "2026-11-20T00:00:02Z";
  const transport = fakeFetch((request) => {
    if (request.url.pathname === OWNED) {
      return response(
        listing("awaiting_deposit", { version: 3, allowed_actions: ["issue_reservation"] }),
      );
    }
    if (request.url.pathname === INSTRUCTIONS) return response(active(expiresAt));
    throw new Error(`未期望请求 ${request.url.pathname}`);
  });
  const page = await mount();
  try {
    await settle();
    expect(page.text()).toContain(CODE);
    jest.advanceTimersByTime(2_000);
    await settle();
    expect(page.text()).toContain("The deadline for sending the equipment has passed.");
    expect(page.text().includes(CODE)).toBe(false);
  } finally {
    page.dispose();
    transport.restore();
  }
});

test("窗口恢复焦点后台刷新不清空已显示的寄件指引", async () => {
  const deferred = Promise.withResolvers<Response>();
  let reads = 0;
  const transport = fakeFetch((request) => {
    if (request.url.pathname === OWNED) {
      return response(
        listing("awaiting_deposit", { version: 3, allowed_actions: ["issue_reservation"] }),
      );
    }
    if (request.url.pathname === INSTRUCTIONS) {
      reads += 1;
      return reads === 1 ? response(active()) : deferred.promise;
    }
    throw new Error(`未期望请求 ${request.url.pathname}`);
  });
  const page = await mount();
  try {
    await settle();
    expect(page.text()).toContain(CODE);
    window.dispatchEvent(new Event("focus"));
    await settle();
    expect(reads).toBe(2);
    expect(page.text()).toContain(CODE);
    deferred.resolve(response({ state: "none" }));
    await settle();
    expect(page.text()).toContain("No active delivery reservation.");
  } finally {
    deferred.resolve(response({ state: "none" }));
    page.dispose();
    transport.restore();
  }
});
