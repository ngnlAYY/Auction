// 装备等级筛选在失焦防抖期间卸载时撤销未运行的微任务提交。

import { expect, test } from "bun:test";
import { createRoot, flush } from "solid-js";

import { CatalogGroupFilters } from "./filters";

interface ElementProps {
  readonly id?: string;
  readonly onBlur?: () => void;
}

test("CatalogGroupFilters 卸载后作废尚未运行的失焦微任务提交", async () => {
  let maxLevelProps: ElementProps | null = null;
  const assignProps = (props: ElementProps | null) => {
    maxLevelProps = props;
  };
  let levelChanges = 0;
  const previous = Object.getOwnPropertyDescriptor(globalThis, "jsx");
  Object.defineProperty(globalThis, "jsx", {
    configurable: true,
    value(tag: unknown, props: ElementProps | null) {
      if (tag === "input" && props?.id === "public-catalog-max-level") {
        assignProps(props);
      }
      return null;
    },
  });
  try {
    const dispose = createRoot((rootDispose) => {
      CatalogGroupFilters({
        activeEquipmentGroup: "all",
        maxLevel: "400",
        includeUnleveled: "true",
        onEquipmentGroupChange: () => {},
        onLevelChange: () => {
          levelChanges += 1;
        },
        children: null,
      });
      return rootDispose;
    });
    flush();
    const captured = maxLevelProps as ElementProps | null;
    if (captured === null) {
      throw new Error("未挂载 max_level 输入框");
    }
    captured.onBlur?.();
    dispose();
    await Promise.resolve();
    expect(levelChanges).toBe(0);
  } finally {
    if (previous === undefined) Reflect.deleteProperty(globalThis, "jsx");
    else Object.defineProperty(globalThis, "jsx", previous);
  }
});
