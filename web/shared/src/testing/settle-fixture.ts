// 行为测试等待异步任务落定的两种节拍；只在 bun test 里使用。

import { flush } from "solid-js";

/** 每轮让出一个宏任务再刷新 Solid 队列，共 `turns` 轮；用于等待内存应答与计时器回调。 */
export async function settleTurns(turns = 1): Promise<void> {
  for (let turn = 0; turn < turns; turn += 1) {
    await Bun.sleep(0);
    flush();
  }
}

/** 每轮刷新后让出一个微任务，共 `rounds` 轮并在最后再刷新一次；不推进宏任务与计时器。 */
export async function settleMicrotasks(rounds: number): Promise<void> {
  for (let round = 0; round < rounds; round += 1) {
    flush();
    await Promise.resolve();
  }
  flush();
}
