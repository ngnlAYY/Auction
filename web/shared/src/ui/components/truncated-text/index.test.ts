// TruncatedText 在无组件宿主的 DOM 事件上下文中处理悬停、聚焦与按键，不重跑依赖 context 的懒 getter。

import { expect, test } from "bun:test";
import { createContext, createEffect, createRoot, flush, untrack, useContext } from "solid-js";

import { createCell } from "../../../reactive/cell";
import { TruncatedText } from ".";
import { DocumentFixture, ElementFixture } from "./test-document";

test("悬停、聚焦、点击与键盘事件在无宿主上下文触发时不重复求值依赖 context 的懒 prop getter", () => {
  const dom = new DocumentFixture();
  const window = Object.assign(new EventTarget(), {
    document: dom,
    innerWidth: 800,
    innerHeight: 600,
    requestAnimationFrame: () => 0,
    cancelAnimationFrame: () => {},
    getComputedStyle: (element: ElementFixture) => element.overflow,
  });
  const globals = {
    document: dom,
    window,
    Node: ElementFixture,
    Element: ElementFixture,
    HTMLElement: ElementFixture,
    jsx: (tag: unknown, props: Record<string, unknown> | null) => {
      if (typeof tag === "function") {
        return tag(props ?? {});
      }
      if (tag === "span" && typeof props?.ref === "function") {
        triggerProps = props;
        trigger.setAttribute("id", String(props.id));
        dom.body.appendChild(trigger);
        props.ref(trigger);
      }
      return null;
    },
  };
  const previous = Object.keys(globals).map(
    (key) => [key, Object.getOwnPropertyDescriptor(globalThis, key)] as const,
  );
  for (const [key, value] of Object.entries(globals)) {
    Object.defineProperty(globalThis, key, { configurable: true, value });
  }

  const trigger = dom.createElement("span");
  let triggerProps: Record<string, unknown> | null = null;
  const ValueContext = createContext<() => string>();
  const textCell = createCell("initial-truncated-equipment-name");
  const focusableCell = createCell(true);
  let valueGetterCalls = 0;
  let focusableGetterCalls = 0;

  let dispose: (() => void) | undefined;
  try {
    dispose = createRoot((disposeRoot) => {
      const render: unknown = ValueContext({
        value: textCell,
        get children() {
          return untrack(() =>
            TruncatedText({
              get value() {
                valueGetterCalls += 1;
                return useContext(ValueContext)();
              },
              get focusable() {
                focusableGetterCalls += 1;
                useContext(ValueContext);
                return focusableCell();
              },
            }),
          );
        },
      });
      createEffect(
        () => (typeof render === "function" ? (render as () => unknown)() : render),
        () => {},
      );
      return disposeRoot;
    });
    flush();

    if (triggerProps === null) {
      throw new Error("未渲染 TruncatedText 触发节点");
    }
    const span = triggerProps as {
      "data-full-value": string;
      onMouseEnter: () => void;
      onFocus: () => void;
      onClick: (event: MouseEvent) => void;
      onKeyDown: (event: KeyboardEvent) => void;
    };
    expect(span["data-full-value"]).toBe("initial-truncated-equipment-name");
    const callsAfterMount = valueGetterCalls;
    const focusableCallsAfterMount = focusableGetterCalls;

    // 离开 createRoot（无组件宿主）后触发事件，不能重新进入依赖 useContext 的懒 getter。
    span.onMouseEnter();
    span.onFocus();
    span.onClick({ stopPropagation() {} } as unknown as MouseEvent);
    span.onKeyDown({
      key: "Enter",
      preventDefault() {},
      stopPropagation() {},
    } as unknown as KeyboardEvent);

    expect(valueGetterCalls).toBe(callsAfterMount);
    expect(focusableGetterCalls).toBe(focusableCallsAfterMount);

    // 信号更新经 flush 后，组件内部的响应式 memo/effect 仍会重新求值（且只在宿主内求值）。
    textCell.set("updated-truncated-equipment-name");
    flush();
    expect(valueGetterCalls).toBeGreaterThan(callsAfterMount);
    const callsAfterFlush = valueGetterCalls;
    span.onMouseEnter();
    expect(valueGetterCalls).toBe(callsAfterFlush);
  } finally {
    dispose?.();
    for (const [key, descriptor] of previous) {
      if (descriptor === undefined) Reflect.deleteProperty(globalThis, key);
      else Object.defineProperty(globalThis, key, descriptor);
    }
  }
});
