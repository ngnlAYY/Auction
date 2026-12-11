// 装备标色规则的不可变编辑：越界与冲突字段失败关闭，旧材质单值只在原样选回时保留。

import { expect, test } from "bun:test";

import { type RuntimeConfigForm, runtimeConfigFormDefault } from ".";
import {
  runtimeConfigFormAddEquipmentColor,
  runtimeConfigFormMoveEquipmentColor,
  runtimeConfigFormRemoveEquipmentColor,
  runtimeConfigFormResolveEquipmentColorSelection,
  runtimeConfigFormSetEquipmentColorField,
  runtimeEquipmentColorFormLegacyEquipmentType,
} from "./equipment-colors";

const withRules = (count: number): RuntimeConfigForm => {
  let form = runtimeConfigFormDefault();
  for (let index = 0; index < count; index += 1) {
    form = runtimeConfigFormSetEquipmentColorField(
      runtimeConfigFormAddEquipmentColor(form),
      form.equipmentColors.length,
      "prefixes",
      `rule-${index}`,
    );
  }
  return form;
};
const prefixes = (form: RuntimeConfigForm): string[] => form.equipmentColors.map((r) => r.prefixes);

test("add_gives_each_rule_a_fresh_row_id_and_remove_or_move_out_of_range_keeps_the_same_form", () => {
  const form = withRules(3);
  expect(new Set(form.equipmentColors.map((rule) => rule.rowId)).size).toBe(3);
  expect(prefixes(runtimeConfigFormRemoveEquipmentColor(form, 1))).toEqual(["rule-0", "rule-2"]);
  expect(prefixes(runtimeConfigFormMoveEquipmentColor(form, 0, 2))).toEqual([
    "rule-1",
    "rule-2",
    "rule-0",
  ]);
  expect(prefixes(runtimeConfigFormMoveEquipmentColor(form, 2, -1))).toEqual([
    "rule-0",
    "rule-2",
    "rule-1",
  ]);
  // 不变量：越界、非整数与负目标都不改动草稿（返回同一引用）。
  for (const [index, delta] of [
    [0, -1],
    [2, 1],
    [-1, 1],
    [1.5, 1],
    [0, Number.NaN],
  ] as const) {
    expect(runtimeConfigFormMoveEquipmentColor(form, index, delta)).toBe(form);
  }
  for (const index of [-1, 3, 0.5, Number.NaN]) {
    expect(runtimeConfigFormRemoveEquipmentColor(form, index)).toBe(form);
    expect(runtimeConfigFormSetEquipmentColorField(form, index, "level_min", "9")).toBe(form);
  }
});

test("conflicting_selection_blocks_edits_until_the_admin_resolves_it", () => {
  const base = withRules(1);
  const rule = base.equipmentColors[0];
  if (rule === undefined) throw new Error("缺少规则");
  const conflicted: RuntimeConfigForm = {
    ...base,
    equipmentColors: [
      { ...rule, category: { text: "A\nB", conflictingSingle: "C", resolved: null } },
    ],
  };
  expect(runtimeConfigFormSetEquipmentColorField(conflicted, 0, "category", "X")).toBe(conflicted);
  const single = runtimeConfigFormResolveEquipmentColorSelection(conflicted, 0, "category", true);
  expect(single.equipmentColors[0]?.category).toEqual({
    text: "C",
    conflictingSingle: null,
    resolved: "single",
  });
  const multiple = runtimeConfigFormResolveEquipmentColorSelection(
    conflicted,
    0,
    "category",
    false,
  );
  expect(multiple.equipmentColors[0]?.category).toEqual({
    text: "A\nB",
    conflictingSingle: null,
    resolved: "multiple",
  });
  // 非选择类字段与无冲突字段不受解决动作影响。
  expect(runtimeConfigFormResolveEquipmentColorSelection(conflicted, 0, "level_min", true)).toBe(
    conflicted,
  );
  expect(
    runtimeConfigFormSetEquipmentColorField(single, 0, "category", "X").equipmentColors[0]?.category
      .text,
  ).toBe("X");
});

test("legacy_equipment_type_is_restored_by_selecting_it_back_and_dropped_after_multi_select", () => {
  const base = withRules(1);
  const rule = base.equipmentColors[0];
  if (rule === undefined) throw new Error("缺少规则");
  const legacy: RuntimeConfigForm = {
    ...base,
    equipmentColors: [
      {
        ...rule,
        legacyEquipmentType: "Cotton",
        equipmentType: { text: "Cotton", conflictingSingle: null, resolved: null },
      },
    ],
  };
  // 选回同一材质（忽略大小写）时恢复旧拼写，避免临时换选扩大规则。
  const restored = runtimeConfigFormSetEquipmentColorField(legacy, 0, "equipment_type", "COTTON");
  expect(restored.equipmentColors[0]?.equipmentType.text).toBe("Cotton");
  const changed = runtimeConfigFormSetEquipmentColorField(
    legacy,
    0,
    "equipment_type",
    "Cotton\nLeather",
  );
  expect(runtimeEquipmentColorFormLegacyEquipmentType(legacy.equipmentColors[0] ?? rule)).toBe(
    "Cotton",
  );
  expect(
    runtimeEquipmentColorFormLegacyEquipmentType(changed.equipmentColors[0] ?? rule),
  ).toBeNull();
});
