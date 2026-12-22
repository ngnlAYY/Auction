// 预览 lot、详情装备摘要与完整装备结构的字段闭集和跨字段校验。

import type { JsonObject } from "@auction/web-shared/net/wire";

import {
  anyValue,
  finite,
  gameUrl,
  isBool,
  isString,
  matchesShape,
  nonempty,
  nonnegative,
  nullable,
  object,
  optionalInt,
  optionalString,
  positive,
  primaryAttributeInitials,
  type Rules,
  rawNonemptyStr,
  string,
  trimmedNonemptyStr,
  uuid,
} from "..";

/** 详情内两种装备结构共有的可选键。 */
const EQUIPMENT_OPTIONAL: Rules = {
  level: nonnegative,
  primary_attribute_initials: primaryAttributeInitials,
  info_summary: nonempty,
  stats: validStats,
  avg_roll: finite,
};

/** 校验预览 lot 的字段闭集、身份、装备摘要及详情中的完整装备。 */
export function validPreviewLot(
  value: unknown,
  auctionId: string,
  lotId: string | null,
  detail: boolean,
): boolean {
  const decoded = object(value);
  if (decoded === null) return false;
  const summary: Rules = {
    equipment_category: nonempty,
    equipment_level: nonnegative,
    primary_attribute_initials: primaryAttributeInitials,
    avg_roll: finite,
  };
  return (
    matchesShape(
      decoded,
      {
        id: uuid,
        auction_id: anyValue,
        code: nonempty,
        status: (status) => status === "pending",
        seller_name: nonempty,
        start_price: positive,
        equipment_name: nonempty,
        equipment_group: validEquipmentGroup,
        game_equipment_url: gameUrl,
      },
      detail ? { ...summary, equipment: anyValue } : summary,
    ) &&
    (lotId === null || string(decoded.id) === lotId) &&
    string(decoded.auction_id) === auctionId &&
    (!detail || validPreviewDetailEquipment(decoded))
  );
}

function validPreviewDetailEquipment(summary: JsonObject): boolean {
  const equipment = object(summary.equipment ?? null);
  if (equipment === null || !validPreviewEquipment(equipment)) return false;
  return (
    string(equipment.name) === string(summary.equipment_name) &&
    string(equipment.equipment_group) === string(summary.equipment_group) &&
    optionalString(equipment, "category") === optionalString(summary, "equipment_category") &&
    optionalInt(equipment, "level") === optionalInt(summary, "equipment_level") &&
    optionalString(equipment, "primary_attribute_initials") ===
      optionalString(summary, "primary_attribute_initials") &&
    (equipment.avg_roll ?? null) === (summary.avg_roll ?? null) &&
    string(equipment.game_equipment_url) === string(summary.game_equipment_url)
  );
}

function validPreviewEquipment(value: JsonObject): boolean {
  return matchesShape(
    value,
    { name: nonempty, equipment_group: validEquipmentGroup, game_equipment_url: gameUrl },
    { ...EQUIPMENT_OPTIONAL, category: nonempty },
  );
}

/** 校验完整装备结构；`full` 为真时要求属性对象存在。 */
export function validEquipment(value: unknown, full: boolean): boolean {
  const decoded = object(value);
  if (decoded === null) return false;
  return (
    matchesShape(
      decoded,
      {
        name: nonempty,
        category: nonempty,
        equipment_group: validEquipmentGroup,
        game_equipment_url: gameUrl,
      },
      { ...EQUIPMENT_OPTIONAL, attributes: validAttributes },
    ) &&
    (!full || Object.hasOwn(decoded, "attributes"))
  );
}

function validEquipmentGroup(value: unknown): boolean {
  return string(value) === "rare" || string(value) === "fusion";
}

function validAttributes(value: unknown): boolean {
  const decoded = object(value);
  if (decoded === null) return false;
  return matchesShape(
    decoded,
    { quality: nonempty },
    {
      // 已存装备允许缺省的词缀为空串，无等级以 null 保存。
      type: isString,
      prefix: isString,
      suffix: isString,
      level: nullable(nonnegative),
      tradeable: isBool,
      stats: validAttributeStats,
    },
  );
}

function validAttributeStats(value: unknown): boolean {
  const decoded = object(value);
  if (decoded === null) return false;
  return Object.entries(decoded).every(([name, stat]) => {
    const statObject = object(stat);
    return (
      trimmedNonemptyStr(name) &&
      statObject !== null &&
      matchesShape(statObject, { value: nonempty }, { base: nullable(finite) })
    );
  });
}

function validStats(value: unknown): boolean {
  const decoded = object(value);
  if (decoded === null) return false;
  return Object.entries(decoded).every(([name, stat]) => {
    const statObject = object(stat);
    return (
      rawNonemptyStr(name) &&
      statObject !== null &&
      matchesShape(statObject, { value: nonempty }, { base: finite, roll: finite })
    );
  });
}
