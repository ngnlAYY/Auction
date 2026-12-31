// 可访问对话框外壳；遮罩点击不关闭，Escape 在空闲时关闭。
// 焦点循环、初始聚焦、关闭后恢复与背景滚动锁由 useDialogFocusTrap 统一处理（它识别
// `[role="dialog"][aria-modal="true"]`）；本组件只负责 markup 与关闭语义。
// `busy` 时 Escape 与关闭按钮禁用；内容区取消按钮由调用方同步保护。
// 头部关闭按钮只显示图标“×”，可访问名称取 closeLabel，避免与内容区底部的取消按钮重复显示两个“取消”。
// 内容区按需使用 `DialogActions`（右对齐，主操作放在最后；破坏性弹窗把初始焦点
// 放在“取消”上）；只有取消与确认两个按钮时用 `ConfirmActions`。

import type { JSX } from "@solidjs/web";

import { createValueMemo } from "../../reactive/memo";

/** 模态弹窗的标题、关闭语义与内容槽。 */
export interface DialogProps {
  readonly title: string;
  readonly closeLabel: string;
  readonly busy?: boolean;
  /** `wide` 取 40rem 宽度（默认 32rem），取代按内容探测的特例。 */
  readonly size?: "wide";
  readonly onClose: () => void;
  readonly children: JSX.Element;
}

// 同一页面可能同时存在多个弹窗（嵌套或队列），aria-labelledby 需要全页唯一的 id。
let nextDialogId = 1;

/** 模态弹窗外壳：遮罩、居中/贴底面板、标题栏与受 busy 守卫的 Escape/关闭按钮。
 * `children` 是内容槽；焦点陷阱始终把 DOM 中最内层弹窗视为当前焦点范围。 */
export function Dialog(props: DialogProps): JSX.Element {
  const titleId = `ui-dialog-title-${nextDialogId}`;
  nextDialogId += 1;
  // 事件处理器内会读取 `busy`，必须在组件宿主内固定，避免懒 getter 在事件里脱离宿主求值。
  const busy = createValueMemo(() => props.busy === true);
  // Escape 关闭挂在遮罩根上；stopPropagation 避免嵌套弹窗时一次 Escape 连关两层。
  return (
    // biome-ignore lint/a11y/noStaticElementInteractions: 遮罩只承担 Escape 与冒泡拦截，交互面板在内层。
    <div
      class="ui-dialog"
      role="presentation"
      onClick={(event) => event.stopPropagation()}
      onKeyDown={(event) => {
        // 长按 Enter/Space 打开或切换弹窗内容时，重复按键会落到刚获得焦点的按钮上（含确认键）；
        // 取消默认动作，一次按压不能既进入确认视图又提交确认。文本输入不受影响。
        if (event.repeat && (event.key === "Enter" || event.key === " ")) {
          const target = event.target instanceof Element ? event.target : null;
          if (target?.closest("button, a[href], summary, [role=button]") != null) {
            event.preventDefault();
          }
          return;
        }
        if (event.key !== "Escape" || event.isComposing) {
          return;
        }
        event.preventDefault();
        event.stopPropagation();
        if (!busy()) {
          props.onClose();
        }
      }}
    >
      {/* biome-ignore lint/a11y/useKeyWithClickEvents: 面板只阻止点击冒泡，键盘关闭由遮罩根统一处理。 */}
      <section
        class={["ui-dialog__panel", { "ui-dialog__panel--wide": props.size === "wide" }]}
        role="dialog"
        aria-modal="true"
        aria-labelledby={titleId}
        tabindex="-1"
        onClick={(event) => event.stopPropagation()}
      >
        <div class="ui-dialog__header">
          <h2 class="ui-dialog__title" id={titleId}>
            {props.title}
          </h2>
          <OverlayCloseButton
            label={props.closeLabel}
            disabled={busy()}
            extraClass="ui-dialog__close"
            onClose={() => props.onClose()}
          />
        </div>
        {props.children}
      </section>
    </div>
  );
}

/** 弹窗操作区：右对齐、主操作在后；触控断点改为整行双按钮。 */
export function DialogActions(props: { readonly children: JSX.Element }): JSX.Element {
  return <div class="ui-dialog__actions">{props.children}</div>;
}

/** 取消与确认两个按钮的文案、动作与状态。 */
export interface ConfirmActionsProps {
  readonly cancelLabel: string;
  readonly confirmLabel: string;
  readonly onCancel: (event: MouseEvent) => void;
  /** 省略时确认键是所在表单的提交键（`type="submit"`），给出时是普通按钮。 */
  readonly onConfirm?: () => void;
  readonly cancelDisabled?: boolean;
  readonly confirmDisabled?: boolean;
  /** 确认键语气，默认 `primary`；`default` 不加语气类。 */
  readonly tone?: "primary" | "danger" | "default";
  readonly autofocusCancel?: boolean;
  readonly autofocusConfirm?: boolean;
}

/** “取消 + 确认”操作区：取消在前、确认在后；破坏性弹窗给 `autofocusCancel`。 */
export function ConfirmActions(props: ConfirmActionsProps): JSX.Element {
  return (
    <DialogActions>
      <button
        type="button"
        class="ui-button"
        disabled={props.cancelDisabled === true}
        autofocus={props.autofocusCancel === true}
        onClick={(event) => props.onCancel(event)}
      >
        {props.cancelLabel}
      </button>
      <button
        type={props.onConfirm === undefined ? "submit" : "button"}
        class={[
          "ui-button",
          {
            "ui-button--primary": props.tone === undefined || props.tone === "primary",
            "ui-button--danger": props.tone === "danger",
          },
        ]}
        disabled={props.confirmDisabled === true}
        autofocus={props.autofocusConfirm === true}
        onClick={() => props.onConfirm?.()}
      >
        {props.confirmLabel}
      </button>
    </DialogActions>
  );
}

// 关闭键放在本文件而非独立模块：测试夹具按源码名单加载 dialog.tsx，独立模块会落到名单外而渲染为空。
/** 关闭键的名称、尺寸与行为；`extraClass` 让调用方追加别名或定位类。 */
export interface OverlayCloseButtonProps {
  readonly label: string;
  readonly onClose: () => void;
  readonly disabled?: boolean;
  readonly small?: boolean;
  readonly autofocus?: boolean;
  readonly extraClass?: string;
}

/** 渲染统一外观的关闭键；触控断点由样式放大到 `--size-target`。 */
export function OverlayCloseButton(props: OverlayCloseButtonProps): JSX.Element {
  return (
    <button
      type="button"
      class={[
        "ui-overlay-close",
        { "ui-overlay-close--sm": props.small === true },
        props.extraClass ?? "",
      ]}
      aria-label={props.label}
      title={props.label}
      disabled={props.disabled === true}
      autofocus={props.autofocus === true}
      onClick={() => props.onClose()}
    >
      <svg
        viewBox="0 0 24 24"
        fill="none"
        stroke="currentColor"
        stroke-width="2"
        stroke-linecap="round"
        aria-hidden="true"
      >
        <path d="M6 6l12 12M18 6L6 18" />
      </svg>
    </button>
  );
}
