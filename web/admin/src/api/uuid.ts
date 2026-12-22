// Admin 命令与回执共用的 UUID 解析，接受边界与后端 `Uuid::parse_str` 一致。

const NIL_UUID = "00000000-0000-0000-0000-000000000000";
const HEX_UUID = /^[0-9a-fA-F]{32}$/;
const HYPHENATED_UUID =
  /^[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}$/;

/**
 * Rust `Uuid::parse_str` 接受的形式（32 位十六进制、36 位连字符、花括号、`urn:uuid:`），
 * 大小写不敏感，不限制版本与 variant；返回规范的小写连字符形式。
 */
export function parseRustUuid(value: string): string | null {
  if (typeof value !== "string") {
    return null;
  }
  let raw: string;
  if (HEX_UUID.test(value)) {
    raw = value;
  } else if (HYPHENATED_UUID.test(value)) {
    raw = value.replaceAll("-", "");
  } else if (
    value.length === 38 &&
    value.startsWith("{") &&
    value.endsWith("}") &&
    HYPHENATED_UUID.test(value.slice(1, -1))
  ) {
    raw = value.slice(1, -1).replaceAll("-", "");
  } else if (
    value.length === 45 &&
    value.slice(0, 9).toLowerCase() === "urn:uuid:" &&
    HYPHENATED_UUID.test(value.slice(9))
  ) {
    raw = value.slice(9).replaceAll("-", "");
  } else {
    return null;
  }
  const lower = raw.toLowerCase();
  return `${lower.slice(0, 8)}-${lower.slice(8, 12)}-${lower.slice(12, 16)}-${lower.slice(16, 20)}-${lower.slice(20)}`;
}

/** Rust `Uuid::is_nil`：与规范 nil UUID 比较。 */
export function rustUuidIsNil(value: string): boolean {
  return value === NIL_UUID;
}
