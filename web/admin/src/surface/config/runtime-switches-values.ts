// 运行时开关卡片的值解析、时刻格式化与暂停期限计算；与卡片视图分离，便于逐函数核对。

import type { RuntimeSwitchListResponse } from "@auction/contracts/dto/admin/runtime-switches";
import { padTwo } from "@auction/contracts/wire/timestamp";
import { t } from "@auction/web-shared/ui/i18n";

import { EXTERNAL_ACCESS_PAUSE_MAX_REASON_BYTES } from "../../api/runtime-switches";

export const PAUSE_HOURS: readonly number[] = [1, 2, 6, 24, 72, 168];

const UINT64_MAX = 18_446_744_073_709_551_615n;
const NANOS_PER_SECOND = 1_000_000_000n;
const TIMESTAMP_MIN_SECONDS = -377_705_023_201n;
const TIMESTAMP_MAX_SECONDS = 253_402_207_200n;

/** 从数据库最新意图读取暂停版本、是否仍暂停与期限；期限以数据库读取时刻判断，不用浏览器时钟。 */
export function pauseState(data: RuntimeSwitchListResponse): {
  readonly revision: number;
  readonly paused: boolean;
  readonly pausedUntil: bigint | null;
} {
  const intent = data.database_intent.find((item) => item.name === "external_access_paused");
  if (intent === undefined) {
    return { revision: 0, paused: false, pausedUntil: null };
  }
  const expiresAt = intent.expires_at === null ? null : parseTimestamp(intent.expires_at);
  const databaseTime = parseTimestamp(data.database_time);
  const setPaused = intent.operation === "set" && intent.value === true;
  const paused =
    setPaused &&
    (intent.expires_at === null ||
      (expiresAt !== null && databaseTime !== null && expiresAt > databaseTime));
  return { revision: intent.revision, paused, pausedUntil: paused ? expiresAt : null };
}

/** 定时暂停到期时唤醒读取的延时；无期限或未暂停时没有定时器。 */
export function pauseRefreshMillis(data: RuntimeSwitchListResponse): number | null {
  const state = pauseState(data);
  if (!state.paused || state.pausedUntil === null) {
    return null;
  }
  const databaseTime = parseTimestamp(data.database_time);
  if (databaseTime === null) {
    return null;
  }
  const remaining = state.pausedUntil - databaseTime;
  if (remaining <= 0n) {
    return 0;
  }
  const millis = remaining / 1_000_000n;
  const residue = remaining % 1_000_000n;
  const total = millis + (residue === 0n ? 0n : 1n);
  return total > UINT64_MAX ? null : Number(total);
}

/** 收到快照时的本机时钟读数，只用于计算之后经过的时长，不当作当前时刻。 */
export interface SnapshotClock {
  readonly monotonic: number;
  readonly wall: number;
}

export function readSnapshotClock(): SnapshotClock {
  return { monotonic: performance.now(), wall: Date.now() };
}

/**
 * 两次读数之间经过的毫秒数。单调时钟不受校时影响，但部分平台在系统睡眠期间停走；取两者中
 * 较大的增量，唤醒后算出的暂停期限不会提前。
 */
export function elapsedSnapshotMillis(since: SnapshotClock, now: SnapshotClock): number {
  return Math.max(0, now.monotonic - since.monotonic, now.wall - since.wall);
}

/**
 * 首次确认时冻结的绝对期限：以读取时的数据库时刻加此后经过的时长为当前时刻，浏览器时钟偏差
 * 不改变实际暂停时长。读取时刻无法解析或超出 Timestamp 范围时返回 `null`，调用方不进入确认。
 */
export function pauseExpiry(
  hours: number,
  databaseTime: string,
  elapsedMillis: number,
): bigint | null {
  const readAt = parseTimestamp(databaseTime);
  if (!Number.isSafeInteger(hours) || readAt === null) {
    return null;
  }
  const seconds = BigInt(hours) * 3_600n;
  const nowSeconds =
    floorTimestampParts(readAt).seconds + BigInt(Math.floor(elapsedMillis / 1_000));
  const expires = nowSeconds + seconds;
  return expires < TIMESTAMP_MIN_SECONDS || expires > TIMESTAMP_MAX_SECONDS
    ? null
    : expires * NANOS_PER_SECOND;
}

export function reasonErrorText(): string {
  return t("admin-pause-reason-invalid", {
    maximum: EXTERNAL_ACCESS_PAUSE_MAX_REASON_BYTES,
  });
}

/** 下拉值解析：只接受十进制整数，并限定在卡片提供的暂停时长内；其他值回落为 2 小时。 */
export function parsePauseHours(value: string): number | null {
  if (!/^[+-]?[0-9]+$/u.test(value)) {
    return null;
  }
  const hours = Number(value);
  return Number.isSafeInteger(hours) && PAUSE_HOURS.includes(hours) ? hours : null;
}

const TIMESTAMP_PATTERN = /^(.*?)(?:\.(\d{1,9}))?(Z|z|[Uu][Tt][Cc]|[+-]\d{2}:?\d{2})$/u;

/** 宽松 RFC 3339 时刻转成 UTC 纪元纳秒；只用于比较和格式化服务端时刻。 */
function parseTimestamp(text: string): bigint | null {
  const match = TIMESTAMP_PATTERN.exec(text);
  if (match === null) {
    return null;
  }
  const base = match[1] ?? "";
  const fraction = match[2] ?? "";
  const zone = match[3] ?? "";
  const milliseconds = Date.parse(`${base}${zone.toUpperCase() === "UTC" ? "Z" : zone}`);
  if (!Number.isFinite(milliseconds)) {
    return null;
  }
  return BigInt(milliseconds) * 1_000_000n + BigInt(fraction.padEnd(9, "0"));
}

/** `Timestamp::to_rfc3339` / `to_rfc3339_opts(AutoSi, true)` 的 UTC 文本。 */
export function formatTimestamp(value: bigint, useZ: boolean): string | null {
  const parts = floorTimestampParts(value);
  const epochSecond = Number(parts.seconds);
  if (!Number.isSafeInteger(epochSecond)) {
    return null;
  }
  const date = new Date(epochSecond * 1_000);
  if (!Number.isFinite(date.getTime())) {
    return null;
  }
  const year = date.getUTCFullYear();
  if (year < -9_999 || year > 9_999) {
    return null;
  }
  const yearText = year < 0 ? `-${String(-year).padStart(4, "0")}` : String(year).padStart(4, "0");
  return (
    `${yearText}-${padTwo(date.getUTCMonth() + 1)}-${padTwo(date.getUTCDate())}` +
    `T${padTwo(date.getUTCHours())}:${padTwo(date.getUTCMinutes())}:${padTwo(date.getUTCSeconds())}` +
    `${fractionText(parts.nanosecond)}${useZ ? "Z" : "+00:00"}`
  );
}

function floorTimestampParts(value: bigint): {
  readonly seconds: bigint;
  readonly nanosecond: bigint;
} {
  let seconds = value / NANOS_PER_SECOND;
  let nanosecond = value % NANOS_PER_SECOND;
  if (nanosecond < 0n) {
    seconds -= 1n;
    nanosecond += NANOS_PER_SECOND;
  }
  return { seconds, nanosecond };
}

function fractionText(nanosecond: bigint): string {
  if (nanosecond === 0n) {
    return "";
  }
  if (nanosecond % 1_000_000n === 0n) {
    return `.${String(nanosecond / 1_000_000n).padStart(3, "0")}`;
  }
  if (nanosecond % 1_000n === 0n) {
    return `.${String(nanosecond / 1_000n).padStart(6, "0")}`;
  }
  return `.${String(nanosecond).padStart(9, "0")}`;
}

export function displayTimestamp(text: string | null): string {
  if (text === null) {
    return "—";
  }
  const parsed = parseTimestamp(text);
  const formatted = parsed === null ? null : formatTimestamp(parsed, false);
  return formatted ?? "—";
}
