// Markdown 块级语法解析。

import { rustLines, rustTrim, rustTrimStart } from "../../../text";
import { isEscapedAt, parseInline } from "./inline";
import type { Inline, MarkdownBlock } from "./model";

const MAX_USIZE = 0xffff_ffff;
// 分隔单元格至少一个减号，两端可各带一个对齐冒号。
const TABLE_SEPARATOR_CELL = /^:?-+:?$/u;

interface FenceStart {
  readonly fence: string;
  readonly language: string | null;
}

interface OrderedItem {
  readonly start: number;
  readonly value: string;
}

/** 把 Markdown 解析为受支持的块级节点；不执行原始 HTML。 */
export function parseBlocks(markdown: string): MarkdownBlock[] {
  const source = markdown.startsWith("\uFEFF") ? markdown.slice(1) : markdown;
  const lines = rustLines(source);
  const blocks: MarkdownBlock[] = [];
  let index = 0;

  while (index < lines.length) {
    const line = lines[index];
    if (line === undefined) {
      break;
    }
    const trimmed = rustTrim(line);
    if (trimmed.length === 0) {
      index += 1;
      continue;
    }

    const fence = fenceStart(line);
    if (fence !== null) {
      const value: string[] = [];
      index += 1;
      while (index < lines.length) {
        const candidateLine = lines[index];
        if (candidateLine === undefined) {
          break;
        }
        // 结束围栏必须与开头同类、至多缩进三格且至少同长；短标记或带正文的行仍属于代码。
        if (isClosingFence(candidateLine, fence.fence)) {
          index += 1;
          break;
        }
        value.push(candidateLine);
        index += 1;
      }
      blocks.push({ kind: "code", language: fence.language, value: value.join("\n") });
      continue;
    }

    const heading = parseHeading(trimmed);
    if (heading !== null) {
      blocks.push({
        kind: "heading",
        level: heading.level,
        nodes: parseInline(heading.value),
      });
      index += 1;
      continue;
    }

    if (isRule(trimmed)) {
      blocks.push({ kind: "rule" });
      index += 1;
      continue;
    }

    const nextLine = lines[index + 1];
    if (trimmed.includes("|") && nextLine !== undefined) {
      const headerCells = splitTableRow(trimmed);
      if (isTableSeparator(rustTrim(nextLine), headerCells.length)) {
        const headers = headerCells.map(parseInline);
        index += 2;
        const rows: (readonly (readonly Inline[])[])[] = [];
        while (index < lines.length) {
          const rowLine = lines[index];
          if (rowLine === undefined) {
            break;
          }
          const row = rustTrim(rowLine);
          // 表格在空行或另一个块起始处结束；带 `|` 的标题、列表与引用不是数据行。
          if (row.length === 0 || !row.includes("|") || startsNonTableBlock(rowLine)) {
            break;
          }
          rows.push(splitTableRow(row).map(parseInline));
          index += 1;
        }
        blocks.push({ kind: "table", headers, rows });
        continue;
      }
    }

    if (trimmed.startsWith(">")) {
      const quote: string[] = [];
      while (index < lines.length) {
        const quoteLine = lines[index];
        if (quoteLine === undefined) {
          break;
        }
        const candidate = rustTrimStart(quoteLine);
        if (!candidate.startsWith(">")) {
          break;
        }
        const value = candidate.slice(1);
        quote.push(rustTrim(value.startsWith(" ") ? value.slice(1) : value));
        index += 1;
      }
      blocks.push({ kind: "quote", nodes: parseInline(quote.join("\n")) });
      continue;
    }

    if (unorderedItem(trimmed) !== null) {
      const items: (readonly Inline[])[] = [];
      while (index < lines.length) {
        const itemLine = lines[index];
        if (itemLine === undefined) {
          break;
        }
        const value = unorderedItem(rustTrim(itemLine));
        if (value === null) {
          break;
        }
        items.push(parseInline(value));
        index += 1;
      }
      blocks.push({ kind: "unordered_list", items });
      continue;
    }

    const ordered = orderedItem(trimmed);
    if (ordered !== null) {
      const items: (readonly Inline[])[] = [parseInline(ordered.value)];
      index += 1;
      while (index < lines.length) {
        const itemLine = lines[index];
        if (itemLine === undefined) {
          break;
        }
        const item = orderedItem(rustTrim(itemLine));
        if (item === null) {
          break;
        }
        items.push(parseInline(item.value));
        index += 1;
      }
      blocks.push({ kind: "ordered_list", start: ordered.start, items });
      continue;
    }

    const paragraph: string[] = [rustTrim(line)];
    index += 1;
    while (index < lines.length) {
      const paragraphLine = lines[index];
      if (paragraphLine === undefined) {
        break;
      }
      const candidate = rustTrim(paragraphLine);
      if (candidate.length === 0 || startsBlock(lines, index)) {
        break;
      }
      paragraph.push(candidate);
      index += 1;
    }
    blocks.push({ kind: "paragraph", nodes: parseInline(paragraph.join("\n")) });
  }

  return blocks;
}

/** 单凭本行即可判定的块起始；表格要连同下一行判定，不在此列。 */
function startsNonTableBlock(line: string): boolean {
  const trimmed = rustTrim(line);
  return (
    fenceStart(line) !== null ||
    parseHeading(trimmed) !== null ||
    isRule(trimmed) ||
    trimmed.startsWith(">") ||
    unorderedItem(trimmed) !== null ||
    orderedItem(trimmed) !== null
  );
}

function startsBlock(lines: readonly string[], index: number): boolean {
  const line = lines[index];
  if (line === undefined) {
    return false;
  }
  const trimmed = rustTrim(line);
  const nextLine = lines[index + 1];
  return (
    startsNonTableBlock(line) ||
    (trimmed.includes("|") &&
      nextLine !== undefined &&
      isTableSeparator(rustTrim(nextLine), splitTableRow(trimmed).length))
  );
}

function fenceStart(value: string): FenceStart | null {
  let start = 0;
  while (value.charAt(start) === " ") {
    start += 1;
  }
  if (start > 3) {
    return null;
  }
  const marker = value.charAt(start);
  if (marker !== "`" && marker !== "~") {
    return null;
  }
  let length = 0;
  while (value.charAt(start + length) === marker) {
    length += 1;
  }
  if (length < 3) {
    return null;
  }
  const info = value.slice(start + length);
  // 反引号围栏的说明串不含反引号；否则本行是带行内代码的正文，不能把后续内容吞进代码块。
  if (marker === "`" && info.includes("`")) {
    return null;
  }
  const language = rustTrim(info);
  return {
    fence: value.slice(start, start + length),
    language: language.length === 0 ? null : language,
  };
}

/** 结束围栏与开头同类、至少同长，至多缩进三个空格；短标记或带正文的行仍属于代码。 */
function isClosingFence(line: string, fence: string): boolean {
  let start = 0;
  while (line.charAt(start) === " ") {
    start += 1;
  }
  if (start > 3 || !line.startsWith(fence, start)) {
    return false;
  }
  const marker = fence.charAt(0);
  let rest = line.slice(start + fence.length);
  while (rest.startsWith(marker)) {
    rest = rest.slice(marker.length);
  }
  return rustTrim(rest).length === 0;
}

function parseHeading(value: string): { readonly level: number; readonly value: string } | null {
  let level = 0;
  while (value.charAt(level) === "#") {
    level += 1;
  }
  if (level < 1 || level > 6) {
    return null;
  }
  const content = value.slice(level);
  if (!content.startsWith(" ") && !content.startsWith("\t")) {
    return null;
  }
  return { level, value: rustTrim(content.slice(1)) };
}

function isRule(value: string): boolean {
  // 沿用只忽略 ASCII 空格的语法，不为每条候选行创建去空格副本。
  let marker: string | null = null;
  let count = 0;
  for (const character of value) {
    if (character === " ") {
      continue;
    }
    if (marker === null) {
      if (character !== "-" && character !== "*" && character !== "_") {
        return false;
      }
      marker = character;
      count = 1;
      continue;
    }
    if (character !== marker) {
      return false;
    }
    count += 1;
  }
  return count >= 3;
}

/** 分隔行必须与表头列数一致；列数不符时整行只是普通正文。 */
function isTableSeparator(value: string, columns: number): boolean {
  const cells = splitTableRow(value);
  if (cells.length !== columns) {
    return false;
  }
  return cells.every((cell) => TABLE_SEPARATOR_CELL.test(cell));
}

/** 只按未转义的 `|` 切分：`\|` 属于单元格正文，与行内解析器的转义一致。 */
function splitTableRow(value: string): string[] {
  let row = rustTrim(value);
  if (row.startsWith("|")) {
    row = row.slice(1);
  }
  if (row.length > 0 && row.endsWith("|") && !isEscapedAt(row, row.length - 1)) {
    row = row.slice(0, -1);
  }
  const cells: string[] = [];
  let start = 0;
  for (let index = 0; index < row.length; index += 1) {
    if (row.charAt(index) !== "|" || isEscapedAt(row, index)) {
      continue;
    }
    cells.push(rustTrim(row.slice(start, index)));
    start = index + 1;
  }
  cells.push(rustTrim(row.slice(start)));
  return cells;
}

function unorderedItem(value: string): string | null {
  for (const prefix of ["- ", "* ", "+ "]) {
    if (value.startsWith(prefix)) {
      return value.slice(prefix.length);
    }
  }
  return null;
}

function orderedItem(value: string): OrderedItem | null {
  const separator = value.indexOf(". ");
  if (separator < 0) {
    return null;
  }
  const start = parseUsize(value.slice(0, separator));
  return start === null ? null : { start, value: value.slice(separator + 2) };
}

function parseUsize(value: string): number | null {
  let index = value.startsWith("+") ? 1 : 0;
  if (index === value.length) {
    return null;
  }
  let result = 0;
  while (index < value.length) {
    const code = value.charCodeAt(index);
    if (code < 48 || code > 57) {
      return null;
    }
    result = result * 10 + code - 48;
    if (result > MAX_USIZE) {
      return null;
    }
    index += 1;
  }
  return result;
}
