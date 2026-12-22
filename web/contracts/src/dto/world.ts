// 业务世界闭集：两端的类型、判定、筛选顺序与世界排序都从这里派生。

/** 业务世界 ID，按界面展示顺序：主世界在前。 */
export const WORLDS = ["main", "isekai"] as const;

export type World = (typeof WORLDS)[number];

/** 值是否为业务世界 ID；非字符串一律不算。 */
export function isWorld(value: unknown): value is World {
  return (WORLDS as readonly unknown[]).includes(value);
}

/** 世界在展示顺序中的名次；未知世界排在全部业务世界之后。 */
export function worldRank(world: string): number {
  const rank = (WORLDS as readonly string[]).indexOf(world);
  return rank === -1 ? WORLDS.length : rank;
}
