// 运行参数表单的标量路径；统一供输入投影与完整文档提交使用。

import { OPERATIONS_SHAPE } from "../../api/runtime-config/operations";

/** 按响应字段清单的声明顺序展开某一类标量的完整路径。 */
function scalarPaths(kind: "text" | "unsigned" | "signed"): readonly string[] {
  return Object.entries(OPERATIONS_SHAPE).flatMap(([block, shape]) =>
    (shape[kind] ?? []).map((name) => `operations.${block}.${name}`),
  );
}

export const TEXT_FIELDS: readonly string[] = scalarPaths("text");

export const UNSIGNED_NUMBER_FIELDS: readonly string[] = scalarPaths("unsigned");

/** 与服务端 runtime 文档中的 i64 字段对齐。 */
export const SIGNED_NUMBER_FIELDS: readonly string[] = scalarPaths("signed");

export const LIST_FIELDS: readonly string[] = ["operations.schedule.worlds"];

const MANAGED_GROUPS: readonly string[] = [
  "mail",
  "economics",
  "schedule",
  "forum",
  "alerts",
  "worker",
];

/** 返回参数组的接管开关；未接管组的临时输入不会覆盖原始候选。 */
export function managementPath(path: string): string | null {
  const prefix = "operations.";
  if (!path.startsWith(prefix)) {
    return null;
  }
  const group = path.slice(prefix.length).split(".")[0];
  if (group === undefined || !MANAGED_GROUPS.includes(group)) {
    return null;
  }
  return `operations.${group}.managed`;
}
