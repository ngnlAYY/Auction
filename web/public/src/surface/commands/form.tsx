// 竞价与代理表单共用的控件：打开即聚焦、代理上限输入、校验错误与底部确认按钮。

import type { Cell } from "@auction/web-shared/reactive/cell";
import type { JSX } from "@solidjs/web";
import { flush, onSettled, Show } from "solid-js";

import { AmountHint } from "./pending";

/** 首次渲染完成后聚焦金额框。ref 回调内不能创建 onSettled，因此只保存元素，聚焦登记在组件体内。 */
export function createSettledFocus() {
  let input: HTMLInputElement | undefined;
  const focus = (): void => {
    input?.focus();
  };
  onSettled(() => {
    focus();
  });
  return {
    ref(element: HTMLInputElement): void {
      input = element;
    },
    focus,
  };
}

/** 代理上限的标签、输入框与换算提示；改写即撤下上一次的校验错误。 */
export function ProxyMaximumInput(props: {
  readonly id: string;
  readonly label: string;
  readonly hintId: string;
  readonly errorId: string;
  readonly amount: Cell<string>;
  readonly validation: Cell<string | null>;
  readonly inputRef: (element: HTMLInputElement) => void;
  readonly disabled?: boolean;
}): JSX.Element {
  return (
    <>
      <label for={props.id}>{props.label}</label>
      <input
        class="ui-input"
        id={props.id}
        name="maximum_amount"
        type="text"
        autofocus={true}
        // 代理上限允许 K/M 缩写，手机键盘必须保留字母输入入口。
        inputmode="text"
        enterkeyhint="done"
        autocapitalize="none"
        autocomplete="off"
        spellcheck="false"
        aria-invalid={props.validation() !== null ? "true" : "false"}
        aria-describedby={
          props.validation() !== null ? `${props.hintId} ${props.errorId}` : props.hintId
        }
        disabled={props.disabled}
        value={props.amount()}
        ref={props.inputRef}
        onInput={(event) => {
          props.amount.set(event.currentTarget.value);
          if (props.validation.peek() !== null) {
            props.validation.set(null);
          }
        }}
      />
      <AmountHint value={props.amount()} id={props.hintId} invalidKey="proxy-invalid-amount" />
    </>
  );
}

/** 表单的本地校验错误；没有错误时不渲染节点。 */
export function FormError(props: {
  readonly id: string;
  readonly message: string | null;
}): JSX.Element {
  return (
    <Show when={props.message !== null}>
      <p id={props.id} class="ui-field-message ui-field-message--error" role="alert">
        {props.message}
      </p>
    </Show>
  );
}

/** 表单底部按钮：确认视图里左键退回编辑，编辑视图里关闭弹窗；右键提交当前阶段。 */
export function BidFormActions(props: {
  readonly command: {
    readonly confirmation: () => unknown;
    readonly cancelConfirmation: () => void;
  };
  readonly confirming: boolean;
  readonly backLabel: string;
  readonly submitLabel: string;
  readonly disabled: boolean;
  readonly describedBy: string | undefined;
  readonly onClose: () => void;
  /** 退回编辑视图后把焦点交回金额框。 */
  readonly onBack: () => void;
}): JSX.Element {
  return (
    <div class="ui-dialog__actions">
      <button
        class="ui-button"
        type="button"
        onClick={() => {
          if (props.command.confirmation() !== null) {
            props.command.cancelConfirmation();
            // 重新挂载的输入框不会应用 autofocus；焦点若留在本按钮，再按一次回车就成了关闭弹窗。
            flush();
            props.onBack();
          } else {
            props.onClose();
          }
        }}
      >
        {props.backLabel}
      </button>
      <button
        class="ui-button ui-button--primary"
        type="submit"
        // 用 Enter 提交金额后输入框被确认面板替换；确认视图的首选焦点是确认按钮，否则焦点陷阱会
        // 落到弹窗右上角的关闭按钮，再按一次 Enter 就成了关闭弹窗。编辑态的首选焦点仍是金额框。
        autofocus={props.confirming}
        disabled={props.disabled}
        aria-describedby={props.describedBy}
      >
        {props.submitLabel}
      </button>
    </div>
  );
}
