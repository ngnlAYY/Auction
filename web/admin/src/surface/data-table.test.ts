// 列描述表格的标记契约：表头与单元格同源的文案、单元格类名与 data-empty，以及按列排序。

import { expect, test } from "bun:test";
import { cleanupAfterTest } from "@auction/web-shared/testing/cleanup-fixture";
import { createRoot, flush } from "solid-js";
import { loadRenderModule } from "../solid-render-fixture.test";
import {
  createComponent,
  installTestDocument,
  mountNode,
  required,
  settle,
} from "./solid-dom-fixture";

type DataTables = typeof import("./data-table");

interface Row {
  readonly id: number;
  readonly name: string;
}

const dataTables = () =>
  loadRenderModule<DataTables>(
    new URL("./data-table.tsx", import.meta.url).pathname,
    "DataTable",
    "sortByColumn",
  );

const columns = [
  {
    label: () => "编号",
    class: "id",
    cellClass: "number",
    sort: { key: "id", compare: (left: Row, right: Row) => left.id - right.id },
    cell: (row: () => Row) => String(row().id),
  },
  {
    label: () => "名称",
    empty: (row: Row) => row.name === "",
    cell: (row: () => Row) => row().name,
  },
];

test("DataTable 的单元格带列文案、类名与 data-empty", async () => {
  const { DataTable } = await dataTables();
  const document = installTestDocument();
  const dispose = createRoot((disposeRoot) => {
    mountNode(
      document,
      createComponent(DataTable<Row>, {
        label: "列表",
        columns,
        rows: [{ id: 1, name: "" }],
        rowKey: (row: Row) => row.id,
      }),
    );
    return disposeRoot;
  });
  cleanupAfterTest(dispose);
  flush();
  await settle();
  const table = required(document.querySelector("table"), "表格");
  expect(table.getAttribute("class")).toBe("ui-table ui-card-table");
  const cells = table.querySelectorAll("td");
  expect(cells.map((cell) => cell.getAttribute("data-label"))).toEqual(["编号", "名称"]);
  expect(cells.map((cell) => cell.getAttribute("class"))).toEqual(["id number", null]);
  expect(cells.map((cell) => cell.getAttribute("data-empty"))).toEqual([null, "true"]);
});

test("sortByColumn 按列比较器排序，未知列保持原序", async () => {
  const { sortByColumn } = await dataTables();
  const rows: Row[] = [
    { id: 2, name: "b" },
    { id: 1, name: "a" },
  ];
  sortByColumn(rows, columns, "name", "asc");
  expect(rows.map((row) => row.id)).toEqual([2, 1]);
  sortByColumn(rows, columns, "id", "asc");
  expect(rows.map((row) => row.id)).toEqual([1, 2]);
});
