// 与后端字符串语义对齐的文本原语：排序按 Unicode 码点，长度按 UTF-8 字节，一位小数按取偶舍入。
// JS 的 `<`、`>` 与 `sort()` 按 UTF-16 码元比较，对 U+10000 以上的字符与后端的顺序相反；
// `text.length` 是码元数，不是后端长度上限所用的字节数。

/** 按 Unicode 码点比较两个字符串，结果与后端字符串的 `cmp`（UTF-8 字节序）一致。 */
export function compareText(left: string, right: string): -1 | 0 | 1 {
  let leftIndex = 0;
  let rightIndex = 0;
  while (leftIndex < left.length && rightIndex < right.length) {
    const leftPoint = left.codePointAt(leftIndex) ?? 0;
    const rightPoint = right.codePointAt(rightIndex) ?? 0;
    if (leftPoint !== rightPoint) {
      return leftPoint < rightPoint ? -1 : 1;
    }
    leftIndex += leftPoint > 0xffff ? 2 : 1;
    rightIndex += rightPoint > 0xffff ? 2 : 1;
  }
  if (leftIndex < left.length) {
    return 1;
  }
  return rightIndex < right.length ? -1 : 0;
}

/** 字符串的 UTF-8 字节数，对应后端的 `str::len`；避免为测长分配 `Uint8Array`。 */
export function utf8ByteLength(text: string): number {
  let bytes = 0;
  for (let index = 0; index < text.length; index += 1) {
    const code = text.charCodeAt(index);
    if (code < 0x80) {
      bytes += 1;
    } else if (code < 0x800) {
      bytes += 2;
    } else if (code >= 0xd800 && code <= 0xdbff) {
      const next = index + 1 < text.length ? text.charCodeAt(index + 1) : 0;
      if (next >= 0xdc00 && next <= 0xdfff) {
        bytes += 4;
        index += 1;
      } else {
        // 孤立代理项与 TextEncoder 一致替换为 U+FFFD（3 字节）。
        bytes += 3;
      }
    } else {
      bytes += 3;
    }
  }
  return bytes;
}

/** 非空且全部为 ASCII 数字；符号、空白、小数点与全角数字都不算。 */
export function isAsciiDigits(value: string): boolean {
  if (value.length === 0) {
    return false;
  }
  for (let index = 0; index < value.length; index += 1) {
    const code = value.charCodeAt(index);
    if (code < 48 || code > 57) {
      return false;
    }
  }
  return true;
}

/** 判定 UTF-16 码元是否属于 Rust `str::trim`（`White_Space` 子集）；不吞 `\uFEFF`。 */
export function isRustWhitespaceCode(code: number): boolean {
  return (
    (code >= 0x09 && code <= 0x0d) ||
    code === 0x20 ||
    code === 0x85 ||
    code === 0xa0 ||
    code === 0x1680 ||
    (code >= 0x2000 && code <= 0x200a) ||
    code === 0x2028 ||
    code === 0x2029 ||
    code === 0x202f ||
    code === 0x205f ||
    code === 0x3000
  );
}

/** 判定单个字符是否属于 Rust `str::trim` 空白集合。 */
export function isRustWhitespace(character: string): boolean {
  const code = character.charCodeAt(0);
  return !Number.isNaN(code) && isRustWhitespaceCode(code);
}

/** 去掉字符串首尾与 Rust `str::trim` 一致的空白字符（不接受 `\uFEFF`）。 */
export function rustTrim(value: string): string {
  let start = 0;
  let end = value.length;
  while (start < end && isRustWhitespaceCode(value.charCodeAt(start))) {
    start += 1;
  }
  while (end > start && isRustWhitespaceCode(value.charCodeAt(end - 1))) {
    end -= 1;
  }
  return value.slice(start, end);
}

/** 去掉字符串开头与 Rust `str::trim_start` 一致的空白字符。 */
export function rustTrimStart(value: string): string {
  let start = 0;
  while (start < value.length && isRustWhitespaceCode(value.charCodeAt(start))) {
    start += 1;
  }
  return value.slice(start);
}

/** 保留一位小数，恰好平分时取偶，与后端 `{:.1}` 的有限值输出逐字节一致。 */
export function formatOneDecimal(value: number): string {
  const magnitude = Math.abs(value);
  // 二进制浮点里一位小数的恰好平分只出现在小数部分为 .25 或 .75 的值上：.75 时 toFixed
  // 进到偶数，与取偶相同；.25 时 toFixed 进到奇数，取偶应舍去。整数部分直接取 trunc，
  // 不乘 10，避免 2^49 以上的量级丢精度。
  if (magnitude % 1 === 0.25) {
    return `${value < 0 ? "-" : ""}${Math.trunc(magnitude)}.2`;
  }
  // toFixed 从 1e21 起改用指数写法；这一量级的 f64 都是整数，按十进制整数补一位小数。
  if (magnitude >= 1e21 && magnitude !== Number.POSITIVE_INFINITY) {
    return `${BigInt(value)}.0`;
  }
  return value.toFixed(1);
}

/** Unicode 类别 Cc；不带 `g` 标志，`test` 无状态。 */
const CONTROL_CHARACTER = /\p{Cc}/u;

/** 是否含控制字符，对应后端 `char::is_control`。 */
export function hasControlCharacter(value: string): boolean {
  return CONTROL_CHARACTER.test(value);
}

/** 与 Rust `str::eq_ignore_ascii_case` 一致：只折叠 A-Z，非 ASCII 字符必须完全相同。 */
export function asciiEqualsIgnoreCase(left: string, right: string): boolean {
  if (left.length !== right.length) {
    return false;
  }
  for (let index = 0; index < left.length; index += 1) {
    if (asciiLowerCode(left.charCodeAt(index)) !== asciiLowerCode(right.charCodeAt(index))) {
      return false;
    }
  }
  return true;
}

function asciiLowerCode(code: number): number {
  return code >= 0x41 && code <= 0x5a ? code + 0x20 : code;
}

/** 按 Rust `str::lines` 切行：以 `\n` 分行并去掉该行的 `\r\n` 结尾，末尾换行不产生空行；
 * 没有换行结尾的最后一行保留行尾 `\r`。 */
export function rustLines(value: string): string[] {
  if (value.length === 0) {
    return [];
  }
  const pieces = value.split("\n");
  const endsWithNewline = value.endsWith("\n");
  if (endsWithNewline) {
    pieces.pop();
  }
  return pieces.map((line, index) => {
    const terminated = index < pieces.length - 1 || endsWithNewline;
    return terminated && line.endsWith("\r") ? line.slice(0, -1) : line;
  });
}
