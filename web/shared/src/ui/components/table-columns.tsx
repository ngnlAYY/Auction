// 表格列比例的渲染原语；字段顺序与具体比例由各业务表格拥有。

import type { JSX } from "@solidjs/web";
import { createEffect, For, untrack } from "solid-js";

import { createValueMemo } from "../../reactive/memo";

/** `layout` 是调用方的表格布局标识，`widths` 是各列权重。 */
export interface TableColumnsProps {
  readonly layout: string;
  readonly widths: readonly number[];
}

/** 按调用方给定的列权重生成 colgroup，不推断业务字段，也不套用全站等分比例。
 * 业务表通常传入总和为 100 的百分比，Markdown 传入按内容长度估算的权重；
 * 归一化后列布局始终受 100% 容器约束。 */
export function TableColumns(props: TableColumnsProps): JSX.Element {
  const total = createValueMemo(() =>
    Math.max(
      1,
      props.widths.reduce((sum, width) => sum + width, 0),
    ),
  );
  return (
    <colgroup data-table-layout={props.layout}>
      <For each={props.widths} keyed={false}>
        {(width) => <TableColumn style={`width: ${formatTableColumnPercent(width(), total())}%`} />}
      </For>
    </colgroup>
  );
}

/**
 * 单个列定义。样式经 setAttribute 写入而不走 CSSOM：浏览器会把 CSSOM 写入的值规范化
 * （`12.000000%` 变成 `12%`、`47.368421%` 变成 `47.3684%`），属性文本就与既有输出不同。
 */
function TableColumn(props: { style: string }): JSX.Element {
  let column: HTMLTableColElement | undefined;
  createEffect(
    () => props.style,
    (style) => {
      column?.setAttribute("style", style);
    },
  );
  return (
    <col
      ref={(element) => {
        column = element;
        const style = untrack(() => props.style);
        element.setAttribute("style", style);
      }}
    />
  );
}

function formatTableColumnPercent(width: number, total: number): string {
  return ((width * 100) / total).toFixed(6);
}
