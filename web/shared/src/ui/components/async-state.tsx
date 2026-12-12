// 数据读取状态块：加载、空、引导、错误、不可用与不存在共用同一外观（实线左强调卡）。
// role 与 aria-busy 由组件按 kind 决定，调用方不再手写；文案一律由调用方经 props 传入。

import type { JSX } from "@solidjs/web";
import { Match, Show, Switch } from "solid-js";

import { unreachable } from "../../result";

/** 状态种类：决定左强调条颜色与无障碍角色。 */
export type AsyncStateKind = "loading" | "empty" | "idle" | "error" | "unavailable" | "not-found";

/** 重试入口：渲染为主要按钮。 */
export interface AsyncStateRetry {
  readonly label: string;
  readonly onRetry: () => void;
}

/** 次要动作：带 `href` 渲染为链接，带 `onClick` 渲染为按钮，外观都是默认次要按钮。 */
export type AsyncStateAction =
  | { readonly label: string; readonly href: string }
  | { readonly label: string; readonly onClick: () => void };

/** 状态块的文案、形态与动作。 */
export interface AsyncStateProps {
  readonly kind: AsyncStateKind;
  /** 以结果开头的一句话。 */
  readonly title: string;
  /** 给出下一步；省略时不渲染。 */
  readonly detail?: string | undefined;
  /** `card` 是独立卡片；`embedded` 无边无底，用于卡片、抽屉、弹窗与分区内部。 */
  readonly variant?: "card" | "embedded" | undefined;
  /** 需要进入文档大纲时指定标题级别；默认是普通段落。 */
  readonly headingLevel?: 2 | 3 | 4 | undefined;
  readonly retry?: AsyncStateRetry | undefined;
  readonly action?: AsyncStateAction | undefined;
  /** 引导提示等附加内容。 */
  readonly children?: JSX.Element;
  /** 兼容旧接口：与 `onRetry` 同时提供时等价于 `retry`。 */
  readonly retryLabel?: string | undefined;
  readonly onRetry?: (() => void) | undefined;
}

// 同一页面可能出现多个状态块，aria-labelledby 需要全页唯一 id。
let nextAsyncStateId = 1;

/** 展示异步数据的读取状态。
 * 只呈现调用方已判定的安全文案，不把错误正文直接展示给浏览器；旧的 `retryLabel` 与 `onRetry`
 * 须同时提供才渲染重试按钮，避免只有样式没有行为的假按钮。 */
export function AsyncState(props: AsyncStateProps): JSX.Element {
  const titleId = `async-state-title-${nextAsyncStateId}`;
  nextAsyncStateId += 1;
  const retry = (): AsyncStateRetry | null => {
    if (props.retry !== undefined) {
      return props.retry;
    }
    const label = props.retryLabel;
    const onRetry = props.onRetry;
    return label === undefined || onRetry === undefined ? null : { label, onRetry };
  };
  const hasActions = (): boolean => retry() !== null || props.action !== undefined;
  return (
    <section
      class={[
        "ui-async-state",
        asyncStateKindClass(props.kind),
        { "ui-async-state--embedded": props.variant === "embedded" },
      ]}
      role={asyncStateRole(props.kind)}
      aria-busy={asyncStateBusy(props.kind)}
      aria-labelledby={titleId}
    >
      <Switch
        fallback={
          <p id={titleId} class="ui-async-state__title">
            {props.title}
          </p>
        }
      >
        <Match when={props.headingLevel === 2}>
          <h2 id={titleId} class="ui-async-state__title">
            {props.title}
          </h2>
        </Match>
        <Match when={props.headingLevel === 3}>
          <h3 id={titleId} class="ui-async-state__title">
            {props.title}
          </h3>
        </Match>
        <Match when={props.headingLevel === 4}>
          <h4 id={titleId} class="ui-async-state__title">
            {props.title}
          </h4>
        </Match>
      </Switch>
      <Show when={props.detail}>
        {(detail) => <p class="ui-async-state__detail">{detail()}</p>}
      </Show>
      {props.children}
      <Show when={hasActions()}>
        <div class="ui-async-state__actions">
          <Show when={retry()}>
            {(action) => (
              <button
                type="button"
                class="ui-button ui-button--primary ui-async-state__retry"
                onClick={() => action().onRetry()}
              >
                {action().label}
              </button>
            )}
          </Show>
          <Show when={props.action}>
            {(action) => (
              <Show
                when={hrefOf(action())}
                fallback={
                  <button type="button" class="ui-button" onClick={() => clickOf(action())?.()}>
                    {action().label}
                  </button>
                }
              >
                {(href) => (
                  <a class="ui-button" href={href()}>
                    {action().label}
                  </a>
                )}
              </Show>
            )}
          </Show>
        </div>
      </Show>
    </section>
  );
}

/** 无障碍角色：只有错误是 alert（隐含 assertive），其余都是 status（隐含 polite）。 */
export function asyncStateRole(kind: AsyncStateKind): "status" | "alert" {
  return kind === "error" ? "alert" : "status";
}

/** 只有读取中声明 `aria-busy`，其余种类不输出该属性。 */
export function asyncStateBusy(kind: AsyncStateKind): "true" | undefined {
  return kind === "loading" ? "true" : undefined;
}

function hrefOf(action: AsyncStateAction): string | null {
  return "href" in action ? action.href : null;
}

function clickOf(action: AsyncStateAction): (() => void) | null {
  return "onClick" in action ? action.onClick : null;
}

function asyncStateKindClass(kind: AsyncStateKind): string {
  switch (kind) {
    case "loading":
      return "ui-async-state--loading";
    case "empty":
      return "ui-async-state--empty";
    case "idle":
      return "ui-async-state--idle";
    case "error":
      return "ui-async-state--error";
    case "unavailable":
      return "ui-async-state--unavailable";
    case "not-found":
      return "ui-async-state--not-found";
    default:
      return unreachable(kind);
  }
}
