// 后端 `auction_time::Timestamp` 的线上表示：校验宽松 RFC 3339，并保留收到时的原始字符串。

import * as v from "valibot";

// 与 jiff::Timestamp::MIN/MAX 对应的 Unix 秒；边界已预留任何合法偏移仍可落回民用日期范围。
const MAX_TIMESTAMP_SECONDS = 253_402_207_200;
const MIN_TIMESTAMP_SECONDS = -377_705_023_201;

function isAsciiDigitCode(code: number): boolean {
  return code >= 0x30 && code <= 0x39;
}

function isRustWhitespaceCode(code: number): boolean {
  return (
    (code >= 0x0009 && code <= 0x000d) ||
    code === 0x0020 ||
    code === 0x0085 ||
    code === 0x00a0 ||
    code === 0x1680 ||
    (code >= 0x2000 && code <= 0x200a) ||
    code === 0x2028 ||
    code === 0x2029 ||
    code === 0x202f ||
    code === 0x205f ||
    code === 0x3000
  );
}

function skipRustWhitespace(text: string, index: number): number {
  while (index < text.length && isRustWhitespaceCode(text.charCodeAt(index))) {
    index += 1;
  }
  return index;
}

function matchesUtcKeyword(text: string, index: number): boolean {
  if (index + 3 > text.length) {
    return false;
  }
  const c0 = text.charCodeAt(index);
  const c1 = text.charCodeAt(index + 1);
  const c2 = text.charCodeAt(index + 2);
  return (
    (c0 === 0x75 || c0 === 0x55) && (c1 === 0x74 || c1 === 0x54) && (c2 === 0x63 || c2 === 0x43)
  );
}

/** 原地扫描无符号十进制整数，避免切分 `.slice()` 与分配 `{ rest, value }` 对象。 */
const CURSOR = { index: 0, value: 0 };

function readNumberAt(text: string, start: number, min: number, max: number): boolean {
  if (start + min > text.length) {
    return false;
  }
  let value = 0;
  let consumed = 0;
  const limit = Math.min(text.length - start, max);
  while (consumed < limit) {
    const code = text.charCodeAt(start + consumed);
    if (!isAsciiDigitCode(code)) {
      if (consumed < min) {
        return false;
      }
      break;
    }
    const digit = code - 48;
    if (value > (Number.MAX_SAFE_INTEGER - digit) / 10) {
      return false;
    }
    value = value * 10 + digit;
    consumed += 1;
  }
  if (consumed < min) {
    return false;
  }
  CURSOR.index = start + consumed;
  CURSOR.value = value;
  return true;
}

function parseTwoDigitsAt(text: string, start: number): number {
  if (start + 2 > text.length) {
    return -1;
  }
  const d0 = text.charCodeAt(start) - 48;
  const d1 = text.charCodeAt(start + 1) - 48;
  if (d0 < 0 || d0 > 9 || d1 < 0 || d1 > 9) {
    return -1;
  }
  return d0 * 10 + d1;
}

/** 公历闰年。 */
export function isLeapYear(year: number): boolean {
  return year % 4 === 0 && (year % 100 !== 0 || year % 400 === 0);
}

/** 公历某年某月的天数；`month` 取 1–12。 */
export function daysInMonth(year: number, month: number): number {
  if (month === 2) {
    return isLeapYear(year) ? 29 : 28;
  }
  if (month === 4 || month === 6 || month === 9 || month === 11) {
    return 30;
  }
  return 31;
}

/** 公历日期到 1970-01-01 起算的天数；与后端日期运算一致，不受宿主 Date 的两位年份规则影响。 */
export function daysFromCivil(year: number, month: number, day: number): number {
  const adjustedYear = year - (month <= 2 ? 1 : 0);
  const era = Math.floor(adjustedYear / 400);
  const yearOfEra = adjustedYear - era * 400;
  const adjustedMonth = month + (month > 2 ? -3 : 9);
  const dayOfYear = Math.floor((153 * adjustedMonth + 2) / 5) + day - 1;
  const dayOfEra =
    yearOfEra * 365 + Math.floor(yearOfEra / 4) - Math.floor(yearOfEra / 100) + dayOfYear;
  return era * 146_097 + dayOfEra - 719_468;
}

/** RFC 3339 文本里月、日、时、分、秒的两位补零。 */
export function padTwo(value: number): string {
  return String(value).padStart(2, "0");
}

function parseTimezoneOffsetAt(text: string, start: number): boolean {
  if (start >= text.length) {
    return false;
  }
  const first = text.charCodeAt(start);
  if (first === 0x5a || first === 0x7a) {
    CURSOR.index = start + 1;
    CURSOR.value = 0;
    return true;
  }
  if (matchesUtcKeyword(text, start)) {
    CURSOR.index = start + 3;
    CURSOR.value = 0;
    return true;
  }
  const negative = first === 0x2d || first === 0x2212;
  if (first !== 0x2b && !negative) {
    return false;
  }
  const hours = parseTwoDigitsAt(text, start + 1);
  if (hours < 0) {
    return false;
  }
  let pos = start + 3;
  while (pos < text.length) {
    const code = text.charCodeAt(pos);
    if (code !== 0x3a && !isRustWhitespaceCode(code)) {
      break;
    }
    pos += 1;
  }
  const minutes = parseTwoDigitsAt(text, pos);
  if (minutes < 0 || minutes > 59) {
    return false;
  }
  const seconds = hours * 3_600 + minutes * 60;
  if (seconds >= 86_400) {
    return false;
  }
  CURSOR.index = pos + 2;
  CURSOR.value = negative ? -seconds : seconds;
  return true;
}

function isRelaxedRfc3339Timestamp(text: string): boolean {
  let pos = skipRustWhitespace(text, 0);

  let negativeYear = false;
  let signedYear = false;
  const signCode = text.charCodeAt(pos);
  if (signCode === 0x2d) {
    negativeYear = true;
    signedYear = true;
    pos += 1;
  } else if (signCode === 0x2b) {
    signedYear = true;
    pos += 1;
  }
  if (!readNumberAt(text, pos, 1, signedYear ? Number.POSITIVE_INFINITY : 4)) {
    return false;
  }
  const year = negativeYear ? -CURSOR.value : CURSOR.value;
  if (year < -9_999 || year > 9_999) {
    return false;
  }

  pos = skipRustWhitespace(text, CURSOR.index);
  if (text.charCodeAt(pos) !== 0x2d) {
    return false;
  }
  pos = skipRustWhitespace(text, pos + 1);
  if (!readNumberAt(text, pos, 1, 2) || CURSOR.value < 1 || CURSOR.value > 12) {
    return false;
  }
  const month = CURSOR.value;

  pos = skipRustWhitespace(text, CURSOR.index);
  if (text.charCodeAt(pos) !== 0x2d) {
    return false;
  }
  pos = skipRustWhitespace(text, pos + 1);
  if (
    !readNumberAt(text, pos, 1, 2) ||
    CURSOR.value < 1 ||
    CURSOR.value > daysInMonth(year, month)
  ) {
    return false;
  }
  const day = CURSOR.value;

  pos = CURSOR.index;
  const delimiter = text.charCodeAt(pos);
  if (delimiter !== 0x54 && delimiter !== 0x74 && delimiter !== 0x20) {
    return false;
  }
  pos = skipRustWhitespace(text, pos + 1);
  if (!readNumberAt(text, pos, 1, 2) || CURSOR.value > 23) {
    return false;
  }
  const hour = CURSOR.value;

  pos = skipRustWhitespace(text, CURSOR.index);
  if (text.charCodeAt(pos) !== 0x3a) {
    return false;
  }
  pos = skipRustWhitespace(text, pos + 1);
  if (!readNumberAt(text, pos, 1, 2) || CURSOR.value > 59) {
    return false;
  }
  const minute = CURSOR.value;

  pos = skipRustWhitespace(text, CURSOR.index);
  if (text.charCodeAt(pos) !== 0x3a) {
    return false;
  }
  pos = skipRustWhitespace(text, pos + 1);
  // 闰秒（第 60 秒）无法用 UTC 时刻表示，后端也在语法检查后拒绝；这里直接失败关闭。
  if (!readNumberAt(text, pos, 1, 2) || CURSOR.value >= 60) {
    return false;
  }
  const second = CURSOR.value;
  pos = CURSOR.index;

  if (text.charCodeAt(pos) === 0x2e) {
    pos += 1;
    if (!readNumberAt(text, pos, 1, 9)) {
      return false;
    }
    pos = CURSOR.index;
    while (pos < text.length && isAsciiDigitCode(text.charCodeAt(pos))) {
      pos += 1;
    }
  }

  pos = skipRustWhitespace(text, pos);
  if (!parseTimezoneOffsetAt(text, pos)) {
    return false;
  }
  if (skipRustWhitespace(text, CURSOR.index) !== text.length) {
    return false;
  }

  const localSeconds =
    daysFromCivil(year, month, day) * 86_400 + hour * 3_600 + minute * 60 + second;
  const utcSeconds = localSeconds - CURSOR.value;
  return utcSeconds >= MIN_TIMESTAMP_SECONDS && utcSeconds <= MAX_TIMESTAMP_SECONDS;
}

/** 后端 `auction_time::Timestamp`：接受宽松 RFC 3339，输出保持原始字符串。 */
export const timestamp = v.pipe(
  v.string(),
  v.check(isRelaxedRfc3339Timestamp, "必须是 RFC 3339 时刻"),
);

const STRICT_RFC3339 =
  /^(\d{4})-(\d{2})-(\d{2})[Tt ](\d{2}):(\d{2}):(\d{2})(?:\.(\d+))?(?:[Zz]|([+\-\u2212])(\d{2}):(\d{2}))$/;

/** 严格 RFC 3339 解析，返回纪元纳秒；字段定宽 ASCII、无闰秒、偏移必须是 `Z` 或 `±hh:mm`（含 U+2212 减号），
 * 与后端 `Timestamp::parse_from_rfc3339` 的定宽语法一致；超出可表示范围返回 `null`。 */
export function parseStrictRfc3339(text: string): bigint | null {
  const match = STRICT_RFC3339.exec(text);
  if (match === null) return null;
  const field = (index: number): number => Number(match[index] ?? 0);
  const [year, month, day, hour, minute, second] = [1, 2, 3, 4, 5, 6].map(field) as [
    number,
    number,
    number,
    number,
    number,
    number,
  ];
  if (month < 1 || month > 12 || day < 1 || day > daysInMonth(year, month)) return null;
  if (hour > 23 || minute > 59 || second > 59 || field(10) > 59) return null;
  const offset = field(9) * 3_600 + field(10) * 60;
  if (offset >= 86_400) return null;
  // `Z` 没有符号捕获，偏移量记 0。
  const signedOffset = match[8] === undefined ? 0 : match[8] === "+" ? offset : -offset;
  const utcSeconds =
    daysFromCivil(year, month, day) * 86_400 + hour * 3_600 + minute * 60 + second - signedOffset;
  if (utcSeconds < MIN_TIMESTAMP_SECONDS || utcSeconds > MAX_TIMESTAMP_SECONDS) return null;
  const nanoseconds = (match[7] ?? "").slice(0, 9).padEnd(9, "0");
  return BigInt(utcSeconds) * 1_000_000_000n + BigInt(nanoseconds);
}
