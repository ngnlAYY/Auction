// 公开端路由、目录与查询共用的 RFC 4122 UUID 规范化辅助。

import { asciiEqualsIgnoreCase } from "@auction/web-shared/text";

/** 全零 UUID；用于未指定或哨兵态比对。 */
export const NIL_UUID = "00000000-0000-0000-0000-000000000000";

/** 接受 uuid crate 的简单、连字符、花括号与 URN 形式，并输出规范小写连字符 UUID。 */
export function canonicalUuid(value: string | null): string | null {
  if (value === null) {
    return null;
  }
  let hyphenated = value;
  if (value.length === 38 && value.startsWith("{") && value.endsWith("}")) {
    hyphenated = value.slice(1, -1);
  } else if (value.length === 45 && asciiEqualsIgnoreCase(value.slice(0, 9), "urn:uuid:")) {
    hyphenated = value.slice(9);
  } else if (value.length === 32 && /^[0-9a-fA-F]{32}$/u.test(value)) {
    hyphenated = `${value.slice(0, 8)}-${value.slice(8, 12)}-${value.slice(12, 16)}-${value.slice(16, 20)}-${value.slice(20)}`;
  }
  if (
    hyphenated.length !== 36 ||
    !/^[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}$/u.test(
      hyphenated,
    )
  ) {
    return null;
  }
  return hyphenated.toLowerCase();
}
