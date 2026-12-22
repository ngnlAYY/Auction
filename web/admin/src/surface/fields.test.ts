// 字段原语的标记契约：下拉的“全部”首项与选中值、文本字段的无障碍属性、单行消息的角色。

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
  type TestDocument,
} from "./solid-dom-fixture";

type Fields = typeof import("./fields");

const fields = () =>
  loadRenderModule<Fields>(
    new URL("./fields.tsx", import.meta.url).pathname,
    "SelectFilter",
    "TextField",
    "FieldMessage",
  );

async function withMounted(
  render: () => unknown,
  check: (document: TestDocument) => void,
): Promise<void> {
  const document = installTestDocument();
  const dispose = createRoot((disposeRoot) => {
    mountNode(document, render());
    return disposeRoot;
  });
  cleanupAfterTest(dispose);
  flush();
  await settle();
  check(document);
  dispose();
  document.restore();
}

test("SelectFilter 给出 allLabel 时首项为空值，并选中当前值", async () => {
  const { SelectFilter } = await fields();
  await withMounted(
    () =>
      createComponent(SelectFilter<"a" | "b">, {
        label: "状态",
        value: "b",
        id: "status",
        options: ["a", "b"],
        optionLabel: (choice) => choice.toUpperCase(),
        allLabel: "全部",
        onChange: () => {},
      }),
    (document) => {
      const select = required(document.querySelector("select"), "下拉");
      expect(select.value).toBe("b");
      expect(select.querySelectorAll("option").map((option) => option.textContent)).toEqual([
        "全部",
        "A",
        "B",
      ]);
      expect(required(document.querySelector("label"), "标签").getAttribute("for")).toBe("status");
    },
  );
});

test("TextField 有错误时关联错误段落，无错误时只标 aria-invalid=false", async () => {
  const { TextField } = await fields();
  for (const error of ["必填", null]) {
    await withMounted(
      () =>
        createComponent(TextField, { id: "reason", label: "原因", value: "", error, onInput() {} }),
      (document) => {
        const input = required(document.querySelector("input"), "输入框");
        expect(input.getAttribute("aria-invalid")).toBe(error === null ? "false" : "true");
        expect(input.getAttribute("aria-describedby")).toBe(error === null ? null : "reason-error");
        expect(document.querySelector("p")?.getAttribute("role") ?? null).toBe(
          error === null ? null : "alert",
        );
      },
    );
  }
});

test("TextField 关闭拼写检查时单行与多行控件都写出属性", async () => {
  const { TextField } = await fields();
  for (const rows of [undefined, 3]) {
    await withMounted(
      () =>
        createComponent(TextField, {
          id: "name",
          label: "名称",
          value: "",
          rows,
          spellcheck: "false",
          onInput() {},
        }),
      (document) => {
        const tag = rows === undefined ? "input" : "textarea";
        const control = required(document.querySelector(tag), "控件");
        expect(control.getAttribute("spellcheck")).toBe("false");
      },
    );
  }
});

test("FieldMessage 为空时不渲染，成功消息是 status", async () => {
  const { FieldMessage } = await fields();
  await withMounted(
    () => createComponent(FieldMessage, { message: null }),
    (document) => expect(document.querySelector("p")).toBeNull(),
  );
  await withMounted(
    () => createComponent(FieldMessage, { message: "已保存", tone: "success" }),
    (document) => {
      const message = required(document.querySelector("p"), "消息");
      expect(message.getAttribute("role")).toBe("status");
      expect(message.textContent).toBe("已保存");
    },
  );
});
