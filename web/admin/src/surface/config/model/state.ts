// 运行时配置草稿的轻量状态结构与编辑等价判定；不引入文档转换与装备词典解析，供认证外壳按需持有。

import type { EquipmentTaxonomyDto } from "@auction/contracts/dto/admin/equipment";
import type { AdminJsonValue } from "@auction/contracts/dto/admin/rules";
import { structuralEquals } from "@auction/web-shared/reactive/equality";

import type { RuntimeEquipmentColorForm } from "./equipment-colors";
import type { RuntimeMailboxForm } from "./mailboxes";

/** 递归只读视图；词典由当前表单共享，写入必须经模型更新函数。 */
export type DeepReadonly<T> = T extends string | number | boolean | null | undefined
  ? T
  : T extends readonly (infer Item)[]
    ? readonly DeepReadonly<Item>[]
    : { readonly [Key in keyof T]: DeepReadonly<T[Key]> };

/** 页面只读装备词典；`revision` 与候选数组都由模型独占更新。 */
export type RuntimeConfigEquipmentTaxonomy = DeepReadonly<EquipmentTaxonomyDto>;

/** 页面保留服务端的完整安全投影，并只把可编辑标量转成适合浏览器输入的文本。 */
export interface RuntimeConfigForm {
  readonly document: AdminJsonValue;
  readonly inputs: Readonly<Record<string, string>>;
  readonly inputEdits: Readonly<Record<string, string>>;
  readonly booleanEdits: Readonly<Record<string, boolean>>;
  readonly mailboxes: readonly RuntimeMailboxForm[];
  readonly equipmentColors: readonly RuntimeEquipmentColorForm[];
  readonly nextColorRowId: number;
  readonly hadEquipmentColors: boolean;
  readonly equipmentTaxonomy: RuntimeConfigEquipmentTaxonomy | null;
}

/** 空表单；文档为 JSON `null`，所有编辑集合为空。 */
export function runtimeConfigFormDefault(): RuntimeConfigForm {
  return {
    document: null,
    inputs: {},
    inputEdits: {},
    booleanEdits: {},
    mailboxes: [],
    equipmentColors: [],
    nextColorRowId: 0,
    hadEquipmentColors: false,
    equipmentTaxonomy: null,
  };
}

/** 读取编辑开始时的完整非敏感投影，供变更清单比对；不参与服务端授权。 */
export function runtimeConfigFormSourceDocument(form: RuntimeConfigForm): AdminJsonValue {
  return form.document;
}

/** 读取当前表单持有的装备分类词典副本。 */
export function runtimeConfigFormEquipmentTaxonomy(
  form: RuntimeConfigForm,
): RuntimeConfigEquipmentTaxonomy | null {
  return form.equipmentTaxonomy;
}

/** 服务端词典独立演进不构成待保存修改，非法数字等原始编辑中间态仍参与比较。 */
export function runtimeConfigFormSameEditsAs(
  left: RuntimeConfigForm,
  right: RuntimeConfigForm,
): boolean {
  if (left === right) {
    return true;
  }
  return (
    left.hadEquipmentColors === right.hadEquipmentColors &&
    structuralEquals(left.inputEdits, right.inputEdits) &&
    structuralEquals(left.booleanEdits, right.booleanEdits) &&
    structuralEquals(left.mailboxes, right.mailboxes) &&
    structuralEquals(left.equipmentColors, right.equipmentColors) &&
    (left.document === right.document || structuralEquals(left.document, right.document))
  );
}

/**
 * 浅复制可变的草稿集合；只读的基线 `document` 与 `equipmentTaxonomy` 原样复用，
 * 避免每次验证或基线快照对整棵配置 JSON AST 做深层 `structuredClone`。
 */
export function cloneRuntimeConfigForm(form: RuntimeConfigForm): RuntimeConfigForm {
  return {
    document: form.document,
    inputs: { ...form.inputs },
    inputEdits: { ...form.inputEdits },
    booleanEdits: { ...form.booleanEdits },
    mailboxes: form.mailboxes.map((mailbox) => ({ ...mailbox })),
    equipmentColors: form.equipmentColors.map((rule) => ({
      ...rule,
      category: { ...rule.category },
      equipmentType: { ...rule.equipmentType },
      quality: { ...rule.quality },
    })),
    nextColorRowId: form.nextColorRowId,
    hadEquipmentColors: form.hadEquipmentColors,
    equipmentTaxonomy: form.equipmentTaxonomy,
  };
}
