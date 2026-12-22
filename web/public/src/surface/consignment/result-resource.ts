// 寄售读取的结果封装：按发起请求时的依赖快照过滤结果，拆出取值与错误两个访问器。

import { createRefMemo } from "@auction/web-shared/reactive/memo";
import { createTaskResource, type ResourceState } from "@auction/web-shared/reactive/resource";
import type { Result } from "@auction/web-shared/result";

/** 一份返回 `Result` 的异步读取；访问器随读取结果与展示资格更新。 */
export interface ResultResource<T, E> {
  /** 有展示资格的结果取值；失败、未完成、无需读取或已失去资格时为 null。 */
  value(): T | null;
  error(): E | null;
  state(): ResourceState;
  /** 保留旧结果重读。 */
  restart(): void;
  /** 丢弃旧结果后重读。 */
  reload(): void;
}

/**
 * `source` 原样作为读取依赖交给 `createTaskResource`；`load` 返回 null 表示当前无需读取。
 * 不变量：`current` 判定发起请求时的依赖是否仍有展示资格；缺省沿用最近一次完成的结果。
 */
export function createResultResource<K, T, E>(
  source: () => K,
  load: (requested: K, signal: AbortSignal) => Promise<Result<T, E> | null>,
  current: (requested: K) => boolean = () => true,
): ResultResource<T, E> {
  const read = createTaskResource(source, async (requested, context) => {
    const result = await load(requested, context.signal);
    return { requested, result };
  });
  const result = (): Result<T, E> | null => {
    const loaded = read();
    if (loaded === undefined || loaded.result === null) return null;
    return current(loaded.requested) ? loaded.result : null;
  };
  return {
    value: () => {
      const settled = result();
      return settled?.ok === true ? settled.value : null;
    },
    error: () => {
      const settled = result();
      return settled?.ok === false ? settled.error : null;
    },
    state: () => read.state(),
    restart: () => read.restart(),
    reload: () => {
      read.clear();
      read.restart();
    },
  };
}

/**
 * 同一目标最近一次成功的投影：后台重读失败、丢弃旧结果重读或暂时失去读取资格时继续保留，
 * 供页面维持子树挂载；更换目标或 `gone` 认定目标已不可见时立即撤下。
 * 保留值可能已过期，不能据此启用写入。
 */
export function createRetainedValue<T, E>(
  read: Pick<ResultResource<T, E>, "value" | "error">,
  target: () => string,
  gone: (error: E) => boolean,
): () => T | null {
  let kept: { readonly target: string; readonly value: T } | null = null;
  return createRefMemo(() => {
    const current = target();
    const value = read.value();
    const error = read.error();
    if (value !== null) kept = { target: current, value };
    else if (kept?.target !== current || (error !== null && gone(error))) kept = null;
    return kept?.value ?? null;
  });
}
