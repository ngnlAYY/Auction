// 用数据库时间核对外部访问暂停的意图与到期重读。

import { describe, expect, test } from "bun:test";
import type { RuntimeSwitchListResponse } from "@auction/contracts/dto/admin/runtime-switches";

import { valueAt } from "../../api/api-request-fixture";
import { adminFixtureBody } from "../../api/contract-text-fixture";
import { prepareExternalAccessPauseOnce } from "../../api/runtime-switches";
import {
  elapsedSnapshotMillis,
  formatTimestamp,
  pauseExpiry,
  pauseRefreshMillis,
  pauseState,
} from "./runtime-switches-values";

function snapshot(
  operation: string,
  expiresAt: string | null,
  databaseTime: string,
): RuntimeSwitchListResponse {
  return {
    database_time: databaseTime,
    database_intent: [
      {
        name: "external_access_paused",
        revision: 7,
        operation,
        value: operation === "set" ? true : null,
        expires_at: expiresAt,
        actor_id: "operator",
        entrypoint: "cli",
        reason: "drill",
      },
    ],
    admin_last_success_age_seconds: 1,
    admin_applied: [],
  };
}

describe("runtime switch values", () => {
  test("indefinite_pause_stays_paused_and_offers_resume", () => {
    const now = "2026-11-19T00:00:00Z";
    expect(pauseState(snapshot("set", null, now))).toEqual({
      revision: 7,
      paused: true,
      pausedUntil: null,
    });
  });

  test("timed_pause_is_active_until_database_time_reaches_expiry", () => {
    const now = "2026-11-19T00:00:00Z";
    const until = "2026-11-19T02:00:00Z";
    const active = pauseState(snapshot("set", until, now));
    expect(active).toEqual({
      revision: 7,
      paused: true,
      pausedUntil: 1_795_053_600_000_000_000n,
    });
    expect(pauseState(snapshot("set", "2026-11-18T23:59:59Z", now))).toEqual({
      revision: 7,
      paused: false,
      pausedUntil: null,
    });
  });

  test("cleared_or_missing_switch_is_not_paused", () => {
    const now = "2026-11-19T00:00:00Z";
    expect(pauseState(snapshot("clear", null, now))).toEqual({
      revision: 7,
      paused: false,
      pausedUntil: null,
    });
    const empty: RuntimeSwitchListResponse = {
      database_time: now,
      database_intent: [],
      admin_last_success_age_seconds: null,
      admin_applied: [],
    };
    expect(pauseState(empty)).toEqual({ revision: 0, paused: false, pausedUntil: null });
  });

  test("timed_pause_refresh_uses_database_time_and_rounds_up", () => {
    const databaseTime = "2023-11-14T22:13:20Z";
    const until = "2023-11-14T22:13:20.010300Z";
    expect(pauseRefreshMillis(snapshot("set", until, databaseTime))).toBe(11);
    expect(pauseRefreshMillis(snapshot("set", until, until))).toBeNull();
  });

  test("pause_expiry_counts_whole_seconds_from_the_database_read_time", () => {
    const readAt = "2026-11-19T00:00:00.900000Z";
    const text = (hours: number, elapsed: number) => {
      const expiry = pauseExpiry(hours, readAt, elapsed);
      return expiry === null ? null : formatTimestamp(expiry, true);
    };
    expect(text(2, 0)).toBe("2026-11-19T02:00:00Z");
    expect(text(2, 90_999)).toBe("2026-11-19T02:01:30Z");
    expect(pauseExpiry(2, "not-a-time", 0)).toBeNull();
  });

  test("elapsed_time_covers_system_sleep_and_never_runs_backwards", () => {
    const since = { monotonic: 1_000, wall: 50_000 };
    // 睡眠期间单调时钟停走，墙上时钟补足经过的时长。
    expect(elapsedSnapshotMillis(since, { monotonic: 1_500, wall: 3_650_000 })).toBe(3_600_000);
    // 墙上时钟被校回过去时只采用单调时钟的增量。
    expect(elapsedSnapshotMillis(since, { monotonic: 6_000, wall: 10_000 })).toBe(5_000);
    expect(elapsedSnapshotMillis(since, { monotonic: 1_000, wall: 10_000 })).toBe(0);
  });

  test("frozen_pause_expiry_matches_the_server_timestamp_round_trip_vector", () => {
    // 该整秒时刻由 Rust 契约测试解析再序列化逐字节核对；页面冻结的期限必须写出同一文本，
    // 回执才能按字符串比对。
    const text = valueAt(
      adminFixtureBody("consignment-quarantine-active"),
      "/data/observations/0/observed_at",
    );
    if (typeof text !== "string") {
      throw new Error("样本缺少整秒时刻");
    }
    const frozen = formatTimestamp(BigInt(Date.parse(text)) * 1_000_000n, true);
    expect(frozen).toBe(text);
    const commandId = "00000000-0000-4000-8000-000000000002";
    const prepared = prepareExternalAccessPauseOnce({
      commandId,
      expectedRevision: 0,
      paused: true,
      expiresAt: frozen,
      reason: "drill",
    })(commandId);
    expect(prepared.ok && prepared.value.attempt.expiresAt).toBe(text);
  });

  test("indefinite_or_cleared_pause_never_schedules_expiry_refresh", () => {
    const now = "2023-11-14T22:13:20Z";
    expect(pauseRefreshMillis(snapshot("set", null, now))).toBeNull();
    expect(pauseRefreshMillis(snapshot("clear", null, now))).toBeNull();
  });
});
