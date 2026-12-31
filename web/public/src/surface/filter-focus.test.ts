// 清除筛选后的焦点目标选择：取候选里第一个可见的控件。

import { expect, test } from "bun:test";
import { stubGlobal } from "@auction/web-shared/testing/cleanup-fixture";
import {
  CATEGORY_FILTER_FOCUS_IDS,
  firstVisibleFilterId,
  useClearFiltersWithFocus,
} from "./filter-focus";
import { mountReadPage } from "./pagination/browser-fixture";

test("取第一个可见的候选，全部不可见时不聚焦", () => {
  const [desktop, mobile] = CATEGORY_FILTER_FOCUS_IDS;
  if (desktop === undefined || mobile === undefined) throw new Error("缺少分类候选");
  expect(firstVisibleFilterId([desktop, mobile], () => true)).toBe(desktop);
  // 手机布局：桌面分类条被 CSS 隐藏，焦点交给分类开关。
  expect(firstVisibleFilterId([desktop, mobile], (id) => id === mobile)).toBe(mobile);
  expect(firstVisibleFilterId([desktop, mobile], () => false)).toBeNull();
  expect(firstVisibleFilterId([], () => true)).toBeNull();
});

test("包装后的清除动作先执行清除，目标缺失时不报错", async () => {
  let cleared = 0;
  let handler: (() => void) | null = null;
  mountReadPage("/", () => {
    handler = useClearFiltersWithFocus(["no-such-filter-control"], () => {
      cleared += 1;
    });
  });
  if (handler === null) throw new Error("未创建清除处理器");
  (handler as () => void)();
  expect(cleared).toBe(1);
  await new Promise((resolve) => setTimeout(resolve, 5));
});

interface FakeDocument {
  activeElement: unknown;
  body: object;
  getElementById: (elementId: string) => unknown;
}

/** 无 DOM 的最小替身：按 id 登记控件，focus() 写入 activeElement。 */
function installFakeDocument() {
  class FakeElement {
    readonly parentElement = null;
    readonly isConnected = true;
    /** 可见性被检查的次数：处理器每轮轮询检查一次。 */
    probes = 0;
    constructor(
      readonly id: string,
      private readonly doc: FakeDocument,
    ) {}
    getClientRects() {
      this.probes += 1;
      return [{}];
    }
    focus() {
      this.doc.activeElement = this;
    }
  }
  stubGlobal("HTMLElement", FakeElement);
  const doc: FakeDocument = {
    activeElement: null,
    body: {},
    getElementById: (elementId) => (elementId === "focus-test-target" ? target : null),
  };
  doc.activeElement = doc.body;
  const target = new FakeElement("focus-test-target", doc);
  const trigger = new FakeElement("trigger", doc);
  const other = new FakeElement("other", doc);
  stubGlobal("document", doc);
  return { doc, target, trigger, other };
}

test("清除后触发按钮被卸载时，焦点交给第一个筛选控件", async () => {
  const { doc, target, trigger } = installFakeDocument();
  let handler: (() => void) | null = null;
  mountReadPage("/", () => {
    handler = useClearFiltersWithFocus(["focus-test-target"], () => {
      // 触发按钮随结果刷新卸载，焦点掉回 body。
      doc.activeElement = doc.body;
    });
  });
  if (handler === null) throw new Error("未创建清除处理器");
  trigger.focus();
  (handler as () => void)();
  await new Promise((resolve) => setTimeout(resolve, 20));
  expect(doc.activeElement).toBe(target);
});

test("用户已把焦点移到别处时不抢焦点", async () => {
  const { doc, other, trigger } = installFakeDocument();
  let handler: (() => void) | null = null;
  mountReadPage("/", () => {
    handler = useClearFiltersWithFocus(["focus-test-target"], () => other.focus());
  });
  if (handler === null) throw new Error("未创建清除处理器");
  trigger.focus();
  (handler as () => void)();
  await new Promise((resolve) => setTimeout(resolve, 20));
  expect(doc.activeElement).toBe(other);
});

test("筛选控件接手焦点后，用户点空白处不再被抢回", async () => {
  const { doc, target, trigger } = installFakeDocument();
  let handler: (() => void) | null = null;
  mountReadPage("/", () => {
    handler = useClearFiltersWithFocus(["focus-test-target"], () => {
      doc.activeElement = doc.body;
    });
  });
  if (handler === null) throw new Error("未创建清除处理器");
  const polled = async (rounds: number) => {
    while (target.probes < rounds) await new Promise((resolve) => setTimeout(resolve, 5));
  };
  trigger.focus();
  (handler as () => void)();
  // 第二轮轮询看到控件已持有焦点。
  await polled(2);
  expect(doc.activeElement).toBe(target);
  // 控件仍在文档中而焦点落到 body：是用户点了空白处，不是区域重新挂载。
  doc.activeElement = doc.body;
  await polled(3);
  await new Promise((resolve) => setTimeout(resolve, 0));
  expect(doc.activeElement).toBe(doc.body);
});
