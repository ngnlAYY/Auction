// 公开读缓存回退旧快照的计数。回退对读取方表现为成功结果，竞价补读据此区分“本件没有新出价”
// 与“上次读取并未取到权威数据”。

import { nextGeneration } from "@auction/web-shared/reactive/cell";

let served = 0;

export function noteStaleFallback(): void {
  served = nextGeneration(served);
}

/** 只用于比较前后是否发生过回退。 */
export function staleFallbackCount(): number {
  return served;
}
