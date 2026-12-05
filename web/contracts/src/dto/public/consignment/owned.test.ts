// 验证本人挂单解析进度与寄售费率标量的线协议。

import { expect, test } from "bun:test";

import { decode, struct } from "../../../wire";
import { readResponse } from "./consignment-fixture";
import { LookupProgressSchema } from "./owned";
import { ListingFeeBpsSchema } from "./scalar";

const OWNED = "public/consignment-owned-listing.json";

test("解析进度拒绝越界、未知原因、缺失的可空键与租约字段", async () => {
  const { data } = await readResponse(
    OWNED,
    struct({ view: struct({ progress: LookupProgressSchema }) }),
  );
  const { progress } = data.view;
  expect(
    decode(LookupProgressSchema, { ...progress, next_attempt_at: null, last_reason: null }).ok,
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
    expect(decode(LookupProgressSchema, invalid).ok).toBe(false);
  }
});

test("寄售费率接受 9999 并拒绝 -1 和 10000", () => {
  expect(decode(ListingFeeBpsSchema, -1).ok).toBe(false);
  expect(decode(ListingFeeBpsSchema, 9_999)).toEqual({ ok: true, value: 9_999 });
  expect(decode(ListingFeeBpsSchema, 10_000).ok).toBe(false);
});
