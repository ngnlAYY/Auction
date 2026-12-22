// 共享 Markdown 文档组件及其解析边界。

import type { JSX } from "@solidjs/web";
import { For } from "solid-js";

import { structuralEquals } from "../../../reactive/equality";
import { createRefMemo, createValueMemo } from "../../../reactive/memo";
import { rustLines } from "../../../text";
import { parseBlocks } from "./blocks";
import type { MarkdownBlock } from "./model";
import { MarkdownBlockView } from "./render";

/** 无外层容器的 Markdown 块组件的内容。 */
export interface MarkdownBlocksProps {
  readonly markdown: string;
}

/**
 * 渲染 Markdown 的块级节点，不添加外层容器；供页面自带文档容器的场景使用。
 * 只支持规则页实际使用的 Markdown/GFM 子集；文本节点由框架自动转义，链接只允许
 * HTTP(S)、站内相对路径、锚点和 mailto 目标，拒绝反斜杠与控制字符。
 * 单个链接标签/目标限 1/4 KiB，超限按文本处理；正文不因链接窗口限制而截断。
 */
export function MarkdownBlocks(props: MarkdownBlocksProps): JSX.Element {
  const source = createValueMemo(() => props.markdown);
  let previous: readonly MarkdownBlock[] = [];
  const blocks = createRefMemo((): readonly MarkdownBlock[] => {
    const parsed = parseBlocks(source());
    const reused = reuseUnchangedBlocks(previous, parsed);
    previous = reused;
    return reused;
  });
  return (
    <For each={blocks()} keyed={false}>
      {(block) => <MarkdownBlockView block={block()} />}
    </For>
  );
}

/** 复用前后缀中结构相同的块对象引用，使长文档编辑仅触发实际修改块的 DOM 更新。 */
function reuseUnchangedBlocks(
  previous: readonly MarkdownBlock[],
  next: MarkdownBlock[],
): readonly MarkdownBlock[] {
  if (previous.length === 0 || next.length === 0) {
    return next;
  }
  let prefix = 0;
  const limit = Math.min(previous.length, next.length);
  while (prefix < limit) {
    const prevBlock = previous[prefix];
    const nextBlock = next[prefix];
    if (
      prevBlock === undefined ||
      nextBlock === undefined ||
      !structuralEquals(prevBlock, nextBlock)
    ) {
      break;
    }
    next[prefix] = prevBlock;
    prefix += 1;
  }
  if (prefix === previous.length && prefix === next.length) {
    return previous;
  }
  let suffix = 0;
  const maxSuffix = Math.min(previous.length - prefix, next.length - prefix);
  while (suffix < maxSuffix) {
    const prevBlock = previous[previous.length - 1 - suffix];
    const nextBlock = next[next.length - 1 - suffix];
    if (
      prevBlock === undefined ||
      nextBlock === undefined ||
      !structuralEquals(prevBlock, nextBlock)
    ) {
      break;
    }
    next[next.length - 1 - suffix] = prevBlock;
    suffix += 1;
  }
  return next;
}

/** 移除正文首个一级标题（忽略其前的空行与缩进），避免页面标题与 Markdown 标题重复显示。 */
export function withoutLeadingTitle(markdown: string): string {
  const source = markdown.startsWith("\uFEFF") ? markdown.slice(1) : markdown;
  const lines = rustLines(source);
  // 与块解析一致：标题前的空行与缩进不影响识别。
  let titleIndex = 0;
  while (titleIndex < lines.length && (lines[titleIndex] ?? "").trim() === "") {
    titleIndex += 1;
  }
  const title = (lines[titleIndex] ?? "").trim();
  const isTitle = title.startsWith("#") && (title.charAt(1) === " " || title.charAt(1) === "\t");
  if (!isTitle) {
    return source;
  }
  // 保留 lines 的 CRLF 归一化与末尾换行处理，只跳过标题后的第一条空行。
  const rest = lines.slice(titleIndex + 1);
  if ((rest[0] ?? "").trim() === "") {
    rest.shift();
  }
  return rest.join("\n");
}
