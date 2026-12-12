// 用户状态徽标语气映射的核心用例。

import { expect, test } from "bun:test";

import { userStatusTone } from "./status-tone";

test("正常用户为 ok，黑名单用户为 danger，未知状态保持 neutral", () => {
  expect(userStatusTone("active")).toBe("ok");
  expect(userStatusTone("blacklisted")).toBe("danger");
  expect(userStatusTone("unknown")).toBe("neutral");
});
