// 页大小偏好：解析只接受 1 到契约上限的纯数字，存储只保存合法值。

import { expect, test } from "bun:test";
import { stubGlobal } from "@auction/web-shared/testing/cleanup-fixture";

import {
  commitScopedPublicPageSize,
  parsePublicPageSize,
  savePublicPageSize,
  storedPublicPageSize,
} from "./preferences";

test("page size parsing accepts only plain in-range digits", () => {
  const rows: [string, number | null][] = [
    ["1", 1],
    ["10", 10],
    ["200", 200],
    ["007", 7],
    ["", null],
    ["0", null],
    ["201", null],
    ["+10", null],
    ["-10", null],
    [" 10", null],
    ["1.5", null],
    ["1e1", null],
    ["99999999999999999999", null],
  ];
  for (const [value, expected] of rows) {
    expect(parsePublicPageSize(value), JSON.stringify(value)).toBe(expected);
  }
});

test("page size storage falls back to default and refuses out-of-range writes", () => {
  const store = new Map<string, string>();
  stubGlobal("window", {
    localStorage: {
      getItem: (key: string) => store.get(key) ?? null,
      setItem: (key: string, value: string) => void store.set(key, value),
    },
  });
  expect(storedPublicPageSize("default")).toBe(10);
  savePublicPageSize(50, "default");
  expect(store.get("hv.public.page-size")).toBe("50");
  expect(storedPublicPageSize("default")).toBe(50);
  for (const size of [0, 201, 1.5, Number.NaN]) {
    savePublicPageSize(size, "movement");
  }
  expect(store.has("hv.public.movement-page-size")).toBe(false);
  store.set("hv.public.movement-page-size", "201");
  expect(storedPublicPageSize("movement")).toBe(10);
});

test("独立分页域重复应用当前数量只记偏好，不改地址", () => {
  const store = new Map<string, string>();
  stubGlobal("window", {
    localStorage: {
      getItem: (key: string) => store.get(key) ?? null,
      setItem: (key: string, value: string) => void store.set(key, value),
    },
  });
  const written: number[] = [];
  expect(
    commitScopedPublicPageSize(
      50,
      50,
      "consignment_page_size",
      "consignment-catalog",
      (size) => void written.push(size),
    ),
  ).toBe(true);
  expect(written).toEqual([]);
  expect(store.get("hv.public.consignment-page-size")).toBe("50");
});
