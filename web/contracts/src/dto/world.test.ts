// 验证业务世界闭集的判定与排序名次。

import { expect, test } from "bun:test";

import { isWorld, WORLDS, worldRank } from "./world";

test("只有闭集内的字符串是业务世界", () => {
  for (const world of WORLDS) {
    expect(isWorld(world), world).toBe(true);
  }
  for (const value of ["", "all", "shared", "Main", " main", null, undefined, 0]) {
    expect(isWorld(value), String(value)).toBe(false);
  }
});

test("主世界在前，未知世界排在最后", () => {
  expect(WORLDS.map(worldRank)).toEqual([0, 1]);
  expect(worldRank("future")).toBe(2);
});
