// 文本原语：排序与后端的 UTF-8 字节序一致，长度按字节计。

import { expect, test } from "bun:test";
import {
  asciiEqualsIgnoreCase,
  compareText,
  formatOneDecimal,
  hasControlCharacter,
  isAsciiDigits,
  rustLines,
  utf8ByteLength,
} from ".";

const ENCODER = new TextEncoder();

function compareBytes(left: string, right: string): -1 | 0 | 1 {
  const a = ENCODER.encode(left);
  const b = ENCODER.encode(right);
  for (let index = 0; index < Math.min(a.length, b.length); index += 1) {
    const x = a[index] ?? 0;
    const y = b[index] ?? 0;
    if (x !== y) {
      return x < y ? -1 : 1;
    }
  }
  if (a.length === b.length) {
    return 0;
  }
  return a.length < b.length ? -1 : 1;
}

test("compareText 与 UTF-8 字节序在各类字符上一致", () => {
  const samples = [
    "",
    "a",
    "ab",
    "é",
    "中",
    "\u{E000}",
    "\u{FFFF}",
    "\u{10000}",
    "\u{1F600}",
    "a\u{10000}",
    "a\u{E000}",
    "\u{10FFFF}",
    "z",
  ];
  for (const left of samples) {
    for (const right of samples) {
      expect(compareText(left, right)).toBe(compareBytes(left, right));
    }
  }
});

test("U+10000 以上的字符排在 U+E000 之后，与 JS 的默认比较相反", () => {
  expect("\u{10000}" < "\u{E000}").toBe(true);
  expect(compareText("\u{10000}", "\u{E000}")).toBe(1);
});

test("utf8ByteLength 按 UTF-8 字节计数", () => {
  expect(utf8ByteLength("")).toBe(0);
  expect(utf8ByteLength("a中\u{1F600}")).toBe(8);
});

test.each([
  [12.25, "12.2"],
  [12.75, "12.8"],
  [-12.25, "-12.2"],
  [-0.25, "-0.2"],
  [97.45, "97.5"],
  [0, "0.0"],
  [-0, "0.0"],
  [2 ** 51 - 0.75, "2251799813685247.2"],
  [1e21, "1000000000000000000000.0"],
])("formatOneDecimal(%p) 恰好平分时取偶，输出 %s", (value, expected) => {
  expect(formatOneDecimal(value)).toBe(expected);
});

test("hasControlCharacter 只认 Unicode 类别 Cc", () => {
  for (const value of ["a\u0000", "\t", "x\ny", "\u007f", "\u009f"]) {
    expect(hasControlCharacter(value)).toBe(true);
    // 正则不带全局标志，重复判定结果不变。
    expect(hasControlCharacter(value)).toBe(true);
  }
  for (const value of ["", "abc", "中文", "\u00a0", "\u2028", "\ufeff"]) {
    expect(hasControlCharacter(value)).toBe(false);
  }
});

test("asciiEqualsIgnoreCase 只折叠 ASCII 字母", () => {
  expect(asciiEqualsIgnoreCase("No-Store", "no-STORE")).toBe(true);
  expect(asciiEqualsIgnoreCase("é", "É")).toBe(false);
  expect(asciiEqualsIgnoreCase("k", "\u212a")).toBe(false);
  expect(asciiEqualsIgnoreCase("[", "{")).toBe(false);
  expect(asciiEqualsIgnoreCase("ab", "abc")).toBe(false);
});

test("rustLines 与 str::lines 的换行语义一致", () => {
  expect(rustLines("")).toEqual([]);
  expect(rustLines("\n")).toEqual([""]);
  expect(rustLines("a\r\nb\n")).toEqual(["a", "b"]);
  expect(rustLines("a\n\nb")).toEqual(["a", "", "b"]);
  expect(rustLines("a\r")).toEqual(["a\r"]);
});

test("ASCII 数字判定拒绝空串、符号、空白与全角数字", () => {
  expect(isAsciiDigits("0123456789")).toBe(true);
  for (const value of ["", "-1", "+1", " 1", "1.0", "1e3", "１"]) {
    expect(isAsciiDigits(value), value).toBe(false);
  }
});
