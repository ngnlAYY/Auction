// 仿 Rust `{:?}` 的字符串转义与控制字符清单，用于回显非法的地址原值。

const RUST_DEBUG_ESCAPED_CATEGORY = /[\p{Cc}\p{Cf}\p{Cs}\p{Co}\p{Cn}\p{Zl}\p{Zp}]/u;
const RUST_DEBUG_SPACE_SEPARATOR = /\p{Zs}/u;
const RUST_DEBUG_GRAPHEME_EXTENDED = /\p{Grapheme_Extend}/u;
const CONTROL_CHARACTER = /^\p{Cc}$/u;

type CodePointRange = number | readonly [number, number];

// Rust 1.100.0 的 `Debug` 判断与运行时 Unicode 属性的差异；按该工具链逐码点比对生成。
// 前面的表覆盖最新 Unicode 已赋予码位、旧运行时仍判为不可打印的范围。
const RUST_DEBUG_PRINTABLE_OVERRIDES: readonly CodePointRange[] = [
  0x558,
  [0x58b, 0x58c],
  0x208f,
  [0x209d, 0x209f],
  [0x20c2, 0x20c4],
  [0x2e60, 0x2e63],
  0xa7dd,
  0xa7e2,
  [0xab6c, 0xab6d],
  [0xff9e, 0xff9f],
  [0x107bb, 0x107bf],
  [0x10ec9, 0x10eca],
  [0x10ed9, 0x10eee],
  0x11b0a,
  0x11df1,
  0x1246f,
  [0x12475, 0x1247f],
  [0x12550, 0x12686],
  [0x18cd6, 0x18cda],
  [0x18d1f, 0x18d20],
  [0x18e00, 0x19191],
  [0x191a0, 0x191d2],
  [0x1b123, 0x1b128],
  0x1b168,
  [0x1ced2, 0x1ced4],
  [0x1cedd, 0x1cedf],
  [0x1cef1, 0x1cefd],
  [0x1d1eb, 0x1d1ff],
  [0x1d253, 0x1d25a],
  [0x1d25d, 0x1d25e],
  [0x1d260, 0x1d27f],
  0x1d6a6,
  [0x1db00, 0x1db1c],
  [0x1df1f, 0x1df24],
  [0x1df2b, 0x1df81],
  [0x1df90, 0x1df96],
  [0x1dfcd, 0x1dfff],
  0x1f1ae,
  0x1f6d9,
  [0x1f7da, 0x1f7db],
  [0x1f7f1, 0x1f7ff],
  [0x1fa8b, 0x1fa8d],
  0x1facc,
  0x1fadd,
  0x1faeb,
  [0x1faf9, 0x1fafa],
  0x2b81e,
  [0x3d000, 0x3fc3f],
];

// 该工具链仍转义、而运行时 Unicode 属性判为可打印的码位。
const RUST_DEBUG_ESCAPED_OVERRIDES: readonly CodePointRange[] = [[0x115f, 0x1160], 0x3164, 0xffa0];

/** Rust `Debug` 对字符串的转义：引号包裹，特殊字符与不可打印字符按 `escape_debug` 输出。 */
export function rustDebugString(value: string): string {
  let escaped = '"';
  for (const character of value) {
    escaped += escapeDebugCharacter(character);
  }
  return `${escaped}"`;
}

function escapeDebugCharacter(character: string): string {
  switch (character) {
    case "\0":
      return "\\0";
    case "\t":
      return "\\t";
    case "\r":
      return "\\r";
    case "\n":
      return "\\n";
    case "\\":
      return "\\\\";
    case '"':
      return '\\"';
    default:
      break;
  }
  if (!isRustDebugEscaped(character)) {
    return character;
  }
  return `\\u{${(character.codePointAt(0) ?? 0).toString(16)}}`;
}

function isRustDebugEscaped(character: string): boolean {
  if (character === " ") {
    return false;
  }
  const code = character.codePointAt(0) ?? 0;
  if (inCodePointRanges(code, RUST_DEBUG_ESCAPED_OVERRIDES)) {
    return true;
  }
  if (inCodePointRanges(code, RUST_DEBUG_PRINTABLE_OVERRIDES)) {
    return false;
  }
  return (
    RUST_DEBUG_ESCAPED_CATEGORY.test(character) ||
    RUST_DEBUG_SPACE_SEPARATOR.test(character) ||
    RUST_DEBUG_GRAPHEME_EXTENDED.test(character)
  );
}

function inCodePointRanges(code: number, ranges: readonly CodePointRange[]): boolean {
  for (const range of ranges) {
    if (typeof range === "number") {
      if (code === range) {
        return true;
      }
      continue;
    }
    if (code >= range[0] && code <= range[1]) {
      return true;
    }
  }
  return false;
}

export function controlCodes(value: string): string {
  const codes: string[] = [];
  for (const character of value) {
    if (!CONTROL_CHARACTER.test(character)) {
      continue;
    }
    const code = character.codePointAt(0) ?? 0;
    codes.push(`U+${code.toString(16).toUpperCase().padStart(4, "0")}`);
  }
  return codes.join(", ");
}
