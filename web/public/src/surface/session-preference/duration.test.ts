// 登录时长的精确分钟换算：小数、指数与溢出都必须与 Rust 解析一致地接受或拒绝。

import { expect, test } from "bun:test";

import { type DurationUnit, durationDraftFromSeconds, durationDraftSeconds } from "./duration";

const seconds = (amount: string, unit: DurationUnit) =>
  durationDraftSeconds({ permanent: false, amount, unit });

test("duration draft converts exact minutes to seconds and rejects every non-exact input", () => {
  // 不变量：只有整分钟且在 60 秒到 365 天内的输入才产生秒数，其余失败关闭。
  const accepted: [string, DurationUnit, number][] = [
    ["1", "minutes", 60],
    ["90", "minutes", 5400],
    ["1.5", "hours", 5400],
    [".5", "hours", 1800],
    ["1.", "minutes", 60],
    ["1e3", "minutes", 60_000],
    ["1E1", "minutes", 600],
    ["1e+1", "minutes", 600],
    ["1.5e-1", "hours", 540],
    ["1", "days", 86_400],
    ["525600", "minutes", 31_536_000],
    ["365", "days", 31_536_000],
  ];
  for (const [amount, unit, expected] of accepted) {
    expect(seconds(amount, unit), `${amount} ${unit}`).toEqual({ ok: true, value: expected });
  }
  const rejected: [string, DurationUnit][] = [
    ["", "minutes"],
    ["0", "minutes"],
    ["0.0", "hours"],
    [".", "minutes"],
    ["abc", "minutes"],
    [" 1", "minutes"],
    ["+1", "minutes"],
    ["-1", "minutes"],
    ["1.2.3", "minutes"],
    ["\u0663", "minutes"],
    ["0.5", "minutes"],
    ["1.5e-1", "minutes"],
    ["1e", "minutes"],
    ["1e1.5", "minutes"],
    ["1e2147483648", "minutes"],
    ["1e-2147483649", "minutes"],
    ["1e39", "minutes"],
    ["1e38", "minutes"],
    ["1e-39", "minutes"],
    ["340282366920938463463374607431768211456", "minutes"],
    ["1".padEnd(65, "0"), "minutes"],
    ["525601", "minutes"],
    ["366", "days"],
    ["8761", "hours"],
  ];
  for (const [amount, unit] of rejected) {
    expect(seconds(amount, unit).ok, `${amount} ${unit}`).toBe(false);
  }
});

test("permanent draft keeps null seconds and stored seconds echo as the largest exact unit", () => {
  expect(durationDraftSeconds({ permanent: true, amount: "x", unit: "days" })).toEqual({
    ok: true,
    value: null,
  });
  const echoes: [number | null, string, DurationUnit, boolean][] = [
    [null, "1", "days", true],
    [31_536_000, "365", "days", false],
    [172_800, "2", "days", false],
    [7200, "2", "hours", false],
    [5400, "90", "minutes", false],
    [60, "1", "minutes", false],
  ];
  for (const [value, amount, unit, permanent] of echoes) {
    expect(durationDraftFromSeconds(value), String(value)).toEqual({ permanent, amount, unit });
  }
});
