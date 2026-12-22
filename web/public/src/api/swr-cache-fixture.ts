// SWR 缓存测试共用的请求结果构造与读取入口。

import type { Result } from "@auction/web-shared/result";

import { type FetchOutcome, getOrFetch, LIVE_TTL_MILLIS } from "./swr-cache";

export type Value = string;
export type Failure = string;
export type Outcome = FetchOutcome<Value, Failure>;

/** 测试用的可变格子：时钟与请求计数。 */
export interface Cell<T> {
  value: T;
}

export const TYPE_ID = "swr-cache-test";
export const ABORT_ERROR = "aborted";

export const passiveSignal = (): AbortSignal => new AbortController().signal;

export function changed(value: Value, etag: string | null = null): Outcome {
  return { kind: "changed", value, etag };
}

export function notModified(): Outcome {
  return { kind: "not_modified" };
}

export function transport(error: Failure): Outcome {
  return { kind: "transport", error };
}

export function busy(error: Failure): Outcome {
  return { kind: "busy", error };
}

export function rejected(error: Failure): Outcome {
  return { kind: "rejected", error };
}

/** 计数后同步给出结果的读取；时钟取自 `now`。 */
export async function call(
  url: string,
  now: Cell<number>,
  ttlMillis: number,
  calls: Cell<number>,
  outcome: (etag: string | null) => Outcome,
): Promise<Result<Value, Failure>> {
  return getOrFetch(
    url,
    ttlMillis,
    TYPE_ID,
    async (etag) => {
      calls.value += 1;
      return outcome(etag);
    },
    ABORT_ERROR,
    passiveSignal(),
    () => now.value,
  );
}

/** 原样使用 `load` 发起读取，不加异步包装；用于控制请求在途顺序的用例。 */
export function startRead(
  url: string,
  now: Cell<number>,
  load: (etag: string | null) => Promise<Outcome>,
  options: { readonly ttlMillis?: number; readonly signal?: AbortSignal } = {},
): Promise<Result<Value, Failure>> {
  return getOrFetch(
    url,
    options.ttlMillis ?? LIVE_TTL_MILLIS,
    TYPE_ID,
    load,
    ABORT_ERROR,
    options.signal ?? passiveSignal(),
    () => now.value,
  );
}
