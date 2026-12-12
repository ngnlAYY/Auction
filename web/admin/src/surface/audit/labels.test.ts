// 审计结果徽标语气映射的核心用例。

import { expect, test } from "bun:test";

import { auditResultTone } from "./labels";

test("审计结果语气覆盖全部已知结果，未知取值保持中性", () => {
  expect(auditResultTone("success")).toBe("ok");
  expect(auditResultTone("rejected")).toBe("warn");
  expect(auditResultTone("failure")).toBe("danger");
  expect(auditResultTone("other")).toBe("neutral");
});
