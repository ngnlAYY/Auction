// 公开寄售页测试共用的挂载夹具：假窗口与文档、英文译文、会话与命令宿主上下文、可查询的渲染树。

import { SecondTickerContext, useSecondTicker } from "@auction/web-shared/platform/clock";
import { createCell } from "@auction/web-shared/reactive/cell";
import { ok } from "@auction/web-shared/result";
import { createRouter, RouterContext } from "@auction/web-shared/router";
import { installFakeWindow } from "@auction/web-shared/router/test-window";
import { cleanupAfterTest, stubGlobal } from "@auction/web-shared/testing/cleanup-fixture";
import { settleMicrotasks } from "@auction/web-shared/testing/settle-fixture";
import { buildBundle } from "@auction/web-shared/ui/i18n/resource";
import { createLocaleSession, LocaleSessionContext } from "@auction/web-shared/ui/i18n/session";
import { children, createComponent, createEffect, createRoot, type Element, flush } from "solid-js";

import type { PublicSession } from "../../api/session";
import { findElement, TestElement } from "../catalog/command-scope-fixture.test";
import {
  PublicCommandOwnerContext,
  type PublicSessionResource,
  PublicSessionResourceContext,
} from "../index";

// 首个用例要等 RouteOutlet 的懒加载页缓存和 createTaskResource 的微任务启动，
// 20 轮会在结果写入后的最终刷新前结束；后续用例命中页缓存只需一半左右。
export const settle = (): Promise<void> => settleMicrotasks(48);

export function DOMText(node: unknown): string {
  if (typeof node === "function") return DOMText(node());
  if (Array.isArray(node)) return node.map(DOMText).join("");
  if (node instanceof TestElement) {
    return node.tag === "#text" ? String(node.attributes.text) : node.nodes.map(DOMText).join("");
  }
  return typeof node === "string" || typeof node === "number" ? String(node) : "";
}

/** 内存存储替身。 */
export function storageOf(values: Map<string, string>) {
  return {
    getItem: (key: string) => values.get(key) ?? null,
    setItem: (key: string, value: string) => values.set(key, value),
    removeItem: (key: string) => values.delete(key),
  };
}

/** 在渲染树里提供秒级节拍上下文。 */
export function withSecondTicker(inner: () => Element): Element {
  return createComponent(SecondTickerContext, {
    value: useSecondTicker(),
    get children() {
      return inner();
    },
  });
}

/** 把真实的间隔计时器交给窗口替身。 */
export function nativeIntervals() {
  return {
    setInterval: globalThis.setInterval.bind(globalThis),
    clearInterval: globalThis.clearInterval.bind(globalThis),
  };
}

export interface PublicPageOptions {
  readonly url: string;
  readonly render: () => Element;
  /** 路由表，缺省为空：页面组件直接渲染，不经路由出口。 */
  readonly routes?: Parameters<typeof createRouter>[0]["routes"];
  /** 登录身份，缺省匿名。 */
  readonly user?: PublicSession | null;
  readonly localStorage?: Map<string, string>;
  readonly sessionStorage?: Map<string, string>;
  /** 合并进窗口替身的其他属性，如 isSecureContext、setInterval。 */
  readonly window?: object;
  /** 非空时替换 globalThis.navigator。 */
  readonly navigator?: object;
  /** 为 false 时不提供命令宿主上下文（读页夹具），缺省提供。 */
  readonly commandOwner?: boolean;
  /** 替换会话资源与命令宿主，用于接入真实外壳会话。 */
  readonly shell?:
    | {
        readonly session: PublicSessionResource;
        readonly commandOwner: () => string | null;
      }
    | undefined;
  /** 会话资源上的再确认快照；缺省为未要求。 */
  readonly confirmation?: () => { readonly revision: string | null } | null;
  /** 在会话与命令宿主之内再包一层上下文。 */
  readonly wrap?: (inner: () => Element) => Element;
}

/** 挂载一个公开页；窗口、文档与导航替身随页面释放，用例结束时自动还原。 */
export async function mountPublicPage(options: PublicPageOptions) {
  const ftl = await Bun.file(`${import.meta.dir}/../../../i18n/en.ftl`).text();
  const bundle = buildBundle("en", ftl, "en", null);
  if (!bundle.ok) throw new Error("页面夹具加载译文失败");
  const user = options.user ?? null;
  const installed = installFakeWindow(options.url);
  Object.assign(installed.fake, options.window);
  if (options.localStorage) {
    Object.assign(installed.fake, { localStorage: storageOf(options.localStorage) });
  }
  if (options.sessionStorage) {
    Object.assign(installed.fake, { sessionStorage: storageOf(options.sessionStorage) });
  }
  const doc = Object.assign(new EventTarget(), { hidden: false });
  const restores = [stubGlobal("document", doc), installed.restore];
  if (options.navigator) restores.push(stubGlobal("navigator", options.navigator));

  const session = createCell<ReturnType<PublicSessionResource>>(ok(user));
  const owner = createCell<string | null>(user?.user_id ?? null);
  const confirmation = options.confirmation ?? (() => ({ revision: null }));
  const authority: PublicSessionResource = Object.assign(session, {
    state: () => "ready" as const,
    restart() {},
    cancel() {},
    clear: () => session.set(undefined),
    confirmation,
  });
  const root = createRoot((dispose) => {
    const locale = createLocaleSession(bundle.value, "en");
    const router = createRouter({ routes: options.routes ?? [] });
    const inner = options.wrap ?? ((render: () => Element) => render());
    const tree = children(() =>
      createComponent(LocaleSessionContext, {
        value: locale,
        get children() {
          return createComponent(RouterContext, {
            value: router,
            get children() {
              return createComponent(PublicSessionResourceContext, {
                value: options.shell?.session ?? authority,
                get children() {
                  if (options.commandOwner === false) return inner(options.render);
                  return createComponent(PublicCommandOwnerContext, {
                    value: options.shell?.commandOwner ?? owner,
                    get children() {
                      return inner(options.render);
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
    return { dispose, router, tree };
  });
  const find = (match: (node: TestElement) => boolean) => findElement(root.tree(), match);
  let disposed = false;
  const page = {
    find,
    router: root.router,
    fake: installed.fake,
    location: installed.fake.location,
    writes: installed.fake.writes,
    text: () => DOMText(root.tree()),
    button: (text: string) => find((node) => node.tag === "button" && DOMText(node) === text),
    input: (type: string) => find((node) => node.tag === "input" && node.attributes.type === type),
    form: (text: string) => find((node) => node.tag === "form" && DOMText(node).includes(text)),
    focus: () => installed.fake.dispatchEvent(new Event("focus")),
    setHidden(hidden: boolean) {
      doc.hidden = hidden;
      doc.dispatchEvent(new Event("visibilitychange"));
    },
    back() {
      installed.fake.history.back();
      flush();
    },
    /** 同步导航，不等待异步页面加载。 */
    go(href: string) {
      root.router.push(href);
      flush();
    },
    async identify(identity: PublicSession | null) {
      owner.set(identity?.user_id ?? null);
      session.set(ok(identity));
      await settle();
    },
    dispose() {
      if (disposed) return;
      disposed = true;
      root.dispose();
      flush();
      for (const restore of restores.toReversed()) restore();
    },
  };
  cleanupAfterTest(page.dispose);
  return page;
}
