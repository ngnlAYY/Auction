// 验证 IMF-fixdate 的严格语法、星期核对与 Timestamp 边界。

import { expect, test } from "bun:test";

import { parseImfFixdate, TIMESTAMP_MAX_MILLIS, TIMESTAMP_MIN_MILLIS } from "./http-date";

test("合法的 IMF-fixdate 解析为 UTC 毫秒", () => {
  expect(parseImfFixdate("Sun, 06 Nov 1994 08:49:37 GMT")).toBe(Date.UTC(1994, 10, 6, 8, 49, 37));
  expect(parseImfFixdate("Thu, 29 Feb 2024 00:00:00 GMT")).toBe(Date.UTC(2024, 1, 29));
});

test("形状、取值范围与星期不符时返回 null", () => {
  for (const value of [
    "",
    "Mon, 06 Nov 1994 08:49:37 GMT",
    "Sun, 6 Nov 1994 08:49:37 GMT",
    "Sun, 06 Nov 1994 08:49:37 UTC",
    "Sun, 00 Nov 1994 08:49:37 GMT",
    "Wed, 29 Feb 2023 00:00:00 GMT",
    "Sun, 06 Nov 1994 24:00:00 GMT",
    "Sun, 06 Nov 1994 08:49:60 GMT",
    "Sun, 06 Nov 1994 08:49:3７ GMT",
  ]) {
    expect(parseImfFixdate(value), value).toBeNull();
  }
});

test("边界与后端 Timestamp 一致", () => {
  expect(TIMESTAMP_MIN_MILLIS).toBe(-377_705_023_201_000);
  expect(TIMESTAMP_MAX_MILLIS).toBe(253_402_207_200_999);
  expect(parseImfFixdate("Thu, 30 Dec 9999 22:00:00 GMT")).toBe(253_402_207_200_000);
  expect(parseImfFixdate("Thu, 30 Dec 9999 22:00:01 GMT")).toBeNull();
});
