// 投递查询恢复：地址栏自由文本的长度口径与服务端一致。

import { expect, test } from "bun:test";

import { useDeliveriesQueryState } from "./deliveries";
import { mountQueryState } from "./query-fixture";

test("收件人按字符数限长，多字节角色名刷新后仍保留", () => {
  const accepted = "汉".repeat(256);
  const mounted = mountQueryState(
    `/admin/deliveries?recipient=${encodeURIComponent(accepted)}`,
    useDeliveriesQueryState,
  );
  expect(mounted.state.state.peek().recipient).toBe(accepted);
  mounted.dispose();

  const rejected = mountQueryState(
    `/admin/deliveries?recipient=${encodeURIComponent(`${accepted}汉`)}`,
    useDeliveriesQueryState,
  );
  expect(rejected.state.state.peek().recipient).toBe("");
});
