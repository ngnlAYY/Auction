// 响应式内核的行为断言：写后立即可读、等值写入仍通知、按值去重、任务随宿主取消、异步读取随依赖重跑。

import { expect, test } from "bun:test";
import { createEffect, createRoot, flush } from "solid-js";
import { createCell, nextGeneration } from "./cell";
import { structuralEquals } from "./equality";
import { createValueMemo } from "./memo";
import { createTaskResource, type TaskResource } from "./resource";
import { createKeyedMapReader, createKeySelector } from "./selector";
import { createAliveFlag, createTaskScope } from "./tasks";

const sleep = (milliseconds: number) =>
  new Promise<void>((resolve) => setTimeout(resolve, milliseconds));
const gates: Array<() => void> = [];
/** 任务体停在这里，直到测试放行；不靠固定睡眠等任务跑完。 */
const gate = () => new Promise<void>((resolve) => gates.push(resolve));
/** 先让待启动的任务登记，再放行全部任务并等它们的后续微任务跑完。 */
const openGates = async () => {
  await sleep(0);
  for (const open of gates.splice(0)) open();
  await sleep(0);
};
const settleResource = async () => {
  flush();
  await Promise.resolve();
};

test("cell：写入后同步可读，等值写入仍通知订阅者", () => {
  createRoot((dispose) => {
    const count = createCell(0);
    count.set(1);
    expect(count.peek()).toBe(1);
    expect(count()).toBe(1);

    let runs = 0;
    createEffect(
      () => count(),
      () => {
        runs += 1;
      },
    );
    flush();
    expect(runs).toBe(1);
    count.set(1);
    flush();
    expect(runs).toBe(2);
    count.update((current) => current + 1);
    expect(count.peek()).toBe(2);
    dispose();
  });
});

test("effect 的 apply 可以写其他 cell", () => {
  createRoot((dispose) => {
    const source = createCell(1);
    const mirror = createCell(0);
    createEffect(
      () => source(),
      (value) => {
        mirror.set(value * 10);
      },
    );
    flush();
    source.set(3);
    flush();
    expect(mirror.peek()).toBe(30);
    dispose();
  });
});

test("createValueMemo：按值相等时不通知下游", () => {
  createRoot((dispose) => {
    const query = createCell({ page: 1, size: 10 });
    const stable = createValueMemo(() => ({ ...query() }));
    let downstream = 0;
    createEffect(
      () => stable(),
      () => {
        downstream += 1;
      },
    );
    flush();
    query.set({ page: 1, size: 10 });
    flush();
    expect(downstream).toBe(1);
    query.set({ page: 2, size: 10 });
    flush();
    expect(downstream).toBe(2);
    dispose();
  });
});

test("structuralEquals：数组、对象、Map、Set 与 Date 按值比较", () => {
  expect(structuralEquals({ a: [1, { b: null }] }, { a: [1, { b: null }] })).toBe(true);
  expect(structuralEquals({ a: 1 }, { a: 1, b: undefined })).toBe(false);
  expect(structuralEquals([1, 2], [2, 1])).toBe(false);
  expect(structuralEquals(new Map([["k", [1]]]), new Map([["k", [1]]]))).toBe(true);
  expect(structuralEquals(new Set([1, 2]), new Set([2, 1]))).toBe(true);
  expect(structuralEquals(new Date(5), new Date(5))).toBe(true);
  expect(structuralEquals(Number.NaN, Number.NaN)).toBe(true);
  expect(structuralEquals([], {})).toBe(false);
});

test("createTaskResource：依赖变化取消旧任务并保留旧值，支持重启、取消与清空", async () => {
  const log: string[] = [];
  let dispose = () => {};
  const { page, resource } = createRoot((disposeRoot) => {
    dispose = disposeRoot;
    const pageCell = createCell(1);
    const taskResource = createTaskResource(
      () => pageCell(),
      async (current, context) => {
        await gate();
        log.push(`done:${current}:${context.alive()}`);
        return `page-${current}`;
      },
    );
    return { page: pageCell, resource: taskResource };
  });
  flush();
  expect(resource.state()).toBe("pending");
  expect(resource()).toBeUndefined();
  await openGates();
  expect(resource.state()).toBe("ready");
  expect(resource.peek()).toBe("page-1");

  page.set(2);
  await settleResource();
  expect(resource.state()).toBe("pending");
  expect(resource.peek()).toBe("page-1");
  page.set(3);
  await settleResource();
  await openGates();
  expect(resource.peek()).toBe("page-3");
  expect(log).toContain("done:2:false");

  resource.restart();
  expect(resource.state()).toBe("pending");
  resource.cancel();
  await openGates();
  expect(resource.state()).toBe("stopped");
  expect(resource.peek()).toBe("page-3");
  resource.clear();
  expect(resource.peek()).toBeUndefined();

  page.set(9);
  flush();
  dispose();
  await openGates();
  expect(resource.peek()).toBeUndefined();
});

test("createTaskResource：首次提交前的重启只用初始依赖启动一次", async () => {
  let dispose = () => {};
  const seen: number[] = [];
  const resource = createRoot((disposeRoot) => {
    dispose = disposeRoot;
    const page = createCell(1);
    return createTaskResource(page, async (current) => {
      seen.push(current);
      return current;
    });
  });
  resource.restart();
  await settleResource();
  expect(seen).toEqual([1]);
  dispose();
});

test("createTaskResource：同轮更新依赖与多次重启只启动最新任务", async () => {
  let dispose = () => {};
  const seen: number[] = [];
  const { page, resource } = createRoot((disposeRoot) => {
    dispose = disposeRoot;
    const pageCell = createCell(1);
    return {
      page: pageCell,
      resource: createTaskResource(pageCell, async (current) => {
        seen.push(current);
        return current;
      }),
    };
  });
  await settleResource();
  page.set(2);
  resource.restart();
  resource.restart();
  await settleResource();
  expect(seen).toEqual([1, 2]);
  resource.restart();
  await settleResource();
  expect(seen).toEqual([1, 2, 2]);
  dispose();
});

test.each([true, false])(
  "createTaskResource：跨 effect 更新后只启动最新任务，手动重启 %s",
  async (restart) => {
    let dispose = () => {};
    const seen: number[] = [];
    const { page } = createRoot((disposeRoot) => {
      dispose = disposeRoot;
      const pageCell = createCell(1);
      let taskResource: TaskResource<number> | null = null;
      createEffect(pageCell, (current) => {
        if (current === 2) {
          pageCell.set(3);
          if (restart) {
            taskResource?.restart();
          }
        }
      });
      const pageQuery = createValueMemo(() => pageCell());
      taskResource = createTaskResource(pageQuery, async (current) => {
        seen.push(current);
        return current;
      });
      return { page: pageCell };
    });
    await settleResource();
    page.set(2);
    await settleResource();
    expect(seen).toEqual([1, 3]);
    dispose();
  },
);

test("createTaskResource：取消待提交的重启后仍响应新的依赖变化", async () => {
  let dispose = () => {};
  const seen: number[] = [];
  const { page, resource } = createRoot((disposeRoot) => {
    dispose = disposeRoot;
    const pageCell = createCell(1);
    return {
      page: pageCell,
      resource: createTaskResource(pageCell, async (current) => {
        seen.push(current);
        return current;
      }),
    };
  });
  await settleResource();
  resource.restart();
  resource.cancel();
  await settleResource();
  expect(resource.state()).toBe("stopped");
  expect(seen).toEqual([1]);
  page.set(2);
  await settleResource();
  expect(seen).toEqual([1, 2]);
  dispose();
});

test("createTaskScope：宿主销毁后任务不再存活，新任务不执行", async () => {
  let dispose = () => {};
  const scope = createRoot((disposeRoot) => {
    dispose = disposeRoot;
    return createTaskScope();
  });
  const result = createCell("none");
  const aborted: boolean[] = [];
  scope.spawn(async (context) => {
    await gate();
    aborted.push(context.signal.aborted);
    if (!context.alive()) {
      return;
    }
    result.set("written");
  });
  dispose();
  await openGates();
  expect(result.peek()).toBe("none");
  expect(aborted).toEqual([true]);
  expect(scope.alive()).toBe(false);

  let ran = false;
  const late = scope.spawn(async () => {
    ran = true;
  });
  expect(late.finished()).toBe(true);
  expect(ran).toBe(false);
});

test("任务句柄：单独取消一个任务不影响同宿主的其他任务", async () => {
  let dispose = () => {};
  const scope = createRoot((disposeRoot) => {
    dispose = disposeRoot;
    return createTaskScope();
  });
  const seen: string[] = [];
  const first = scope.spawn(async (context) => {
    await gate();
    seen.push(`first:${context.alive()}`);
  });
  scope.spawn(async (context) => {
    await gate();
    seen.push(`second:${context.alive()}`);
  });
  first.cancel();
  expect(first.finished()).toBe(true);
  await openGates();
  expect(seen.sort()).toEqual(["first:false", "second:true"]);
  dispose();
});

test("createKeySelector：切换选中键时只唤醒旧键与新键的订阅者", () => {
  createRoot((dispose) => {
    const selected = createCell<string | null>("lot-1");
    const isSelected = createKeySelector(selected);
    const counts = new Map<string, number>([
      ["lot-1", 0],
      ["lot-2", 0],
      ["lot-3", 0],
    ]);

    for (const key of ["lot-1", "lot-2", "lot-3"]) {
      createEffect(
        () => isSelected(key),
        () => {
          counts.set(key, (counts.get(key) ?? 0) + 1);
        },
      );
    }
    flush();
    expect(Object.fromEntries(counts)).toEqual({ "lot-1": 1, "lot-2": 1, "lot-3": 1 });

    // 在无 owner 作用域直接调用时只做值判断，不建立订阅桶。
    expect(isSelected("lot-1")).toBe(true);
    expect(isSelected("lot-2")).toBe(false);

    selected.set("lot-2");
    flush();
    expect(Object.fromEntries(counts)).toEqual({ "lot-1": 2, "lot-2": 2, "lot-3": 1 });

    selected.set("lot-2");
    flush();
    expect(Object.fromEntries(counts)).toEqual({ "lot-1": 2, "lot-2": 2, "lot-3": 1 });
    dispose();
  });
});

test("createKeyedMapReader：Map 局部更新时只唤醒值真正变化的键", () => {
  createRoot((dispose) => {
    const entries = createCell<ReadonlyMap<string, number>>(
      new Map([
        ["a", 1],
        ["b", 2],
      ]),
    );
    const readKey = createKeyedMapReader(entries);
    const seenA: (number | undefined)[] = [];
    const seenB: (number | undefined)[] = [];

    createEffect(
      () => readKey("a"),
      (value) => {
        seenA.push(value);
      },
    );
    createEffect(
      () => readKey("b"),
      (value) => {
        seenB.push(value);
      },
    );
    flush();
    expect(seenA).toEqual([1]);
    expect(seenB).toEqual([2]);

    entries.set(
      new Map([
        ["a", 1],
        ["b", 3],
      ]),
    );
    flush();
    expect(seenA).toEqual([1]);
    expect(seenB).toEqual([2, 3]);
    dispose();
  });
});

test("createAliveFlag：作用域清理后为 false，没有作用域时永久存活", () => {
  const { alive, dispose } = createRoot((disposeRoot) => ({
    alive: createAliveFlag(),
    dispose: disposeRoot,
  }));
  expect(alive()).toBe(true);
  dispose();
  flush();
  expect(alive()).toBe(false);
  expect(createAliveFlag()()).toBe(true);
});

test("nextGeneration 到安全整数上限后停住", () => {
  expect(nextGeneration(0)).toBe(1);
  expect(nextGeneration(Number.MAX_SAFE_INTEGER - 1)).toBe(Number.MAX_SAFE_INTEGER);
  expect(nextGeneration(Number.MAX_SAFE_INTEGER)).toBe(Number.MAX_SAFE_INTEGER);
});
