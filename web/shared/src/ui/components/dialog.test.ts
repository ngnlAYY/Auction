// 模态弹窗 Escape 关闭语义：CJK 输入法组合态（isComposing === true）与 busy 守卫。

import { expect, test } from "bun:test";

import { Dialog } from "./dialog";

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
