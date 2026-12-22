// Admin 接口与页面测试读取前后端共用契约样本、构造缓冲响应与解包结果的入口。

import { readFileSync } from "node:fs";
import type { Decoded } from "@auction/contracts/wire";
import type { TransportResponse } from "@auction/web-shared/net/transport";
import { parseJson } from "@auction/web-shared/net/wire";
import { err, type Result } from "@auction/web-shared/result";

import { parseJsonObject, removeAt } from "./api-request-fixture";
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

/** 确认目标键存在，再生成仅省略该键的负例。 */
export function withoutFixtureField(text: string, path: string): string {
  const data = parseJsonObject(text, "契约样本");
  removeAt(data, path);
  return JSON.stringify(data);
}

/** 构造生产解码器使用的已缓冲响应，保留原始 JSON 及调用方的字段策略。 */
export function bufferedAdminResponse(text: string): TransportResponse {
  return {
    status: 200,
    statusText: "",
    headers: new Headers(),
    body: new TextEncoder().encode(text),
    text: () => text,
    json(policy) {
      const parsed = parseJson(text, policy);
      return parsed.ok ? parsed : err({ kind: "decode" });
    },
  };
}

/** 先确认操作成功，再解包结果供测试断言。 */
export function mustSucceed<T>(result: Result<T, unknown> | Decoded<T>): T {
  if (!result.ok) {
    throw new Error(
      "error" in result ? `期望成功，实际错误：${String(result.error)}` : "期望 DTO 解码成功",
    );
  }
  return result.value;
}
