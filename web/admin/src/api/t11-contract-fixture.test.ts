// 直接读取前后端共用的 Admin 契约样本。

import { readFileSync } from "node:fs";
import { parseJsonObject } from "./api-request-fixture";
import { deriveRuntimeConfigVariant } from "./runtime-config/runtime-config-fixture";

const FIXTURES = new URL(
  "../../../../crates/auction-contracts/tests/fixtures/admin/",
  import.meta.url,
);

/** 读入原始样本文本，保留线上数字词法。 */
export function adminFixtureText(name: string): string {
  const read = (file: string) => readFileSync(new URL(`${file}.json`, FIXTURES), "utf8");
  return deriveRuntimeConfigVariant(name, read("runtime-config-default")) ?? read(name);
}

/** 用共享解析器读取样本，供测试改写或调用数据解码入口。 */
export function adminFixtureBody(name: string): Record<string, unknown> {
  return parseJsonObject(adminFixtureText(name), name);
}
