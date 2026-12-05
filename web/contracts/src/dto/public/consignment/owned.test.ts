// 验证本人挂单解析进度与寄售费率标量的线协议。

import { expect, test } from "bun:test";

import * as v from "valibot";

import { decode } from "../../../wire";
import { readFixture } from "./consignment-fixture";
import { ListingViewV2Schema } from "./listing-v2";
import { LookupProgressSchema } from "./owned";
import { ListingFeeBpsSchema } from "./scalar";

const VIEWS = "public/consignment-listing-views-v2.json";

test("解析进度拒绝越界、未知原因、缺失的可空键与租约字段", async () => {
  const views = await readFixture(VIEWS, v.array(ListingViewV2Schema));
  const resolving = views.find((view) => view.kind === "resolving");
  if (resolving?.kind !== "resolving") throw new Error("视图夹具须有解析中视图");
  const { progress } = resolving;
  // 夹具的两个可空键都是 null；非空的下次尝试时刻与暂时失败分类同样接受。
  expect(
    decode(LookupProgressSchema, {
      ...progress,
      next_attempt_at: "2026-11-20T18:00:00Z",
      last_reason: "source_timeout",
    }).ok,
  ).toBe(true);
  const { next_attempt_at: _nextAttempt, ...missingNextAttempt } = progress;
  const { last_reason: _lastReason, ...missingLastReason } = progress;
  for (const invalid of [
    missingNextAttempt,
    missingLastReason,
    { ...progress, attempts: -1 },
    { ...progress, attempts: 7 },
    { ...progress, attempts: 0.5 },
    { ...progress, max_attempts: 7 },
    { ...progress, last_reason: "future_reason" },
    { ...progress, last_reason: "owner_mismatch" },
    { ...progress, paused: "false" },
    { ...progress, token: "fixture-only" },
  ]) {
    expect(decode(LookupProgressSchema, invalid).ok, JSON.stringify(invalid)).toBe(false);
  }
});

test("寄售费率接受 9999 并拒绝 -1 和 10000", () => {
  expect(decode(ListingFeeBpsSchema, -1).ok).toBe(false);
  expect(decode(ListingFeeBpsSchema, 9_999)).toEqual({ ok: true, value: 9_999 });
  expect(decode(ListingFeeBpsSchema, 10_000).ok).toBe(false);
});
