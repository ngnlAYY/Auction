// 记录详情页的读取骨架：按路由参数重挂载、按读取世代取数，再呈现加载、失败与内容三态。
// 带刷新入口的页头在此共用，未决命令面板与回执提示留在各页面；浮层或动作区卸载后的还焦也在此共用。

import { focusElementById } from "@auction/web-shared/platform/a11y";
import { topModal } from "@auction/web-shared/platform/a11y/escape";
import { sleep } from "@auction/web-shared/platform/timer";
import type { Cell } from "@auction/web-shared/reactive/cell";
import { createValueMemo } from "@auction/web-shared/reactive/memo";
import { createTaskResource } from "@auction/web-shared/reactive/resource";
import { createTaskScope, type TaskScope } from "@auction/web-shared/reactive/tasks";
import type { Result } from "@auction/web-shared/result";
import { AsyncState } from "@auction/web-shared/ui/components/async-state";
import { PageHeader } from "@auction/web-shared/ui/components/page-header";
import { t } from "@auction/web-shared/ui/i18n";
import type { JSX } from "@solidjs/web";
import { type Accessor, For, Match, Show, Switch, untrack } from "solid-js";

import { advanceCommandReload } from "./pending/sources";
import { RecordLoadFailure } from "./record-load-failure";

/** 路由复用同一组件实例时按记录身份重挂载，上一记录的资源、草稿与对话框随之卸载。 */
export function byRouteParam(
  value: () => string,
  render: (id: string) => JSX.Element,
): JSX.Element {
  return (
    <For each={[value()]} keyed={(id) => id}>
      {(id) => render(untrack(id))}
    </For>
  );
}

/** 当前世代的读取结果；加载中与读取失败时 `value` 为空。 */
export interface RecordRead<T> {
  readonly value: Accessor<T | null>;
  readonly error: Accessor<string | null>;
}

/**
 * 随读取世代重读一条记录。
 *
 * 不变量：刷新期间不展示上一世代的数据，避免按旧版本提交命令。
 */
export function useRecordRead<T>(
  refresh: Cell<number>,
  fetch: (signal: AbortSignal) => Promise<Result<T, string>>,
): RecordRead<T> {
  const read = createTaskResource(
    () => refresh(),
    async (generation, context) => ({ generation, result: await fetch(context.signal) }),
  );
  const loaded = createValueMemo((): Result<T, string> | null => {
    if (read.state() !== "ready") {
      return null;
    }
    const snapshot = read();
    return snapshot?.generation === refresh() ? snapshot.result : null;
  });
  const value = createValueMemo((): T | null => {
    const result = loaded();
    return result?.ok ? result.value : null;
  });
  const error = createValueMemo((): string | null => {
    const result = loaded();
    return result !== null && !result.ok ? result.error : null;
  });
  return { value, error };
}

/** 记录详情页的页头：读到记录后才给出刷新入口。 */
export function RecordHeader<T>(props: {
  readonly title: string;
  readonly headingId: string;
  readonly back: { readonly label: string; readonly href: string };
  readonly read: RecordRead<T>;
  readonly refresh: Cell<number>;
}): JSX.Element {
  // 重读期间刷新按钮会卸载，焦点交还给保留的标题。
  const focusTasks = createTaskScope();
  return (
    <PageHeader
      title={props.title}
      headingId={props.headingId}
      focusable={true}
      back={props.back}
      actions={
        <Show when={props.read.value()}>
          <button
            type="button"
            class="ui-button"
            onClick={() => {
              advanceCommandReload(props.refresh);
              restoreFocusIfLost(focusTasks, props.headingId);
            }}
          >
            {t("admin-record-refresh")}
          </button>
        </Show>
      }
    />
  );
}

/** 记录主体的三态：标识无效或读取失败、加载中、内容。 */
export function RecordBody<T>(props: {
  readonly read: RecordRead<T>;
  readonly loading: string;
  readonly message: (code: string) => string;
  readonly back: { readonly label: string; readonly href: string };
  readonly onRetry: () => void;
  /** 标识无法请求时的标题；给出时优先于其余状态，且不提供重试。 */
  readonly invalid?: string | null | undefined;
  readonly children: (value: Accessor<T>) => JSX.Element;
}): JSX.Element {
  const render = untrack(() => props.children);
  return (
    <Switch fallback={<AsyncState kind="loading" title={props.loading} />}>
      <Match when={props.invalid}>{(title) => <AsyncState kind="error" title={title()} />}</Match>
      <Match when={props.read.error()}>
        {(error) => (
          <RecordLoadFailure
            code={error()}
            message={props.message(error())}
            back={props.back}
            onRetry={() => props.onRetry()}
          />
        )}
      </Match>
      <Match when={props.read.value()}>{(value) => render(value)}</Match>
    </Switch>
  );
}

/** 等浮层与焦点陷阱完成还焦后，仅在焦点已落空且没有模态层时聚焦指定标题。 */
export function restoreFocusIfLost(tasks: TaskScope, elementId: string): void {
  tasks.spawn(async (context) => {
    if (!(await sleep(0, context.signal)) || !context.alive() || typeof document === "undefined") {
      return;
    }
    const focus = document.activeElement;
    if (
      (focus === null || focus === document.body || focus === document.documentElement) &&
      topModal(document) === null
    ) {
      focusElementById(elementId);
    }
  });
}
