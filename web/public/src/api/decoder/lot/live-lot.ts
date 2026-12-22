// live lot 投影的字段闭集、价格与领先者一致性、状态时间与完整装备校验。

import {
  anyValue,
  boolValue,
  int,
  isBool,
  matchesShape,
  nonempty,
  object,
  positive,
  string,
  time,
  uuid,
} from "..";
import { validEquipment } from "./preview-equipment";

/** 校验 live lot 的字段闭集、价格关系、领先者状态、时间与装备投影；详情要求完整属性。 */
export function validLiveLot(
  value: unknown,
  auctionId: string,
  lotId: string | null,
  full = true,
): boolean {
  const decoded = object(value);
  if (decoded === null) return false;
  const hasLeader = boolValue(decoded.has_leader);
  const leaderPresent = Object.hasOwn(decoded, "leader_name");
  const startPrice = int(decoded.start_price);
  const currentPrice = int(decoded.current_price);
  const nextBid = int(decoded.next_bid);
  const leaderMatches =
    hasLeader === true
      ? nextBid !== null && currentPrice !== null && nextBid > currentPrice
      : currentPrice === startPrice && nextBid === startPrice;
  const status = string(decoded.status);
  const statusMatches =
    status === "unsold"
      ? !Object.hasOwn(decoded, "effective_end_at") || time(decoded.effective_end_at)
      : (status === "live" || status === "sold") && time(decoded.effective_end_at);
  return (
    matchesShape(
      decoded,
      {
        id: uuid,
        auction_id: anyValue,
        lot_number: positive,
        status: anyValue,
        start_price: positive,
        current_price: positive,
        next_bid: positive,
        has_leader: isBool,
        seller_name: nonempty,
        state_version: positive,
        equipment: anyValue,
      },
      { effective_end_at: anyValue, leader_name: nonempty },
    ) &&
    (lotId === null || string(decoded.id) === lotId) &&
    string(decoded.auction_id) === auctionId &&
    (status === "live" || status === "sold" || status === "unsold") &&
    currentPrice !== null &&
    startPrice !== null &&
    currentPrice >= startPrice &&
    leaderMatches &&
    hasLeader === leaderPresent &&
    // 终态必须与领先者一致：sold 必有领先者，unsold 必无领先者。
    (status !== "sold" || hasLeader === true) &&
    (status !== "unsold" || hasLeader === false) &&
    statusMatches &&
    validEquipment(decoded.equipment, full)
  );
}
