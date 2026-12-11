// 严格 RFC 3339 解析：定宽语法、偏移换算与可表示范围的失败关闭。

import { expect, test } from "bun:test";

import { parseStrictRfc3339 } from "./timestamp";

const NANOS = 1_000_000_000n;

// 不变量 6：只接受定宽 ASCII 语法与合法日历；闰秒、非 ASCII 数字、缺偏移、越界偏移与范围外时刻一律失败关闭。
test("parse strict rfc3339 accepts only the fixed-width grammar", () => {
  const cases: readonly [string, bigint | null][] = [
    ["1970-01-01T00:00:00Z", 0n],
    ["1970-01-01 00:00:01.5z", NANOS + 500_000_000n],
    ["1970-01-01t01:00:00+01:00", 0n],
    ["1970-01-01T00:00:00\u22120100", null],
    ["1970-01-01T00:00:00\u221201:00", 3_600n * NANOS],
    ["1970-01-01T00:00:00.1234567891234Z", 123_456_789n],
    ["2024-02-29T00:00:00Z", 1_709_164_800n * NANOS],
    ["2023-02-29T00:00:00Z", null],
    ["1970-01-01T00:00:60Z", null],
    ["1970-01-01T24:00:00Z", null],
    ["1970-01-01T00:00:00", null],
    ["1970-01-01T00:00:00.Z", null],
    ["1970-01-01T00:00:00+24:00", null],
    ["1970-01-01T00:00:00+00:60", null],
    ["1970-01-01T00:00:00Z ", null],
    ["１９７０-01-01T00:00:00Z", null],
    ["9999-12-30T22:00:01Z", null],
    ["-9999-01-02T01:59:59Z", null],
  ];
  for (const [text, expected] of cases)
    expect([text, parseStrictRfc3339(text)]).toEqual([text, expected]);
});
