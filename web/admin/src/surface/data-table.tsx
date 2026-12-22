// 列描述驱动的列表表格：表头文案、单元格 `data-label`、卡片布局类名与当前页排序都取自同一份列定义。

import { TableColumns } from "@auction/web-shared/ui/components/table-columns";
import type { JSX } from "@solidjs/web";
import { type Accessor, For, Show, untrack } from "solid-js";

import { SortableTh, type SortDirection, sortRows } from "./sort";

/** 一列的表头、单元格与可选的当前页排序。 */
export interface Column<T> {
  /** 表头与单元格 `data-label` 同源；渲染时求值以跟随语言切换。 */
  readonly label: () => string;
  /** `th` 与 `td` 共用的类名。 */
  readonly class?: string;
  /** 只加在 `td` 上的类名，排在 `class` 之后。 */
  readonly cellClass?: string;
  readonly title?: (row: T) => string;
  /** 为真时单元格带 `data-empty`，卡片布局据此隐藏。 */
  readonly empty?: (row: T) => boolean;
  readonly sort?: { readonly key: string; readonly compare: (left: T, right: T) => number };
  readonly cell: (row: Accessor<T>) => JSX.Element;
}

/** 表头排序状态与切换回调；空串表示服务端原始顺序。 */
export interface TableSort {
  readonly column: string;
  readonly direction: SortDirection;
  readonly onChange: (value: [string, SortDirection]) => void;
}

/** 按列定义对当前页行做稳定排序；未知列保持原始顺序。 */
export function sortByColumn<T>(
  rows: T[],
  columns: readonly Column<T>[],
  column: string,
  direction: SortDirection,
): void {
  sortRows(rows, column, direction, (left, right, key) => {
    const target = columns.find((candidate) => candidate.sort?.key === key);
    return target?.sort?.compare(left, right) ?? 0;
  });
}

/** 一行数据；行后需要附加内容的表格用它自行拼装行。 */
export function DataRow<T>(props: {
  readonly columns: readonly Column<T>[];
  readonly row: T;
  readonly class?: string | undefined;
}): JSX.Element {
  const row = (): T => props.row;
  return (
    <tr class={props.class}>
      <For each={props.columns} keyed={false}>
        {(column) => (
          <td
            class={cellClass(column())}
            data-label={column().label()}
            data-empty={column().empty?.(row()) === true ? "true" : undefined}
            title={column().title?.(row())}
          >
            {column().cell(row)}
          </td>
        )}
      </For>
    </tr>
  );
}

function cellClass<T>(column: Column<T>): string | undefined {
  if (column.cellClass === undefined) return column.class;
  return column.class === undefined ? column.cellClass : `${column.class} ${column.cellClass}`;
}

/** 带滚动包装的卡片表格。 */
export function DataTable<T>(props: {
  readonly label: string;
  /** 追加在 `ui-table ui-card-table` 之后。 */
  readonly class?: string;
  /** 列宽布局标识；与 `widths` 同时给出时生成 colgroup。 */
  readonly layout?: string;
  readonly widths?: readonly number[];
  readonly columns: readonly Column<T>[];
  readonly rows: readonly T[];
  readonly rowKey: (row: T) => string | number;
  readonly sort?: TableSort | undefined;
  /** 默认行的类名。 */
  readonly rowClass?: string;
  /** 替换默认行；省略时每条记录渲染一个 {@link DataRow}。 */
  readonly children?: (row: Accessor<T>) => JSX.Element;
}): JSX.Element {
  const renderRow = untrack(() => props.children);
  return (
    <div class="ui-table-wrap">
      <table
        class={
          props.class === undefined
            ? "ui-table ui-card-table"
            : `ui-table ui-card-table ${props.class}`
        }
        aria-label={props.label}
      >
        <Show when={props.layout}>
          {(layout) => <TableColumns layout={layout()} widths={props.widths ?? []} />}
        </Show>
        <thead>
          <tr>
            <For each={props.columns} keyed={false}>
              {(column) => (
                <Show
                  when={props.sort !== undefined ? column().sort : undefined}
                  fallback={
                    <th scope="col" class={column().class}>
                      {column().label()}
                    </th>
                  }
                >
                  {(sortable) => (
                    <SortableTh
                      column={sortable().key}
                      label={column().label()}
                      class={column().class ?? ""}
                      active={props.sort?.column ?? ""}
                      direction={props.sort?.direction ?? "asc"}
                      onSort={(value) => props.sort?.onChange(value)}
                    />
                  )}
                </Show>
              )}
            </For>
          </tr>
        </thead>
        <tbody>
          <For each={props.rows} keyed={props.rowKey}>
            {(row) =>
              renderRow === undefined ? (
                <DataRow columns={props.columns} row={row()} class={props.rowClass} />
              ) : (
                renderRow(row)
              )
            }
          </For>
        </tbody>
      </table>
    </div>
  );
}
