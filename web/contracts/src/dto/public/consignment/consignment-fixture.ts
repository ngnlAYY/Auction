// 测试读取 Rust 和 TypeScript 共用的脱敏寄售 JSON 样本。

import type { GenericSchema, InferOutput } from "valibot";

import { decode } from "../../../wire";
import { apiResponseSchema } from "../../response";

const FIXTURES = new URL(
  "../../../../../../crates/auction-contracts/tests/fixtures/",
  import.meta.url,
);

/** 解码夹具，失败时只报告文件名，避免在测试输出中回显请求。 */
export async function readFixture<TSchema extends GenericSchema>(
  file: string,
  schema: TSchema,
): Promise<InferOutput<TSchema>> {
  let input: unknown;
  try {
    input = await Bun.file(new URL(file, FIXTURES)).json();
  } catch (error) {
    // 读取或解析失败也不得把文件系统路径、JSON 片段带进测试输出；只保留错误类型名，
    // 让夹具漂移时仍能区分“文件缺失/运行时不可用”与“JSON 语法错误”。
    const kind = error instanceof Error ? error.name : typeof error;
    throw new Error(`夹具读取失败：${file}（${kind}）`);
  }
  const decoded = decode(schema, input);
  if (!decoded.ok) throw new Error(`夹具解码失败：${file}`);
  return decoded.value;
}

/** 响应夹具经统一成功外壳与具体数据 schema 解码。 */
export function readResponse<TSchema extends GenericSchema>(file: string, schema: TSchema) {
  return readFixture(file, apiResponseSchema(schema));
}
