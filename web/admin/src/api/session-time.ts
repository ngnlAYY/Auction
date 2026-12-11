// Admin 会话时间解析：严格 RFC 3339 与 HTTP IMF-fixdate。
// 会话时刻保留完整纪元纳秒，截止比较与投影排序不能因提前截断而改变；
// 只有求得服务端剩余时长后才向零截断为毫秒。

import { daysFromCivil, daysInMonth, parseStrictRfc3339 } from "@auction/contracts/wire/timestamp";
import { rustTrim } from "@auction/web-shared/text";

/** `Retry-After` 为秒数或 IMF-fixdate；绝对日期以同一响应的 Date 为基准，缺 Date 时无法计算。 */
export function retryAfterMillis(
  retryAfter: string | null,
  serverDate: string | null,
): number | null {
  if (retryAfter === null) {
    return null;
  }
  const trimmed = rustTrim(retryAfter);
  if (trimmed !== "" && /^[0-9]+$/.test(trimmed)) {
    return saturatingMillis(trimmed);
  }
  const deadline = parseImfFixdateMillis(trimmed);
  // 只修剪 `Retry-After`；响应 Date 直接交给 IMF-fixdate 解析。
  const sent = serverDate === null ? null : parseImfFixdateMillis(serverDate);
  if (deadline === null || sent === null) {
    return null;
  }
  return Math.max(deadline - sent, 0);
}

const U64_MAX = 18_446_744_073_709_551_615n;

/** u64 秒乘以 1000 的饱和解析；按 u64 运算，最后一步才转成 number。 */
function saturatingMillis(digits: string): number {
  const parsed = BigInt(digits);
  const seconds = parsed > U64_MAX ? U64_MAX : parsed;
  const millis = seconds > U64_MAX / 1_000n ? U64_MAX : seconds * 1_000n;
  return Number(millis);
}

const TIMESTAMP_MIN_MILLIS = utcBoundMillis(-9999, 1, 2, 1, 59, 59, 0);
const TIMESTAMP_MAX_MILLIS = utcBoundMillis(9999, 12, 30, 22, 0, 0, 999);

export { parseStrictRfc3339 };

const IMF_WEEKDAYS: readonly string[] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
const IMF_MONTHS: readonly string[] = [
  "Jan",
  "Feb",
  "Mar",
  "Apr",
  "May",
  "Jun",
  "Jul",
  "Aug",
  "Sep",
  "Oct",
  "Nov",
  "Dec",
];

/** 严格 IMF-fixdate（`Sun, 06 Nov 1994 08:49:37 GMT`）解析为 UTC 毫秒。 */
function parseImfFixdateMillis(text: string): number | null {
  if (text.length !== 29 || !isAscii(text)) {
    return null;
  }
  if (text[3] !== "," || text[4] !== " " || text[7] !== " " || text[11] !== " ") {
    return null;
  }
  if (text[16] !== " " || text[19] !== ":" || text[22] !== ":" || text[25] !== " ") {
    return null;
  }
  if (text.slice(26) !== "GMT") {
    return null;
  }
  const weekday = IMF_WEEKDAYS.indexOf(text.slice(0, 3));
  const month = IMF_MONTHS.indexOf(text.slice(8, 11));
  const day = parseDigits(text, 5, 2);
  const year = parseDigits(text, 12, 4);
  const hour = parseDigits(text, 17, 2);
  const minute = parseDigits(text, 20, 2);
  const second = parseDigits(text, 23, 2);
  if (
    weekday < 0 ||
    month < 0 ||
    day === null ||
    year === null ||
    hour === null ||
    minute === null ||
    second === null ||
    day < 1 ||
    day > daysInMonth(year, month + 1) ||
    hour > 23 ||
    minute > 59 ||
    second > 59
  ) {
    return null;
  }
  const millis = utcBoundMillis(year, month + 1, day, hour, minute, second, 0);
  if (millis < TIMESTAMP_MIN_MILLIS || millis > TIMESTAMP_MAX_MILLIS) {
    return null;
  }
  const actualWeekday = new Date(millis).getUTCDay();
  const expectedWeekday = weekday === 6 ? 0 : weekday + 1;
  if (actualWeekday !== expectedWeekday) {
    return null;
  }
  return millis;
}

function parseDigits(text: string, start: number, length: number): number | null {
  if (start + length > text.length) {
    return null;
  }
  let value = 0;
  for (let index = start; index < start + length; index += 1) {
    const code = text.charCodeAt(index);
    if (code < 0x30 || code > 0x39) {
      return null;
    }
    value = value * 10 + (code - 0x30);
  }
  return value;
}

function isAscii(text: string): boolean {
  for (let index = 0; index < text.length; index += 1) {
    if (text.charCodeAt(index) > 0x7f) {
      return false;
    }
  }
  return true;
}

function utcBoundMillis(
  year: number,
  month: number,
  day: number,
  hour: number,
  minute: number,
  second: number,
  millisecond: number,
): number {
  return (
    daysFromCivil(year, month, day) * 86_400_000 +
    hour * 3_600_000 +
    minute * 60_000 +
    second * 1_000 +
    millisecond
  );
}
