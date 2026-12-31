// 装备等级筛选在失焦防抖期间卸载时撤销未运行的微任务提交。

import { expect, test } from "bun:test";
import { cleanupAfterTest, stubGlobal } from "@auction/web-shared/testing/cleanup-fixture";
import { createRoot, flush } from "solid-js";

import type { CatalogLevelFilter } from "../../api/model";
import { CatalogGroupFilters } from "./filters";

interface ElementProps {
  readonly id?: string;
  readonly onBlur?: (event: { readonly relatedTarget: { readonly id: string } | null }) => void;
  readonly onChange?: (event: { readonly currentTarget: { checked: boolean } }) => void;
  readonly onInput?: (event: { readonly currentTarget: { readonly value: string } }) => void;
  readonly onMouseDown?: (event: { preventDefault(): void }) => void;
}

test("按下“包含无等级”不转移焦点，避免失焦先行提交", () => {
  let prevented = 0;
  let press: ((event: { preventDefault(): void }) => void) | undefined;
  stubGlobal("jsx", (tag: unknown, props: ElementProps | null) => {
    if (tag === "label" && props?.onMouseDown !== undefined) {
      press = props.onMouseDown;
    }
    return null;
  });
  createRoot((dispose) => {
    CatalogGroupFilters({
      activeEquipmentGroup: "all",
      maxLevel: "400",
      includeUnleveled: "true",
      onEquipmentGroupChange: () => {},
      onLevelChange: () => {},
      children: null,
    });
    dispose();
  });
  press?.({
    preventDefault: () => {
      prevented += 1;
    },
  });
  expect(prevented).toBe(1);
});

test("焦点从等级输入框移到“包含无等级”时不抢先提交，由 change 合并提交一次", async () => {
  const inputs = new Map<string, ElementProps>();
  stubGlobal("jsx", (tag: unknown, props: ElementProps | null) => {
    if (tag === "input" && props?.id !== undefined) inputs.set(props.id, props);
    return null;
  });
  const applied: CatalogLevelFilter[] = [];
  createRoot((dispose) => {
    cleanupAfterTest(dispose);
    CatalogGroupFilters({
      activeEquipmentGroup: "all",
      maxLevel: "400",
      includeUnleveled: "true",
      onEquipmentGroupChange: () => {},
      onLevelChange: (filter) => applied.push(filter),
      children: null,
    });
  });
  flush();
  const level = inputs.get("public-catalog-max-level");
  const unleveled = inputs.get("public-catalog-include-unleveled");
  level?.onInput?.({ currentTarget: { value: "350" } });
  flush();
  level?.onBlur?.({ relatedTarget: { id: "public-catalog-include-unleveled" } });
  // 浏览器在失焦与 change 之间会清空微任务队列。
  await Promise.resolve();
  expect(applied).toHaveLength(0);
  unleveled?.onChange?.({ currentTarget: { checked: false } });
  await Promise.resolve();
  expect(applied).toEqual([{ maxLevel: 350, includeUnleveled: false }]);
});

test("CatalogGroupFilters 卸载后作废尚未运行的失焦微任务提交", async () => {
  let maxLevelProps: ElementProps | null = null;
  const assignProps = (props: ElementProps | null) => {
    maxLevelProps = props;
  };
  let levelChanges = 0;
  stubGlobal("jsx", (tag: unknown, props: ElementProps | null) => {
    if (tag === "input" && props?.id === "public-catalog-max-level") {
      assignProps(props);
    }
    return null;
  });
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
  captured.onBlur?.({ relatedTarget: null });
  dispose();
  await Promise.resolve();
  expect(levelChanges).toBe(0);
});
