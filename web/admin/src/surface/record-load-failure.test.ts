// 回归：记录不存在映射为 not-found（无重试），其余失败保持 error 与重试。

import { expect, test } from "bun:test";

import { isNotFoundCode } from "./record-load-failure";

test("not_found 与 *_not_found 判为记录不存在，其余错误码不是", () => {
  expect(isNotFoundCode("not_found")).toBe(true);
  expect(isNotFoundCode("listing_not_found")).toBe(true);
  expect(isNotFoundCode("delivery_not_found")).toBe(true);
  expect(isNotFoundCode("settlement_return_not_found")).toBe(true);
  expect(isNotFoundCode("network")).toBe(false);
  expect(isNotFoundCode("not_found_extra")).toBe(false);
  expect(isNotFoundCode("storage_unavailable")).toBe(false);
});
