// 模态弹窗的键盘焦点循环包含原生可聚焦的 `<summary>`。

import { expect, test } from "bun:test";
import { useDialogFocusTrap } from "@auction/web-shared/platform/a11y";
import { cleanupAfterTest } from "@auction/web-shared/testing/cleanup-fixture";
import { createRoot, flush } from "solid-js";

import { installDialogFocus } from "./dialog-focus-fixture";
import { createElement, type DomElement } from "./navigation-fixture";

test("末项是 summary 时，从它前面的控件按 Tab 不回绕，在它上面按 Tab 回到首项", () => {
  const dom = installDialogFocus();
  const dialog = createElement("div", { role: "dialog", "aria-modal": "true" });
  const close = createElement("button");
  const summary = createElement("summary");
  dom.attach((match, parent = dialog) => {
    const nodes: DomElement[] = parent === dialog ? [dialog, close, summary] : [parent];
    return nodes.find(match) ?? null;
  });
  createRoot((dispose) => {
    cleanupAfterTest(dispose);
    useDialogFocusTrap(false);
  });
  flush();

  dom.focus(close);
  expect(dom.keydown(close, "Tab")).toBe(false);
  dom.focus(summary);
  expect(dom.keydown(summary, "Tab")).toBe(true);
  expect(dom.activeElement()).toBe(close);
});
