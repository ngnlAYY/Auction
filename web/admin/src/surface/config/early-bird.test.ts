// 赛季早鸟期表单字段：缺省区块按默认值展示，非法中间态与不安全整数失败关闭。

import { expect, test } from "bun:test";

import {
  boolean,
  defaultBlock,
  ensureBlock,
  field,
  inputPaths,
  inputs,
  ROOT,
  submittedValue,
} from "./early-bird";

const P = (name: string): string => `${ROOT}.${name}`;
const documentWith = (earlyBird: unknown) => ({
  operations: { schedule: { early_bird: earlyBird } },
});
const inputMap = (document: unknown): Record<string, string> => {
  const result = inputs(document);
  if (!result.ok) throw new Error("输入投影被拒绝");
  return Object.fromEntries(result.value);
};

test("block_absent_or_partial_projects_defaults_and_overrides_per_field", () => {
  const defaults = inputMap({});
  expect(Object.keys(defaults).toSorted()).toEqual([...inputPaths()].toSorted());
  expect(defaults[P("session_days")]).toBe("1\n3\n5\n7");
  expect(defaults[P("season_starts")]).toBe("05-01\n11-01");
  expect(defaults[P("qualities")]).toBe("");
  const partial = inputMap(documentWith({ window_days: 9, worlds: ["main", "isekai"] }));
  expect(partial[P("window_days")]).toBe("9");
  expect(partial[P("worlds")]).toBe("main\nisekai");
  expect(partial[P("live_minutes")]).toBe("1440");
});

// 不变量：非字符串、非字符串列表、负数与超出 JSON 安全整数的值不能被投影成可提交文本。
test.each([
  ["text_not_string", { timezone: 1 }],
  ["list_item_not_string", { worlds: ["main", 2] }],
  ["list_not_array", { season_starts: "05-01" }],
  ["number_list_not_array", { session_days: "1" }],
  ["number_list_negative", { session_days: [1, -1] }],
  ["number_unsafe_integer", { window_days: 2 ** 53 }],
  ["number_fraction", { live_minutes: 1.5 }],
])("malformed_block_is_rejected_%s", (_label, block) => {
  expect(inputs(documentWith(block)).ok).toBe(false);
});

test("booleans_fall_back_to_defaults_and_reject_foreign_paths", () => {
  expect(boolean({}, P("pause_intake_before_season"))).toBe(true);
  expect(
    boolean(documentWith({ pause_intake_before_season: false }), P("pause_intake_before_season")),
  ).toBe(false);
  // 类型不符的取值回落到默认值，不当作 false。
  expect(boolean(documentWith({ pre_season_session: "no" }), P("pre_season_session"))).toBe(true);
  expect(boolean({}, P("window_days"))).toBeNull();
  expect(boolean({}, "operations.schedule.enabled")).toBeNull();
  expect(field(P("timezone"))).toBe("timezone");
  expect(field(`${ROOT}x`)).toBeNull();
});

test("ensure_block_writes_one_independent_default_and_fails_closed_on_bad_shapes", () => {
  const document = { operations: { schedule: {} } };
  const created = ensureBlock(document);
  expect(created.ok && created.value).toEqual(defaultBlock());
  expect(
    ensureBlock(document).ok &&
      (document.operations.schedule as Record<string, unknown>).early_bird,
  ).toBeTruthy();
  expect(defaultBlock().worlds).not.toBe(defaultBlock().worlds);
  for (const bad of [{}, { operations: [] }, { operations: {} }, documentWith(3)]) {
    expect(ensureBlock(bad).ok).toBe(false);
  }
});

// 不变量：列表输入按 Rust lines 语义切行，数字只接受十进制安全整数，未知路径拒绝提交。
test.each([
  ["text_kept_verbatim", P("timezone"), " UTC ", { ok: true, value: " UTC " }],
  [
    "list_trims_crlf_and_blank_lines",
    P("worlds"),
    "main\r\n\n isekai \n",
    { ok: true, value: ["main", "isekai"] },
  ],
  ["number_list_accepts_plus_sign", P("session_days"), "1\n+3", { ok: true, value: [1, 3] }],
  ["number_list_rejects_negative_line", P("session_days"), "1\n-2", { ok: false, error: null }],
  [
    "number_rejects_unsafe_integer",
    P("window_days"),
    "9007199254740993",
    { ok: false, error: null },
  ],
  ["number_rejects_empty", P("live_minutes"), "", { ok: false, error: null }],
  ["number_accepts_digits", P("live_minutes"), "30", { ok: true, value: 30 }],
  ["unknown_path_rejected", P("enabled"), "true", { ok: false, error: null }],
])("submitted_value_%s", (_label, path, input, expected) => {
  expect<unknown>(submittedValue(path, input)).toEqual(expected);
});
