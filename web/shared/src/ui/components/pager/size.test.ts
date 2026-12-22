// 分页提示 ID 在没有安全上下文 API 时也能区分组件实例。

import { expect, test } from "bun:test";
import { createRoot } from "solid-js";

import { cleanupAfterTest, stubGlobal } from "../../../testing/cleanup-fixture";
import { PageSizePicker } from "./size";

test("没有 randomUUID 时两个分页控件各自关联同一实例的提示", () => {
  const crypto = globalThis.crypto;
  const randomUuid = Object.getOwnPropertyDescriptor(crypto, "randomUUID");
  const hints: string[] = [];
  const references: string[] = [];
  Object.defineProperty(crypto, "randomUUID", { configurable: true, value: undefined });
  stubGlobal("jsx", (tag: unknown, props: Record<string, unknown> | null) => {
    if (tag === "span" && typeof props?.id === "string") {
      hints.push(props.id);
    }
    if (tag === "input" && typeof props?.["aria-describedby"] === "string") {
      references.push(props["aria-describedby"]);
    }
    return null;
  });
  cleanupAfterTest(() => {
    if (randomUuid === undefined) {
      Reflect.deleteProperty(crypto, "randomUUID");
    } else {
      Object.defineProperty(crypto, "randomUUID", randomUuid);
    }
  });
  createRoot((dispose) => {
    cleanupAfterTest(dispose);
    const props = {
      pageSize: 10,
      options: [10, 20],
      label: "每页数量",
      allowCustom: true,
      customLabel: "自定义数量",
      applyLabel: "应用",
      invalidLabel: "数量无效",
    };
    PageSizePicker(props);
    PageSizePicker(props);
    expect(new Set(hints).size).toBe(2);
    expect(references).toEqual(hints);
  });
});

test.each([false, true])("页长提交结果为 %s 时，原生下拉显示对应的页长", (accepted) => {
  let change: unknown;
  stubGlobal("jsx", (tag: unknown, props: Record<string, unknown> | null) => {
    if (tag === "select") {
      change = props?.onChange;
    }
    return null;
  });
  createRoot((dispose) => {
    cleanupAfterTest(dispose);
    PageSizePicker({
      pageSize: 20,
      options: [20, 50],
      label: "每页数量",
      allowCustom: false,
      customLabel: "",
      applyLabel: "",
      invalidLabel: "",
      onChange: () => accepted,
    });
    const select = { value: "50" };
    if (typeof change !== "function") {
      throw new Error("未挂载页长下拉");
    }
    change({ currentTarget: select });
    expect(select.value).toBe(accepted ? "50" : "20");
  });
});
