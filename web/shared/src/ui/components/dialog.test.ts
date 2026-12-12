// 模态弹窗 Escape 关闭语义：CJK 输入法组合态（isComposing === true）与 busy 守卫。

import { expect, test } from "bun:test";
import { createContext, createEffect, createRoot, flush, useContext } from "solid-js";

import { createCell } from "../../reactive/cell";
import { Dialog, OverlayCloseButton } from "./dialog";

interface DivProps {
  readonly class?: string;
  readonly onKeyDown?: (event: {
    readonly key: string;
    readonly isComposing?: boolean;
    preventDefault: () => void;
    stopPropagation: () => void;
  }) => void;
}

function mountDialog(busy: boolean, onClose: () => void): DivProps {
  let rootProps: DivProps | null = null;
  const previous = Object.getOwnPropertyDescriptor(globalThis, "jsx");
  Object.defineProperty(globalThis, "jsx", {
    configurable: true,
    value(tag: unknown, props: DivProps | null) {
      if (tag === "div" && props?.class === "ui-dialog" && rootProps === null) {
        rootProps = props;
      }
      return null;
    },
  });
  try {
    Dialog({
      title: "Title",
      closeLabel: "Close",
      busy,
      onClose,
      children: null,
    });
  } finally {
    if (previous === undefined) Reflect.deleteProperty(globalThis, "jsx");
    else Object.defineProperty(globalThis, "jsx", previous);
  }
  if (rootProps === null) {
    throw new Error("未找到 ui-dialog 根节点");
  }
  return rootProps;
}

test("组合态（isComposing: true）按 Escape 不关闭弹窗且不拦截输入法事件", () => {
  let closed = 0;
  let prevented = 0;
  let stopped = 0;
  const root = mountDialog(false, () => {
    closed += 1;
  });

  root.onKeyDown?.({
    key: "Escape",
    isComposing: true,
    preventDefault: () => {
      prevented += 1;
    },
    stopPropagation: () => {
      stopped += 1;
    },
  });
  expect(closed).toBe(0);
  expect(prevented).toBe(0);
  expect(stopped).toBe(0);

  root.onKeyDown?.({
    key: "Escape",
    isComposing: false,
    preventDefault: () => {
      prevented += 1;
    },
    stopPropagation: () => {
      stopped += 1;
    },
  });
  expect(closed).toBe(1);
  expect(prevented).toBe(1);
  expect(stopped).toBe(1);
});

test("busy 为 true 时非组合态 Escape 拦截冒泡但不触发 onClose", () => {
  let closed = 0;
  let prevented = 0;
  let stopped = 0;
  const root = mountDialog(true, () => {
    closed += 1;
  });

  root.onKeyDown?.({
    key: "Escape",
    isComposing: false,
    preventDefault: () => {
      prevented += 1;
    },
    stopPropagation: () => {
      stopped += 1;
    },
  });
  expect(closed).toBe(0);
  expect(prevented).toBe(1);
  expect(stopped).toBe(1);
});

test("在无宿主上下文按 Escape 时不重新求值依赖 context 的懒 busy getter", () => {
  const BusyContext = createContext<() => boolean>();
  const busyCell = createCell(true);
  let busyGetterCalls = 0;
  let closed = 0;
  let rootProps: DivProps | null = null;
  const previous = Object.getOwnPropertyDescriptor(globalThis, "jsx");
  Object.defineProperty(globalThis, "jsx", {
    configurable: true,
    value(tag: unknown, props: DivProps | null) {
      if (tag === "div" && props?.class === "ui-dialog" && rootProps === null) {
        rootProps = props;
      }
      return null;
    },
  });

  let dispose: (() => void) | undefined;
  try {
    dispose = createRoot((disposeRoot) => {
      const render: unknown = BusyContext({
        value: busyCell,
        get children() {
          return Dialog({
            title: "Title",
            closeLabel: "Close",
            get busy() {
              busyGetterCalls += 1;
              return useContext(BusyContext)();
            },
            onClose() {
              closed += 1;
            },
            children: null,
          });
        },
      });
      createEffect(
        () => (typeof render === "function" ? (render as () => unknown)() : render),
        () => {},
      );
      return disposeRoot;
    });
    flush();

    if (rootProps === null) {
      throw new Error("未找到 ui-dialog 根节点");
    }
    const callsAfterMount = busyGetterCalls;
    const keydown = (rootProps as DivProps).onKeyDown;
    keydown?.({
      key: "Escape",
      isComposing: false,
      preventDefault: () => {},
      stopPropagation: () => {},
    });
    expect(closed).toBe(0);
    expect(busyGetterCalls).toBe(callsAfterMount);

    busyCell.set(false);
    flush();
    keydown?.({
      key: "Escape",
      isComposing: false,
      preventDefault: () => {},
      stopPropagation: () => {},
    });
    expect(closed).toBe(1);
  } finally {
    dispose?.();
    if (previous === undefined) Reflect.deleteProperty(globalThis, "jsx");
    else Object.defineProperty(globalThis, "jsx", previous);
  }
});

test("头部关闭按钮只显示图标，可访问名称取 closeLabel，避免与底部取消重复", () => {
  const closeButtons: { readonly label?: string; readonly extraClass?: string }[] = [];
  const buttons: { readonly "aria-label"?: string; readonly children?: unknown }[] = [];
  const previous = Object.getOwnPropertyDescriptor(globalThis, "jsx");
  Object.defineProperty(globalThis, "jsx", {
    configurable: true,
    value(
      tag: unknown,
      props: {
        readonly children?: unknown;
        readonly label?: string;
        readonly "aria-label"?: string;
      },
    ) {
      if (tag === OverlayCloseButton) closeButtons.push(props);
      if (tag === "button") buttons.push(props);
      return props.children ?? null;
    },
  });
  try {
    Dialog({ title: "Title", closeLabel: "Cancel", onClose: () => {}, children: null });
    expect(closeButtons).toHaveLength(1);
    // 关闭键是共享的 OverlayCloseButton，保留 ui-dialog__close 别名；名称取 closeLabel。
    expect(closeButtons[0]?.label).toBe("Cancel");
    expect(closeButtons[0]?.extraClass).toBe("ui-dialog__close");
    OverlayCloseButton({ label: "Cancel", onClose: () => {} });
  } finally {
    if (previous === undefined) Reflect.deleteProperty(globalThis, "jsx");
    else Object.defineProperty(globalThis, "jsx", previous);
  }
  expect(buttons).toHaveLength(1);
  expect(buttons[0]?.["aria-label"]).toBe("Cancel");
  // 按钮内容是 aria-hidden 的 SVG 图标，不再渲染 closeLabel 文本。
  expect(String(JSON.stringify(buttons[0]?.children ?? null))).not.toContain("Cancel");
});
