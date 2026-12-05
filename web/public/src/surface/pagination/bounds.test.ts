// 页码纠偏写入被拒时停止越界读取，重试成功才解除。

import { expect, test } from "bun:test";
import { flush } from "solid-js";

import { usePublicQueryState } from "../query";
import { usePublicPageBounds } from "./bounds";
import { mountReadPage } from "./browser-fixture";

test("拒绝替换时阻止越界页读取，重试成功才解除门禁", () => {
  const probes: { bounds?: ReturnType<typeof usePublicPageBounds> } = {};
  const mounted = mountReadPage("/fulfillment", () => {
    const query = usePublicQueryState().state;
    probes.bounds = usePublicPageBounds(query, "Fulfillment", (query) => [
      ["page", Math.min(100, query.pageSize)],
    ]);
  });
  try {
    mounted.router.replace("/fulfillment?page=9007199254740993&page=bad&page_size=200");
    mounted.rejectWrites(true);
    flush();
    expect(probes.bounds?.failed("page")).toBe(true);
    expect(mounted.location.searchParams.getAll("page")).toEqual(["9007199254740993", "bad"]);

    mounted.rejectWrites(false);
    probes.bounds?.retry();
    flush();
    expect(probes.bounds?.blocked("page")).toBe(false);
    expect(mounted.location.searchParams.get("page")).toBe("101");
  } finally {
    mounted.dispose();
  }
});
