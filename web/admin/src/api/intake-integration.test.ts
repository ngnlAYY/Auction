// 录入请求的浮点词法、末值覆盖与发送前拒绝。

import { expect, test } from "bun:test";

import { createAdminRequestHarness } from "./api-request-fixture";
import { addAdminIntake, prepareAdminIntakeOnce } from "./intake";
import { equipmentJson, equipmentJsonWithBase } from "./intake-fixture";

const COMMAND_ID = "166426e9-b2ec-4731-8262-82858fa67d38";

function prepare(text: string) {
  return prepareAdminIntakeOnce("json", "", text, 1000, "Player");
}

async function expectRejectedBeforeFetch(text: string): Promise<void> {
  const harness = createAdminRequestHarness();
  try {
    harness.installBrowserRequest();
    const { host } = harness.registerHost();
    const requests = harness.installFetch([]);
    const command = prepare(text);
    const result = await addAdminIntake(
      host,
      COMMAND_ID,
      "main",
      1000,
      "Player",
      command,
      new AbortController().signal,
    );
    expect(command(COMMAND_ID)).toEqual<unknown>({
      ok: false,
      error: { kind: "not-sent", code: "invalid_request" },
    });
    expect(result).toEqual<unknown>({
      ok: false,
      error: { kind: "not-sent", code: "invalid_request" },
    });
    expect(requests).toEqual([]);
  } finally {
    harness.cleanup();
  }
}

test.each([
  ["0.1", "0.1"],
  ["0.10000000000000001", "0.1"],
  ["0.1234567890123456789", "0.12345678901234568"],
  ["-0", "-0.0"],
])("冻结正文将 base %s 写成 %s", (input, expected) => {
  const result = prepare(equipmentJsonWithBase(input))(COMMAND_ID);
  expect(result.ok).toBe(true);
  if (result.ok) {
    expect(result.value.body).toContain(`"stats":{"Defense":{"value":"2","base":${expected}}}`);
  }
});

test("同名属性中合法的负零可被后续属性覆盖", () => {
  const result = prepare(
    equipmentJson('"Defense":{"value":"1","base":-0},"Defense":{"value":"2","base":0.1}'),
  )(COMMAND_ID);
  expect(result.ok).toBe(true);
  if (result.ok) {
    expect(result.value.body).toContain('"stats":{"Defense":{"value":"2","base":0.1}}');
  }
});

test.each(["1e400", "1000000.01", "-0.1"])("无效 base %s 在发请求前被拒绝", async (base) => {
  await expectRejectedBeforeFetch(equipmentJsonWithBase(base));
});

test("在发送前拒绝被覆盖的属性结构体里的重复字段", async () => {
  await expectRejectedBeforeFetch(
    equipmentJson(String.raw`"Defense":{"value":"1","\u0076alue":"2"},"Defense":{"value":"2"}`),
  );
});

test("在发送前拒绝被覆盖的孤立代理项", async () => {
  await expectRejectedBeforeFetch(
    equipmentJson(undefined, String.raw`"prefix":"\uD800","prefix":""`),
  );
});

test("带 65000 个零的合法浮点在 200 毫秒内完成正文准备", () => {
  const text = equipmentJsonWithBase(`1.${"0".repeat(65_000)}1`);
  expect(text.length).toBeLessThan(65_536);
  const start = performance.now();
  const result = prepare(text)(COMMAND_ID);
  expect(performance.now() - start).toBeLessThan(200);
  expect(result.ok).toBe(true);
  if (result.ok) {
    expect(result.value.body).toContain('"stats":{"Defense":{"value":"2","base":1}}');
  }
});
