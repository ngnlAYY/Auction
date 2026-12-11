// 异步读取结果拆成 loading/error/ready 三态的响应式视图；页面的 Match/Show 直接消费。

import { createRefMemo } from "@auction/web-shared/reactive/memo";
import type { Result } from "@auction/web-shared/result";
import type { Accessor } from "solid-js";

/** 分区内容视图；首次完成前是 loading，读取失败时保留稳定错误码。 */
export type SectionView<T> =
  | { readonly kind: "loading" }
  | { readonly kind: "error"; readonly code: string }
  | { readonly kind: "ready"; readonly page: T };

const LOADING_SECTION_VIEW = Object.freeze({ kind: "loading" } as const);

/** 读取完成前是加载态；失败与成功都保留稳定错误码/整页快照。 */
function sectionView<T>(result: Result<T, string> | null): SectionView<T> {
  if (result === null) {
    return LOADING_SECTION_VIEW;
  }
  return result.ok ? { kind: "ready", page: result.value } : { kind: "error", code: result.error };
}

/** 一个分区的展示视图、整页快照与错误码；三者都只在对应读取完成时才有值。 */
export interface SectionReads<T> {
  readonly view: Accessor<SectionView<T>>;
  readonly page: Accessor<T | null>;
  readonly error: Accessor<{ readonly code: string } | null>;
}

/** 把页面读取结果拆成 loading/error/ready；分页资源已按请求身份隐藏旧快照。`createMemo` 决定下游去重口径：缺省按引用，传 `createValueMemo` 则按结构。 */
export function useSectionReads<T>(
  result: Accessor<Result<T, string> | null>,
  createMemo: <V>(compute: () => V) => Accessor<V> = createRefMemo,
): SectionReads<T> {
  const view = createMemo((): SectionView<T> => sectionView(result()));
  const page = createMemo((): T | null => {
    const current = view();
    return current.kind === "ready" ? current.page : null;
  });
  const error = createMemo((): { readonly code: string } | null => {
    const current = view();
    return current.kind === "error" ? current : null;
  });
  return { view, page, error };
}
