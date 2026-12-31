// 桌面分类条应用分类后随目录重读重新挂载时归还焦点；写入被拒时不留下还焦请求。

import { expect, test } from "bun:test";
import { type Cell, createCell } from "@auction/web-shared/reactive/cell";
import { cleanupAfterTest, stubGlobal } from "@auction/web-shared/testing/cleanup-fixture";
import { createRoot, flush } from "solid-js";

import { CategoryFilter, DESKTOP_CATEGORY_FIRST_ID } from "./desktop";

/** 挂载分类条并返回“全部”按钮的点击处理器。 */
function mountFilter(focusRequest: Cell<string | null>, onChange: () => boolean): () => void {
  let click: unknown;
  stubGlobal("jsx", (tag: unknown, props: Record<string, unknown> | null) => {
    if (tag === "button" && props?.id === DESKTOP_CATEGORY_FIRST_ID) click = props.onClick;
    return null;
  });
  createRoot((dispose) => {
    cleanupAfterTest(dispose);
    CategoryFilter({ active: "clo", focusRequest, onChange });
  });
  flush();
  if (typeof click !== "function") throw new Error("未挂载分类按钮");
  const handler = click;
  return () => {
    handler();
  };
}

function installFocusDocument() {
  class FakeElement {
    readonly parentElement = null;
    focus(): void {
      doc.activeElement = this;
    }
  }
  const body = new FakeElement();
  const target = new FakeElement();
  const other = new FakeElement();
  const doc: {
    activeElement: FakeElement;
    readonly body: FakeElement;
    readonly getElementById: (id: string) => FakeElement | null;
  } = {
    activeElement: body,
    body,
    getElementById: (id) => (id === DESKTOP_CATEGORY_FIRST_ID ? target : null),
  };
  stubGlobal("HTMLElement", FakeElement);
  stubGlobal("document", doc);
  return { doc, body, target, other };
}

test("应用分类后重新挂载的分类条归还焦点一次；焦点已在别处时放弃", () => {
  const { doc, target, other } = installFocusDocument();
  const request = createCell<string | null>(null);
  mountFilter(request, () => true)();
  mountFilter(request, () => true);
  expect(doc.activeElement).toBe(target);
  expect(request.peek()).toBeNull();

  mountFilter(request, () => true)();
  doc.activeElement = other;
  mountFilter(request, () => true);
  expect(doc.activeElement).toBe(other);
  expect(request.peek()).toBeNull();
});

test("分类写入被拒时撤销还焦请求，之后的无关挂载不抢焦点", () => {
  const { doc, body } = installFocusDocument();
  const request = createCell<string | null>(null);
  mountFilter(request, () => false)();
  expect(request.peek()).toBeNull();
  mountFilter(request, () => true);
  expect(doc.activeElement).toBe(body);
});
