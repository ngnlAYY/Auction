// 表面层展示用的 JSON 对象判断与确定键序文本化；与 Rust `serde_json` 对齐。

import { compareText } from "@auction/web-shared/text";

/** 判断值是否为普通 JSON 对象（非 `null` 且非数组）。 */
export function isJsonObject(value: unknown): value is Readonly<Record<string, unknown>> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

/** serde_json 默认以 BTreeMap 保存对象，`Value::to_string()` 的键按 Unicode 码点顺序输出。 */
export function rustJsonText(value: unknown): string {
  if (Array.isArray(value)) {
    return `[${value.map(rustJsonText).join(",")}]`;
  }
  if (isJsonObject(value)) {
    const fields = Object.keys(value)
      .sort(compareText)
      .map((key) => `${JSON.stringify(key)}:${rustJsonText(value[key])}`);
    return `{${fields.join(",")}}`;
  }
  const text = JSON.stringify(value);
  return typeof text === "string" ? text : "null";
}
