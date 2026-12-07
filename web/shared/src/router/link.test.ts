// Link 组件在无组件宿主的 DOM 事件上下文中处理悬停、聚焦与点击，不直接重跑懒 href getter。

import { expect, test } from "bun:test";
import { createEffect, createRoot, flush } from "solid-js";

import { createCell } from "../reactive/cell";
import { type Router, RouterContext, useRouter } from "./context";
import { Link } from "./link";

test("悬停、聚焦与点击事件在无宿主上下文触发时不重复求值依赖 useRouter 的懒 href getter", () => {
  const pushed: string[] = [];
  const preloaded: string[] = [];
  const location = createCell("/?page=1");
  const router: Router = {
    current: () => ({ kind: "matched", name: "Home", params: {}, query: {} }),
    currentLocationString: () => location(),
    currentEntryKey: () => "entry-1",
    push(href) {
      pushed.push(href);
    },
    replace() {},
    goBack() {},
    restoreScrollAfterCommit() {},
    preload(href) {
      preloaded.push(href);
    },
  };

  let capturedAnchor: Record<string, unknown> | null = null;
  const previousJsx = Object.getOwnPropertyDescriptor(globalThis, "jsx");
  Object.defineProperty(globalThis, "jsx", {
    configurable: true,
    value: (tag: unknown, props: Record<string, unknown> | null) => {
      if (typeof tag === "function") {
        return tag(props ?? {});
      }
      if (tag === "a") {
        capturedAnchor = props;
      }
      return null;
    },
  });

  let dispose: (() => void) | undefined;
  try {
    const newTabSignal = createCell(false);
    const onClickOnlySignal = createCell(false);

    dispose = createRoot((disposeRoot) => {
      const render: unknown = RouterContext({
        value: router,
        get children() {
          return Link({
            get href() {
              // 模拟 Solid 2.0 为 `<Link href={loginHrefForCurrentLocation()} />` 生成的懒 getter。
              const currentRouter = useRouter();
              const current = currentRouter.currentLocationString();
              return current === "/" ? "/login" : `/login?return_to=${encodeURIComponent(current)}`;
            },
            get newTab() {
              useRouter();
              return newTabSignal();
            },
            get onClickOnly() {
              useRouter();
              return onClickOnlySignal();
            },
          });
        },
      });
      // Solid 2.0 Context 提供方返回响应式读函数，须挂在 effect 中维持响应式订阅生命周期。
      createEffect(
        () => (typeof render === "function" ? (render as () => unknown)() : render),
        () => {},
      );
      return disposeRoot;
    });
    flush();

    if (capturedAnchor === null) {
      throw new Error("未渲染 <a> 节点");
    }
    const anchor = capturedAnchor as {
      href: string;
      onPointerEnter: () => void;
      onFocus: () => void;
      onClick: (event: MouseEvent) => void;
    };
    expect(anchor.href).toBe("/login?return_to=%2F%3Fpage%3D1");

    let prevented = false;
    const clickEvent = {
      altKey: false,
      ctrlKey: false,
      metaKey: false,
      shiftKey: false,
      button: 0,
      preventDefault() {
        prevented = true;
      },
    } as unknown as MouseEvent;

    // 离开 createRoot（无组件宿主）后触发悬停、聚焦与点击，不能抛出无宿主或缺少 Context 错误。
    anchor.onPointerEnter();
    anchor.onFocus();
    anchor.onClick(clickEvent);
    expect(prevented).toBe(true);
    expect(preloaded).toEqual([
      "/login?return_to=%2F%3Fpage%3D1",
      "/login?return_to=%2F%3Fpage%3D1",
    ]);
    expect(pushed).toEqual(["/login?return_to=%2F%3Fpage%3D1"]);

    // 路由位置变化并刷新后，事件应读取到更新后的 href。
    location.set("/");
    flush();
    anchor.onPointerEnter();
    expect(preloaded).toEqual([
      "/login?return_to=%2F%3Fpage%3D1",
      "/login?return_to=%2F%3Fpage%3D1",
      "/login",
    ]);
  } finally {
    dispose?.();
    if (previousJsx === undefined) {
      Reflect.deleteProperty(globalThis, "jsx");
    } else {
      Object.defineProperty(globalThis, "jsx", previousJsx);
    }
  }
});
