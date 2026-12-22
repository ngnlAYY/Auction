// 价格历史编号页、行字段闭集与精确中位数字段校验。

import {
  type PublicPriceHistoryListResponse,
  PublicPriceHistoryListResponseSchema,
} from "@auction/contracts/dto/public/catalog/history";
import type { TransportResponse } from "@auction/web-shared/net/transport";
import { JSON_MAX_SAFE_INTEGER, type JsonObject } from "@auction/web-shared/net/wire";
import type { Result } from "@auction/web-shared/result";

import {
  accountNonempty,
  anyValue,
  decodeSuccess,
  int,
  matchesShape,
  nonnegative,
  nullable,
  object,
  positive,
  time,
  uuid,
} from "..";
import { NUMBERED_PAGE_RULES } from "./auction";

/** 解码价格历史编号页；cursor 形状不能混入当前 WebUI 的编号页请求。 */
export function decodePriceHistoryPage(
  response: TransportResponse,
): Result<PublicPriceHistoryListResponse, string> {
  return decodeSuccess(response, PublicPriceHistoryListResponseSchema, validPriceHistoryPage);
}

/** 精确中位数的整数部分最多这么多位十进制：合法值不超过安全整数。 */
const EXACT_MEDIAN_MAX_DIGITS = JSON_MAX_SAFE_INTEGER.toString().length;

/** 校验价格历史编号页、逐行字段与统计形状。 */
export function validPriceHistoryPage(value: unknown): boolean {
  const page = object(value);
  if (page === null) return false;
  const rows = page.rows;
  if (!matchesShape(page, { ...NUMBERED_PAGE_RULES, rows: anyValue, stats: anyValue })) {
    return false;
  }
  if (!Array.isArray(rows)) return false;
  return rows.every(validPriceHistoryEntry) && validPriceHistoryStats(page.stats);
}

function validPriceHistoryEntry(value: unknown): boolean {
  const entry = object(value);
  if (entry === null) return false;
  return matchesShape(
    entry,
    {
      lot_id: uuid,
      auction_id: uuid,
      world_id: accountNonempty,
      auction_sequence: positive,
      lot_number: positive,
      equipment_name: accountNonempty,
      equipment_category: accountNonempty,
      price: positive,
      buyer_name: accountNonempty,
      seller_name: accountNonempty,
      closed_at: time,
    },
    // 契约里 `equipment_level` 是 optionalNullable(integer)：显式 null 是合法的无等级成交。
    { equipment_level: nullable(nonnegative) },
  );
}

function validPriceHistoryStats(value: unknown): boolean {
  const stats = object(value);
  if (stats === null) return false;
  const required = { count: anyValue, min: anyValue, max: anyValue, median: anyValue };
  if (!matchesShape(stats, required, { median_exact: anyValue })) return false;
  const count = int(stats.count);
  const minimum = int(stats.min);
  const maximum = int(stats.max);
  const median = int(stats.median);
  // 负数是非法服务端数据：count 直接用于展示，必须在解码阶段失败关闭。
  if (count === null || count < 0 || minimum === null || maximum === null || median === null) {
    return false;
  }
  // 与服务端统计校验一致：空集合三项全零且无精确中位数，非空集合满足 min ≤ median ≤ max。
  const shape =
    count === 0
      ? minimum === 0 &&
        maximum === 0 &&
        median === 0 &&
        (stats.median_exact === undefined || stats.median_exact === null)
      : minimum > 0 && maximum >= minimum && median >= minimum && median <= maximum;
  return shape && validExactHistoryMedian(stats);
}

// 精确字段只接受规范整数或 .5；以二倍整数核对范围，并保留旧 median 的 ties-to-even 口径。
function validExactHistoryMedian(value: JsonObject): boolean {
  const exact = value.median_exact;
  if (exact === undefined || exact === null) return true;
  if (typeof exact !== "string") return false;
  const dot = exact.indexOf(".");
  const wholeText = dot < 0 ? exact : exact.slice(0, dot);
  const half = dot >= 0;
  if (half && exact.slice(dot + 1) !== "5") return false;
  // 单次线性扫描，不为攻击者控制的长度分配逐字符数组。合法值不超过安全整数的位数，
  // 超长输入直接拒绝，避免对攻击者控制长度的十进制串做 BigInt 解析。
  if (
    wholeText.length === 0 ||
    wholeText.length > EXACT_MEDIAN_MAX_DIGITS ||
    (wholeText.length > 1 && wholeText.startsWith("0")) ||
    !/^[0-9]+$/u.test(wholeText)
  ) {
    return false;
  }
  const minimum = int(value.min);
  const maximum = int(value.max);
  const median = int(value.median);
  if (minimum === null || maximum === null || median === null) return false;
  const whole = BigInt(wholeText);
  const doubled = whole * 2n + (half ? 1n : 0n);
  const rounded = whole + (half && whole % 2n === 1n ? 1n : 0n);
  const maximumSafe = BigInt(JSON_MAX_SAFE_INTEGER);
  return (
    doubled <= maximumSafe * 2n &&
    doubled >= BigInt(minimum) * 2n &&
    doubled <= BigInt(maximum) * 2n &&
    rounded === BigInt(median)
  );
}
