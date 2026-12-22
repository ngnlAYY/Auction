// Admin 会话时间解析：严格 RFC 3339 与 HTTP IMF-fixdate。
// 会话时刻保留完整纪元纳秒，截止比较与投影排序不能因提前截断而改变；
// 只有求得服务端剩余时长后才向零截断为毫秒。

import { parseStrictRfc3339 } from "@auction/contracts/wire/timestamp";
import { parseImfFixdate } from "@auction/web-shared/net/http-date";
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
  const deadline = parseImfFixdate(trimmed);
  // 只修剪 `Retry-After`；响应 Date 直接交给 IMF-fixdate 解析。
  const sent = serverDate === null ? null : parseImfFixdate(serverDate);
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

export { parseStrictRfc3339 };
