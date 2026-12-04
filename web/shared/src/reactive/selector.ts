// 按键细粒度订阅选择器：把整表或整组状态变更从 O(N) 广播降为 O(ΔK) 精准唤醒。

import { type Accessor, createEffect, getOwner, onCleanup, untrack } from "solid-js";

import { type Cell, createCell } from "./cell";

interface KeyBucket {
  count: number;
  readonly revision: Cell<number>;
}

function subscribeKeyBucket<K>(buckets: Map<K, KeyBucket>, key: K): void {
  if (getOwner() === null) {
    return;
  }
  let bucket = buckets.get(key);
  if (bucket === undefined) {
    bucket = { count: 0, revision: createCell(0) };
    buckets.set(key, bucket);
  }
  bucket.count += 1;
  onCleanup(() => {
    if (bucket === undefined) {
      return;
    }
    bucket.count -= 1;
    if (bucket.count <= 0 && buckets.get(key) === bucket) {
      buckets.delete(key);
    }
  });
  bucket.revision();
}

function bumpBucket<K>(buckets: Map<K, KeyBucket>, key: K): void {
  const bucket = buckets.get(key);
  if (bucket !== undefined) {
    bucket.revision.update((value) => (value + 1) | 0);
  }
}

/**
 * 创建单值相等的按需选择器。
 * `source` 每次变化最多只通知旧值与新值对应的订阅者，避免 200 行列表全量重跑派生计算。
 */
export function createKeySelector<K>(
  source: Accessor<K>,
  equals: (left: K, right: K) => boolean = Object.is,
): (key: K) => boolean {
  if (getOwner() === null) {
    return (key: K): boolean => equals(source(), key);
  }
  let committed = untrack(source);
  const buckets = new Map<K, KeyBucket>();

  createEffect(source, (next) => {
    if (equals(committed, next)) {
      committed = next;
      return;
    }
    const previous = committed;
    committed = next;
    bumpBucket(buckets, previous);
    bumpBucket(buckets, next);
  });

  return (key: K): boolean => {
    subscribeKeyBucket(buckets, key);
    return equals(untrack(source), key);
  };
}

/**
 * 为只读 `Map` 创建按键分发的读取器。
 * 上游整张 `Map` 替换时，只通知值实际发生变化且存在活动订阅者的键。
 */
export function createKeyedMapReader<K, V>(
  source: Accessor<ReadonlyMap<K, V>>,
  equals: (left: V | undefined, right: V | undefined) => boolean = Object.is,
): (key: K) => V | undefined {
  if (getOwner() === null) {
    return (key: K): V | undefined => source().get(key);
  }
  let committed = untrack(source);
  const buckets = new Map<K, KeyBucket>();

  createEffect(source, (next) => {
    if (Object.is(committed, next)) {
      return;
    }
    const previous = committed;
    committed = next;
    for (const [key, bucket] of buckets) {
      if (!equals(previous.get(key), next.get(key))) {
        bucket.revision.update((value) => (value + 1) | 0);
      }
    }
  });

  return (key: K): V | undefined => {
    subscribeKeyBucket(buckets, key);
    return untrack(source).get(key);
  };
}

/**
 * 为只读对象映射（`Record<string, V>`）创建按键分发的读取器。
 * 上游记录替换时，只通知值实际发生变化且存在活动订阅者的键，免去拷贝到 Map 的开销。
 */
export function createKeyedRecordReader<V>(
  source: Accessor<Readonly<Record<string, V>>>,
  equals: (left: V | undefined, right: V | undefined) => boolean = Object.is,
): (key: string) => V | undefined {
  if (getOwner() === null) {
    return (key: string): V | undefined => {
      const record = source();
      return Object.hasOwn(record, key) ? record[key] : undefined;
    };
  }
  let committed = untrack(source);
  const buckets = new Map<string, KeyBucket>();

  createEffect(source, (next) => {
    if (Object.is(committed, next)) {
      return;
    }
    const previous = committed;
    committed = next;
    for (const [key, bucket] of buckets) {
      const prevValue = Object.hasOwn(previous, key) ? previous[key] : undefined;
      const nextValue = Object.hasOwn(next, key) ? next[key] : undefined;
      if (!equals(prevValue, nextValue)) {
        bucket.revision.update((value) => (value + 1) | 0);
      }
    }
  });

  return (key: string): V | undefined => {
    subscribeKeyBucket(buckets, key);
    const current = untrack(source);
    return Object.hasOwn(current, key) ? current[key] : undefined;
  };
}

/**
 * 为只读 `Set` 创建按键成员关系的细分读取器。
 * `Set` 替换时只通知成员状态真正反转（加入或移除）的活动订阅键。
 */
export function createKeyedSetReader<K>(source: Accessor<ReadonlySet<K>>): (key: K) => boolean {
  if (getOwner() === null) {
    return (key: K): boolean => source().has(key);
  }
  let committed = untrack(source);
  const buckets = new Map<K, KeyBucket>();

  createEffect(source, (next) => {
    if (Object.is(committed, next)) {
      return;
    }
    const previous = committed;
    committed = next;
    for (const [key, bucket] of buckets) {
      if (previous.has(key) !== next.has(key)) {
        bucket.revision.update((value) => (value + 1) | 0);
      }
    }
  });

  return (key: K): boolean => {
    subscribeKeyBucket(buckets, key);
    return untrack(source).has(key);
  };
}
