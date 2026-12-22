// 公开寄售的离线响应、可控时钟与浏览器事件替身；挂载见 page-mount-fixture.ts。

import { spyOn } from "bun:test";
import type { ConsignmentStatus } from "@auction/contracts/dto/public/consignment/catalog";
import { stubFetch, stubGlobal } from "@auction/web-shared/testing/cleanup-fixture";
import { errorResponse, okResponse } from "@auction/web-shared/testing/envelope-fixture";
import { createComponent, type Element, flush } from "solid-js";

import type { TestElement } from "../catalog/command-scope-fixture.test";
import { PUBLIC_ROUTES } from "../router/route";
import { WorldSwitchContext } from "../shell/contexts";
import { DOMText, mountPublicPage, settle } from "./page-mount-fixture";

export const LISTING_A = "00000000-0000-4000-8000-0000000000a1";
export const LISTING_B = "00000000-0000-4000-8000-0000000000b2";
export const STATUS_PATH = "/api/v1/consignment/status";
export const LISTINGS_PATH = "/api/v1/consignment/listings";
const TIME = "2026-11-20T00:00:00Z";

export function status(enabled: boolean, ready = enabled): ConsignmentStatus {
  return {
    enabled,
    registration_ready: ready,
    registration_modes: ready ? ["direct", "consigned"] : [],
    registration_worlds: ready ? ["main", "isekai"] : [],
    fee_bps: 500,
    min_price: 1,
    max_price: 1_000_000_000,
    accepts_mail: false,
    purchasable: false,
  };
}

export function response(data: unknown): Response {
  return okResponse(data, { message: "ok" });
}

export function failure(http: number, code: string): Response {
  return errorResponse(http, code, "fake server message");
}

export interface RequestRecord {
  readonly url: URL;
  readonly init: RequestInit | undefined;
}

/** 记录请求并按 handle 应答；用例结束后自动还原 fetch，restore 可提前还原。 */
export function fakeFetch(handle: (request: RequestRecord) => Response | Promise<Response>) {
  const requests: RequestRecord[] = [];
  const restore = stubFetch((input, init) => {
    const request = { url: new URL(input.toString(), "https://auction.test"), init };
    requests.push(request);
    return handle(request);
  });
  return { requests, restore };
}

/** 读取响应头即抛异常：请求已交给 fetch，异常发生在观测阶段。 */
export function throwingHeaders(reply: Response): Response {
  Object.defineProperty(reply, "headers", {
    get() {
      throw new Error("响应头观测失败");
    },
  });
  return reply;
}

/** 在 `run` 期间让 JSON 序列化抛异常，模拟请求体构造失败。 */
export async function withStringifyFailure<T>(run: () => Promise<T>): Promise<T> {
  const stringify = spyOn(JSON, "stringify").mockImplementation(() => {
    throw new Error("请求体序列化失败");
  });
  try {
    return await run();
  } finally {
    stringify.mockRestore();
  }
}

export function fakeClock() {
  let now = 0;
  let nextId = 0;
  const pending = new Map<number, { at: number; callback: () => void }>();
  const restoreTimeout = stubGlobal("setTimeout", (callback: () => void, delay = 0) => {
    nextId += 1;
    pending.set(nextId, { at: now + delay, callback });
    return nextId;
  });
  const restoreClear = stubGlobal("clearTimeout", (timerId: number) => pending.delete(timerId));
  return {
    async advance(millis: number) {
      const until = now + millis;
      for (;;) {
        const next = [...pending]
          .filter(([, timer]) => timer.at <= until)
          .sort((left, right) => left[1].at - right[1].at)[0];
        if (next === undefined) break;
        const [timerId, timer] = next;
        pending.delete(timerId);
        now = timer.at;
        timer.callback();
        await settle();
      }
      now = until;
    },
    activeIn(millis: number) {
      return [...pending.values()].filter((timer) => timer.at - now === millis).length;
    },
    restore() {
      restoreTimeout();
      restoreClear();
    },
  };
}

export function mountConsignment(
  initialUrl: string,
  render: () => Element,
  authenticated = false,
  localStorageValues = new Map<string, string>(),
) {
  return mountPublicPage({
    url: initialUrl,
    render,
    routes: PUBLIC_ROUTES,
    commandOwner: false,
    user: authenticated
      ? {
          authenticated: true,
          username: "Fake Seller",
          user_id: "00000000-0000-4000-8000-000000000012",
          expires_at: TIME,
          absolute_expires_at: TIME,
        }
      : null,
    localStorage: localStorageValues,
    // 世界按钮组由外壳装配；寄售目录测试只需要它存在。
    wrap: (inner) =>
      createComponent(WorldSwitchContext, {
        value: {
          options: () => ["all", "main", "isekai"].map((value) => ({ value, disabled: false })),
          current: () => "all",
          choose() {},
          selectable: () => true,
        },
        get children() {
          return inner();
        },
      }),
  }).then((page) => ({
    ...page,
    historyWrites: page.writes,
    storage: localStorageValues,
    rejectWrites: page.fake.rejectWrites,
  }));
}

export { DOMText, settle };

export function controlEvent(
  node: TestElement | null,
  name: string,
  value: string | boolean = "",
): void {
  const handler = node?.attributes[name];
  if (typeof handler !== "function") throw new Error(`未绑定测试事件 ${name}`);
  handler({ currentTarget: { value, checked: Boolean(value) }, button: 0, preventDefault() {} });
  flush();
}
