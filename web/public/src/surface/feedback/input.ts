// 反馈输入的本地规整与校验：与服务端规则同口径，只用于发送前提示，服务端仍失败关闭。

import { rustTrim, utf8ByteLength } from "@auction/web-shared/text";

/** 正文的本地问题；`null` 表示可以发送。 */
export type FeedbackBodyIssue = "empty" | "too_long" | "invalid_chars";

/** 称呼的本地问题；空称呼合法（不发送该字段）。 */
export type FeedbackGuestNameIssue = "too_long" | "invalid_chars";

/** 与 Rust `char::is_control` 同口径：C0、DEL 与 C1 控制字符。 */
function isControlCode(code: number): boolean {
  return code <= 0x1f || (code >= 0x7f && code <= 0x9f);
}

/** 发送前规整正文：\r\n 与 \r 转 \n、制表符转单个空格、去首尾空白。 */
export function normalizeFeedbackBody(raw: string): string {
  return rustTrim(raw.replace(/\r\n?/gu, "\n").replace(/\t/gu, " "));
}

/** 按 Unicode 码点计数（不是 UTF-16 码元）。 */
export function codePointCount(text: string): number {
  let count = 0;
  for (const _ of text) {
    count += 1;
  }
  return count;
}

/** 校验规整后的正文：非空、码点数不超限，换行只能是 \n，不含其他控制字符与 U+2028/U+2029。 */
export function feedbackBodyIssue(normalized: string, maxChars: number): FeedbackBodyIssue | null {
  if (normalized === "") {
    return "empty";
  }
  for (const character of normalized) {
    const code = character.codePointAt(0) ?? 0;
    if ((isControlCode(code) && code !== 0x0a) || code === 0x2028 || code === 0x2029) {
      return "invalid_chars";
    }
  }
  return codePointCount(normalized) > maxChars ? "too_long" : null;
}

/** 称呼的规整：只去首尾空白；规整后为空表示不填。 */
export function normalizeGuestName(raw: string): string {
  return rustTrim(raw);
}

/** 校验规整后的称呼：单行、无控制字符与 U+2028/U+2029、UTF-8 字节数不超限。 */
export function feedbackGuestNameIssue(
  normalized: string,
  maxBytes: number,
): FeedbackGuestNameIssue | null {
  for (const character of normalized) {
    const code = character.codePointAt(0) ?? 0;
    if (isControlCode(code) || code === 0x2028 || code === 0x2029) {
      return "invalid_chars";
    }
  }
  return utf8ByteLength(normalized) > maxBytes ? "too_long" : null;
}
