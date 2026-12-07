// Public 论坛同步页在 Preview 阶段展示已发布主题及尚未建帖等待状态的渲染测试。

import { expect, test } from "bun:test";
import type { CurrentAuctionItemResponse } from "@auction/contracts/dto/public/catalog/auction";
import { createPageVisibility } from "@auction/web-shared/platform/visibility";
import { createCell } from "@auction/web-shared/reactive/cell";
import { createTaskResource } from "@auction/web-shared/reactive/resource";
import { ok } from "@auction/web-shared/result";
import { RouterContext } from "@auction/web-shared/router";
import { installFakeWindow } from "@auction/web-shared/router/test-window";
import { buildBundle } from "@auction/web-shared/ui/i18n/resource";
import { createLocaleSession, LocaleSessionContext } from "@auction/web-shared/ui/i18n/session";
import { children, createComponent, createEffect, createRoot, flush, untrack } from "solid-js";

import { solidRenderer } from "../../../tooling/test-solid-render";
import { PublicRefreshGenerationContext } from "./board/refresh";
import { PublicContentLoadingContext } from "./loading";
import {
  CurrentAuctionContext,
  PageVisibilityContext,
  SelectedWorldContext,
  WorldSwitchContext,
} from "./shell/contexts";

export { createEffect as effect, createMemo as memo } from "solid-js";
export { createComponent };

class TestElement {
  readonly nodes: (() => unknown)[] = [];

  constructor(
    readonly tag: string,
    readonly attributes: Record<string, unknown>,
  ) {}
}

export function createElement(tag: string): TestElement {
  return new TestElement(tag, {});
}

export function createTextNode(value: string): () => string {
  return () => value;
}

export function setProp(node: TestElement, name: string, value: unknown): void {
  if (name === "classList" && typeof value === "object" && value !== null) {
    const active = Object.entries(value)
      .filter(([, enabled]) => Boolean(enabled))
      .map(([className]) => className);
    node.attributes.classList = active.join(" ");
    return;
  }
  node.attributes[name] = value;
}

export function insertNode(parent: TestElement, node: unknown): void {
  parent.nodes.push(() => node);
}

export function insert(parent: TestElement, accessor: unknown): void {
  const slot: { value: unknown } = { value: null };
  parent.nodes.push(() => slot.value);
  if (typeof accessor === "function") {
    const read = accessor as () => unknown;
    createEffect(read, (value) => {
      slot.value = value;
    });
  } else {
    slot.value = accessor;
  }
}

function flatten(node: unknown): unknown[] {
  if (node == null || typeof node === "boolean") return [];
  if (typeof node === "function") return flatten(untrack(() => node()));
  if (Array.isArray(node)) return node.flatMap(flatten);
  return [node];
}

function collectElements(root: unknown): TestElement[] {
  const found: TestElement[] = [];
  for (const item of flatten(root)) {
    if (item instanceof TestElement) {
      found.push(item);
      for (const child of item.nodes) {
        found.push(...collectElements(child));
      }
    }
  }
  return found;
}

function renderText(node: unknown): string {
  return flatten(node)
    .map((item) => {
      if (typeof item === "string" || typeof item === "number") return String(item);
      if (item instanceof TestElement) return item.nodes.map(renderText).join("");
      return "";
    })
    .join("");
}

const loadForum = solidRenderer({
  namespace: "public-forum-surface-test",
  root: import.meta.dir,
  runtime: import.meta.path,
  sources: ["./forum.tsx", "./board/world.tsx"],
});

const PREVIEW_AUCTION: CurrentAuctionItemResponse = {
  id: "00000000-0000-4000-8000-000000000701",
  world: "main",
  number: 42,
  status: "preview",
  opens_at: "2026-12-07T00:00:00Z",
  scheduled_ends_at: null,
  presentation_mode: "preview",
  bidding_open: false,
  preview_revision: 1,
  proxy_default_mode: "fast",
};

function okJson(data: unknown): Response {
  return Response.json({ code: "ok", message: "ok", data });
}

function errorJson(status: number, code: string): Response {
  return Response.json({ code, message: code, data: null, request_id: null }, { status });
}

async function settle(): Promise<void> {
  for (let round = 0; round < 32; round += 1) {
    flush();
    await Promise.resolve();
  }
  flush();
}

async function mountForumPage(handle: (path: string) => Response) {
  const installed = installFakeWindow("/forum");
  const doc = Object.assign(new EventTarget(), { hidden: false });
  const prevDoc = Object.getOwnPropertyDescriptor(globalThis, "document");
  Object.defineProperty(globalThis, "document", {
    configurable: true,
    writable: true,
    value: doc,
  });

  const paths: string[] = [];
  const oldFetch = globalThis.fetch;
  globalThis.fetch = Object.assign(
    async (input: RequestInfo | URL) => {
      const url = new URL(input.toString(), "https://auction.test");
      paths.push(url.pathname);
      return handle(url.pathname);
    },
    { preconnect: oldFetch.preconnect },
  );

  const enText = await Bun.file(`${import.meta.dir}/../../i18n/en.ftl`).text();
  const bundle = buildBundle("en", enText, "en", null);
  if (!bundle.ok) throw new Error("测试译文加载失败");
  const forumModule: typeof import("./forum") = await loadForum("./forum.tsx");
  const { page } = forumModule;

  let mountedTree: () => unknown = () => [];
  const dispose = createRoot((stop) => {
    const locale = createLocaleSession(bundle.value, "en");
    const tree = children(() =>
      createComponent(LocaleSessionContext, {
        value: locale,
        get children() {
          return createComponent(RouterContext, {
            value: {
              current: () => ({ kind: "matched", name: "Forum", params: {}, query: {} }),
              currentLocationString: () => "/forum",
              currentEntryKey: () => "forum-test",
              push() {},
              replace() {},
              goBack() {},
              restoreScrollAfterCommit() {},
            },
            get children() {
              return createComponent(WorldSwitchContext, {
                value: {
                  options: () => [{ value: "main", disabled: false }],
                  current: () => "main",
                  choose() {},
                  selectable: () => false,
                },
                get children() {
                  return createComponent(SelectedWorldContext, {
                    value: createCell("main"),
                    get children() {
                      return createComponent(PublicContentLoadingContext, {
                        value: createCell<ReadonlySet<number>>(new Set()),
                        get children() {
                          return createComponent(PublicRefreshGenerationContext, {
                            value: createCell(0),
                            get children() {
                              return createComponent(PageVisibilityContext, {
                                value: createPageVisibility(),
                                get children() {
                                  return createComponent(CurrentAuctionContext, {
                                    value: createTaskResource(
                                      () => PREVIEW_AUCTION,
                                      async (auction) => [auction.world, ok(auction)] as const,
                                    ),
                                    get children() {
                                      return createComponent(page, {});
                                    },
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
              });
            },
          });
        },
      }),
    );
    createEffect(
      () => renderText(tree()),
      () => {},
    );
    flush();
    mountedTree = tree;
    return stop;
  });

  await settle();
  return {
    paths,
    text: () => untrack(() => renderText(mountedTree())),
    elements: () => untrack(() => collectElements(mountedTree())),
    cleanup() {
      dispose();
      globalThis.fetch = oldFetch;
      if (prevDoc === undefined) Reflect.deleteProperty(globalThis, "document");
      else Object.defineProperty(globalThis, "document", prevDoc);
      installed.restore();
    },
  };
}

test("Preview 场次已生成论坛帖子时直接展示同步状态与论坛链接", async () => {
  const threadUrl = "https://forums.e-hentai.org/index.php?showtopic=305001";
  const view = await mountForumPage((pathname) => {
    if (pathname === "/api/v1/forum/sync-status") return okJson({ enabled: true });
    if (pathname === `/api/v1/auctions/${PREVIEW_AUCTION.id}/forum`) {
      return okJson({
        auction_id: PREVIEW_AUCTION.id,
        status: "published",
        source_revision: 2,
        thread_url: threadUrl,
        title: "[Auction] Main Equipment Auction - Session 042 (Preview)",
        body: "catalog",
        content_revision: 1,
        processed_through_post_number: 2,
        content_synced_at: "2026-12-06T17:00:00Z",
        content_last_success_at: "2026-12-06T17:00:00Z",
        content_last_error_at: null,
        content_last_error_code: null,
        updated_at: "2026-12-06T17:00:00Z",
      });
    }
    return errorJson(404, "not_found");
  });
  try {
    expect(view.paths).toContain("/api/v1/forum/sync-status");
    expect(view.paths).toContain(`/api/v1/auctions/${PREVIEW_AUCTION.id}/forum`);
    expect(view.text()).toContain("Forum auction thread has been synchronized.");
    expect(view.text()).not.toContain("Forum synchronization has not started.");
    const link = view.elements().find((node) => node.tag === "a");
    expect(link?.attributes.href).toBe(threadUrl);
  } finally {
    view.cleanup();
  }
});

test("Preview 场次尚未建帖（404）时显示等待提示而非错误告警", async () => {
  const view = await mountForumPage((pathname) => {
    if (pathname === "/api/v1/forum/sync-status") return okJson({ enabled: true });
    return errorJson(404, "not_found");
  });
  try {
    expect(view.paths).toContain(`/api/v1/auctions/${PREVIEW_AUCTION.id}/forum`);
    expect(view.text()).toContain("Forum synchronization has not started.");
    expect(view.text()).toContain(
      "The forum thread becomes available once the current auction enters preview.",
    );
    expect(view.text()).not.toContain("The forum projection could not be read.");
    const alerts = view.elements().filter((node) => node.attributes.role === "alert");
    expect(alerts).toEqual([]);
  } finally {
    view.cleanup();
  }
});
