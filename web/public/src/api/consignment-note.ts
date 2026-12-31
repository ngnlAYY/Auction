// 寄售挂单备注、留言、砍价附言与拒绝理由的共用前端预检；权威校验在服务端与数据库执行。

import { rustTrim, utf8ByteLength } from "@auction/web-shared/text";

/** 挂单公开备注、买家-卖家留言与买家砍价附言的最大 UTF-8 字节数。 */
export const CONSIGNMENT_NOTE_MAX_BYTES = 500;
/** 卖家拒绝砍价附言的最大 UTF-8 字节数。 */
export const CONSIGNMENT_REJECT_NOTE_MAX_BYTES = 300;
/** 未登录访客可选称呼的最大 UTF-8 字节数。 */
export const CONSIGNMENT_GUEST_NAME_MAX_BYTES = 128;

const C1_CODE_CHAR_PATTERN = /^[0-9A-Za-z_-]$/u;

function containsReservationToken(value: string): boolean {
  // 与 Rust 和数据库 CHECK 同口径：不区分大小写，前缀后至少 20 个码字符。
  const lowered = value.toLowerCase();
  let start = lowered.indexOf("c1-");
  while (start !== -1) {
    const rest = lowered.slice(start + 3);
    let length = 0;
    while (length < rest.length && C1_CODE_CHAR_PATTERN.test(rest[length] ?? "")) {
      length += 1;
    }
    if (length >= 20) return true;
    start = lowered.indexOf("c1-", start + 3);
  }
  return false;
}

function validateSafeText(
  raw: string,
  maxBytes: number,
  allowNewlines: boolean,
): { readonly ok: true; readonly value: string | null } | { readonly ok: false } {
  const trimmed = rustTrim(raw);
  if (trimmed === "") return { ok: true, value: null };
  if (utf8ByteLength(trimmed) > maxBytes) return { ok: false };
  for (const ch of trimmed) {
    if (
      ch === "\r" ||
      ch === "\u2028" ||
      ch === "\u2029" ||
      (!allowNewlines && ch === "\n") ||
      (ch !== "\n" && /[\p{Control}\p{Surrogate}]/u.test(ch))
    ) {
      return { ok: false };
    }
  }
  if (/\/equip[/?]|key=/iu.test(trimmed)) {
    return { ok: false };
  }
  if (containsReservationToken(trimmed)) return { ok: false };
  return { ok: true, value: trimmed };
}

/** 与 Rust `validate_safe_note` 同口径：允许 `\n`，拦截超长、其他控制字符及装备链接 / key / 预约码。 */
export function normalizeSafeNote(
  raw: string,
  maxBytes = CONSIGNMENT_NOTE_MAX_BYTES,
): { readonly ok: true; readonly value: string | null } | { readonly ok: false } {
  return validateSafeText(raw, maxBytes, true);
}

/** 与 Rust `CommentGuestName` 同口径：单行安全称呼，空白归零为 null，拒绝换行与受禁片段。 */
export function normalizeCommentGuestName(
  raw: string,
): { readonly ok: true; readonly value: string | null } | { readonly ok: false } {
  return validateSafeText(raw, CONSIGNMENT_GUEST_NAME_MAX_BYTES, false);
}
