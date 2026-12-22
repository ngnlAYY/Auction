// HTTP 日期（IMF-fixdate）的严格解析与后端 `auction_time::Timestamp` 的毫秒边界。
// 两端读取 `Date` 与 `Retry-After` 共用这一份语法，不使用宽松的 `Date.parse`。

import { daysFromCivil, daysInMonth } from "@auction/contracts/wire/timestamp";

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
const IMF_FIXDATE_LENGTH = 29;

// 与 `auction-time` 的 jiff Timestamp 边界一致：-9999-01-02T01:59:59Z 至
// 9999-12-30T22:00:00.999999999Z；毫秒值按 floor 计算。
/** 可表示的最早时刻（Unix 毫秒）。 */
export const TIMESTAMP_MIN_MILLIS = utcBoundMillis(-9999, 1, 2, 1, 59, 59, 0);
/** 可表示的最晚时刻（Unix 毫秒）。 */
export const TIMESTAMP_MAX_MILLIS = utcBoundMillis(9999, 12, 30, 22, 0, 0, 999);

/** 严格 IMF-fixdate（`Sun, 06 Nov 1994 08:49:37 GMT`）解析为 UTC 毫秒；形状、取值范围或星期与
 * 日期不符时返回 `null`。 */
export function parseImfFixdate(text: string): number | null {
  if (text.length !== IMF_FIXDATE_LENGTH || !isAscii(text)) {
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
  // `getUTCDay` 以周日为 0，星期表以周一为首。
  const actualWeekday = (new Date(millis).getUTCDay() + 6) % 7;
  return actualWeekday === weekday ? millis : null;
}

function parseDigits(text: string, start: number, length: number): number | null {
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

/** 后端按字节切片；只有 ASCII 时 UTF-16 位置才与字节位置一致。 */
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
