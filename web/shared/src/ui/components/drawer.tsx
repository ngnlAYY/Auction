// 抽屉与底部面板：Portal 渲染，遮罩与面板分属 --z-scrim / --z-drawer。
// 暴露 [role="dialog"][aria-modal="true"]、aria-labelledby 与 tabindex="-1"，直接接入根壳层的
// 焦点陷阱（循环、背景滚动锁、关闭后还焦）；本组件只负责 markup 与 Escape/遮罩关闭语义。

import type { JSX } from "@solidjs/web";
import { Portal } from "@solidjs/web";
import { onSettled, Show } from "solid-js";

import { OverlayCloseButton } from "./dialog";

/** 抽屉的标题、方位、关闭语义与内容槽。 */
export interface DrawerProps {
  readonly title: string;
  readonly closeLabel: string;
  /** `end` 从右侧滑入（手机满屏），`bottom` 是底部面板；默认 `end`。 */
  readonly side?: "end" | "bottom" | undefined;
  /** 抽屉宽度，写入 `--drawer-inline-size`（如 `28rem`）；省略取共享默认。 */
  readonly inlineSize?: string | undefined;
  /** 标题元素 id，供调用方的测试或外部引用；省略则自动生成。 */
  readonly headingId?: string | undefined;
  /** 点击遮罩是否关闭；有未提交输入的面板应设为 false。默认 true。 */
  readonly dismissOnScrim?: boolean | undefined;
  readonly busy?: boolean | undefined;
  /**
   * 关闭键是否带 autofocus，默认 true（打开时焦点落在关闭键）。抽屉内再开弹窗的页面在弹窗打开期间改传
   * false：弹窗关闭后焦点陷阱会把焦点交给抽屉内带 autofocus 的控件，没有关闭键的 autofocus 时才能回到触发按钮。
   */
  readonly autofocusClose?: boolean | undefined;
  readonly onClose: () => void;
  readonly children: JSX.Element;
  readonly footer?: JSX.Element;
}

// 同一页面可能同时存在多个抽屉，aria-labelledby 需要全页唯一的 id。
let nextDrawerId = 1;

/** 渲染抽屉；`busy` 时 Escape、遮罩与关闭键都不关闭。 */
export function Drawer(props: DrawerProps): JSX.Element {
  const titleId = props.headingId ?? `ui-drawer-title-${nextDrawerId}`;
  nextDrawerId += 1;
  const side = props.side ?? "end";
  let panel: HTMLElement | null = null;
  // 长按 Enter/Space 打开抽屉时，重复按键会落到刚获得焦点的关闭键上；捕获阶段拦掉按钮类目标上的重复触发，
  // 避免抽屉被同一次按压立刻关掉，也避免抽屉内按钮被重复点击。文本输入不受影响。
  onSettled(() => {
    const element = panel;
    // 非浏览器宿主（测试用的轻量 DOM）没有事件监听接口，此时没有按键重复可拦。
    if (element === null || typeof element.addEventListener !== "function") {
      return undefined;
    }
    const guard = (event: KeyboardEvent): void => {
      if (!event.repeat || (event.key !== "Enter" && event.key !== " ")) {
        return;
      }
      const target = event.target instanceof Element ? event.target : null;
      if (target?.closest("button, a[href], summary, [role=button]") != null) {
        event.preventDefault();
      }
    };
    element.addEventListener("keydown", guard, true);
    return () => element.removeEventListener("keydown", guard, true);
  });
  const requestClose = (): void => {
    if (props.busy !== true) {
      props.onClose();
    }
  };
  return (
    <Portal>
      {/* biome-ignore lint/a11y/noStaticElementInteractions: 遮罩只承担关闭点击，键盘关闭由面板根处理。 */}
      {/* biome-ignore lint/a11y/useKeyWithClickEvents: 面板根统一处理 Escape，遮罩不单独接收键盘。 */}
      <div
        class="ui-drawer__scrim"
        onClick={(event) => {
          event.stopPropagation?.();
          if (props.dismissOnScrim !== false) {
            requestClose();
          }
        }}
      />
      <aside
        class={["ui-drawer", `ui-drawer--${side}`]}
        role="dialog"
        aria-modal="true"
        aria-labelledby={titleId}
        tabindex="-1"
        ref={(element) => {
          panel = element;
        }}
        style={
          props.inlineSize === undefined ? undefined : { "--drawer-inline-size": props.inlineSize }
        }
        onKeyDown={(event) => {
          if (event.key !== "Escape" || event.isComposing) {
            return;
          }
          event.preventDefault();
          event.stopPropagation?.();
          requestClose();
        }}
      >
        <header class="ui-drawer__head">
          <h2 id={titleId} class="ui-drawer__title">
            {props.title}
          </h2>
          <OverlayCloseButton
            label={props.closeLabel}
            disabled={props.busy === true}
            autofocus={props.autofocusClose !== false}
            onClose={requestClose}
          />
        </header>
        <div class="ui-drawer__body">{props.children}</div>
        <Show when={props.footer}>
          {(footer) => <footer class="ui-drawer__foot">{footer()}</footer>}
        </Show>
      </aside>
    </Portal>
  );
}
