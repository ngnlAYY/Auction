// 运行参数表单路径与默认响应投影的覆盖一致性。

import { expect, test } from "bun:test";
import { createRuntimeConfigFixtures } from "../../api/runtime-config/runtime-config-fixture";
import { adminFixtureText } from "../../api/t11-contract-fixture.test";
import { SIGNED_NUMBER_FIELDS, TEXT_FIELDS, UNSIGNED_NUMBER_FIELDS } from "./operational-fields";

const { defaultOperations } = createRuntimeConfigFixtures(adminFixtureText);

/** 布尔开关与数组字段另有路径表，这里只收文本与数值叶子。 */
function scalarLeaves(value: unknown, path: string): string[] {
  if (typeof value === "string" || typeof value === "number") {
    return [path];
  }
  if (typeof value !== "object" || value === null || Array.isArray(value)) {
    return [];
  }
  return Object.entries(value).flatMap(([name, child]) => scalarLeaves(child, `${path}.${name}`));
}

test("默认投影的每个文本与数值字段恰好有一条表单路径", () => {
  const operations: Record<string, unknown> = defaultOperations();
  const schedule = { ...(operations.schedule as Record<string, unknown>) };
  delete schedule.early_bird;
  const derived = [...TEXT_FIELDS, ...UNSIGNED_NUMBER_FIELDS, ...SIGNED_NUMBER_FIELDS];
  expect(derived.toSorted()).toEqual(
    scalarLeaves({ ...operations, schedule }, "operations").toSorted(),
  );
});
