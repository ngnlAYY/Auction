// 将实际 Markdown 表格组件挂载到可改变横向尺寸的 DOM 替身。

import { expect, test } from "bun:test";
import { createRoot, For, flush, Match, Switch } from "solid-js";

import { cleanupAfterTest, stubGlobal } from "../../../testing/cleanup-fixture";
import { parseBlocks } from "./blocks";
import { MarkdownBlockView } from "./render";

type FixtureProps = Record<string, unknown>;

test("只有正在横向滚动的 Markdown 表格容器可聚焦并拥有名称", () => {
  const attributes = new Map<string, string>();
  const wrapper = {
    clientWidth: 250,
    scrollWidth: 250,
    firstElementChild: {},
    setAttribute(name: string, value: string) {
      attributes.set(name, value);
    },
    removeAttribute(name: string) {
      attributes.delete(name);
    },
  };
  let overflowX = "auto";
  const window = Object.assign(new EventTarget(), { getComputedStyle: () => ({ overflowX }) });
  const globals = {
    window,
    ResizeObserver: undefined,
    jsx(tag: unknown, props: FixtureProps | null, ...children: unknown[]) {
      if (tag === Match) return { when: props?.when, child: children[0] };
      if (tag === Switch) {
        for (const match of children as { when: unknown; child: unknown }[]) {
          if (match.when && typeof match.child === "function") return match.child(() => match.when);
        }
        return null;
      }
      if (tag === For) return null;
      if (typeof tag === "function") return tag(props ?? {});
      if (tag === "div" && props?.class === "shared-markdown__table-wrap") {
        if (typeof props.ref === "function") props.ref(wrapper);
        for (const name of ["tabindex", "role", "aria-label"]) {
          if (props[name] !== undefined) wrapper.setAttribute(name, String(props[name]));
        }
      }
      return null;
    },
  };
  for (const [key, value] of Object.entries(globals)) {
    stubGlobal(key, value);
  }
  const block = parseBlocks("| **Item** | Amount |\n| --- | --- |\n| Long plain text | 10 |")[0];
  if (block?.kind !== "table") throw new Error("缺少 Markdown 表格");
  const dispose = createRoot((dispose) => {
    MarkdownBlockView({ block });
    return dispose;
  });
  cleanupAfterTest(dispose);
  flush();
  expect(attributes.size).toBe(0);

  wrapper.scrollWidth = 340;
  window.dispatchEvent(new Event("resize"));
  flush();
  expect(attributes.get("tabindex")).toBe("0");
  expect(attributes.get("role")).toBe("region");
  expect(attributes.get("aria-label")).toBe("Item, Amount");

  overflowX = "clip";
  window.dispatchEvent(new Event("resize"));
  flush();
  expect(attributes.size).toBe(0);
});

test("行内代码开头的行与表格后的块起始行不被代码块或表格吞掉", () => {
  expect(parseBlocks("```foo```\n\n## 标题").map((block) => block.kind)).toEqual([
    "paragraph",
    "heading",
  ]);
  expect(
    parseBlocks("| a | b |\n| - | :-: |\n| 1 | 2 |\n- 项目 | 说明").map((block) => block.kind),
  ).toEqual(["table", "unordered_list"]);
  expect(parseBlocks("a | b\n::: | :::")[0]?.kind).toBe("paragraph");
});

test.each(["***x", "a ~~~x", "[a](x [b](https://ok", "snake_case_name"])(
  "没有有效闭合符的 %s 按纯文本保留",
  (source) => {
    expect(parseBlocks(source)).toEqual([
      { kind: "paragraph", nodes: [{ kind: "text", value: source }] },
    ]);
  },
);
