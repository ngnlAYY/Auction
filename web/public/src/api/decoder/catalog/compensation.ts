// 补偿池批次、逐件结算明细及补偿轮次的字段闭集校验。

import {
  type PublicCompensationLotPageResponse,
  PublicCompensationLotPageResponseSchema,
  type PublicCompensationResponse,
  PublicCompensationResponseSchema,
} from "@auction/contracts/dto/public/catalog/compensation";
import type { TransportResponse } from "@auction/web-shared/net/transport";
import type { Result } from "@auction/web-shared/result";

import {
  accountNonempty,
  anyValue,
  decodeSuccess,
  gameUrl,
  int,
  isBool,
  isInt,
  matchesShape,
  nonempty,
  nonnegative,
  object,
  positive,
  time,
  uuid,
} from "..";
import { NUMBERED_PAGE_RULES } from "./auction";

export function decodeCompensationPool(
  response: TransportResponse,
): Result<PublicCompensationResponse, string> {
  return decodeSuccess(response, PublicCompensationResponseSchema, validCompensationPool);
}

export function decodeCompensationLots(
  response: TransportResponse,
): Result<PublicCompensationLotPageResponse, string> {
  return decodeSuccess(response, PublicCompensationLotPageResponseSchema, validCompensationLots);
}

/** 校验补偿池余额、更新时间和逐轮结算明细。 */
export function validCompensationPool(value: unknown): boolean {
  const pool = object(value);
  if (pool === null) return false;
  const rounds = pool.rounds;
  return (
    matchesShape(pool, {
      ...NUMBERED_PAGE_RULES,
      balance: nonnegative,
      updated_at: time,
      rounds: anyValue,
    }) &&
    Array.isArray(rounds) &&
    rounds.every(validCompensationRound)
  );
}

/** 校验单场逐件补偿明细页与所属轮次。 */
export function validCompensationLots(value: unknown): boolean {
  const page = object(value);
  if (page === null) return false;
  const lots = page.lots;
  return (
    matchesShape(page, {
      ...NUMBERED_PAGE_RULES,
      round: validCompensationRound,
      lots: anyValue,
    }) &&
    Array.isArray(lots) &&
    lots.every(validCompensationLot)
  );
}

function validCompensationRound(value: unknown): boolean {
  const round = object(value);
  if (round === null) return false;
  return matchesShape(round, {
    auction_id: uuid,
    world_id: accountNonempty,
    auction_sequence: positive,
    policy_mode: compensationPolicyMode,
    opening_balance: nonnegative,
    tax_income: nonnegative,
    discount_demand: nonnegative,
    compensation_out: nonnegative,
    closing_balance: nonnegative,
    movement_count: nonnegative,
    reversal_count: nonnegative,
    reversal_amount: isInt,
    settled_at: time,
  });
}

function compensationPolicyMode(value: unknown): boolean {
  return value === "legacy_zero_v0" || value === "hold_curve_v1" || value === "hold_curve_v2";
}

/** 单个已售 lot 的公开结算明细。 */
function validCompensationLot(value: unknown): boolean {
  const lot = object(value);
  if (lot === null) return false;
  return matchesShape(
    lot,
    {
      lot_id: uuid,
      lot_number: positive,
      equipment_name: accountNonempty,
      equipment_category: accountNonempty,
      game_equipment_url: presentGameUrl,
      end_price: positive,
      hold_ppm: holdPpm,
      adjustment_ppm: adjustmentPpm,
      leader_held_nanos: heldNanos,
      tax_amount: nonnegative,
      discount_amount: nonnegative,
      compensation_amount: nonnegative,
      buyer_amount: nonnegative,
      seller_amount: nonnegative,
      buyer_name: accountNonempty,
      seller_name: accountNonempty,
      voided: isBool,
    },
    { reversal: validReversal },
  );
}

/** 结算明细的装备链接不接受历史投影的空串。 */
function presentGameUrl(value: unknown): boolean {
  return nonempty(value) && gameUrl(value);
}

function holdPpm(value: unknown): boolean {
  const ppm = int(value);
  return ppm !== null && ppm >= 0 && ppm <= 1_000_000;
}

function adjustmentPpm(value: unknown): boolean {
  const ppm = int(value);
  return ppm !== null && ppm >= -1_000_000 && ppm <= 1_000_000;
}

/** 契约 `displayDurationNanos`：非负整数纳秒，上限 i64；不能用 `int()`/`nonnegative()` 校验，
 * 它们只接受安全整数，会误拒长持有样本。 */
function heldNanos(value: unknown): boolean {
  return typeof value === "number" && Number.isInteger(value) && value >= 0 && value <= 2 ** 63;
}

function validReversal(value: unknown): boolean {
  const reversal = object(value);
  return (
    reversal !== null &&
    matchesShape(reversal, {
      amount: isInt,
      tax_shortfall: nonnegative,
      balance_after: nonnegative,
      reversed_at: time,
    })
  );
}
