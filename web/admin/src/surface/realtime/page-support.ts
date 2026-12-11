// Realtime 页面的分页边界与刷新计数辅助。

import type { Cell } from "@auction/web-shared/reactive/cell";

/** 分页页码在浏览器接口层是安全整数；超出范围按分页边界错误处理。 */
export function paginationPage(page: bigint): number | null {
  return page > BigInt(Number.MAX_SAFE_INTEGER) ? null : Number(page);
}

/** 刷新计数只用于触发重读。 */
export function bumpRefresh(refresh: Cell<number>): void {
  refresh.set(refresh.peek() + 1);
}
