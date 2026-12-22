// Admin 的下拉、文本输入与单行字段消息原语。
// 标记结构与各页手写版本一致：下拉是包住控件的 `label.ui-field`；文本字段是“标签、控件、错误”
// 三个同级节点，需要 `ui-field` 包装时由调用方书写。

import type { JSX } from "@solidjs/web";
import { For, Show } from "solid-js";

/** 下拉选项：提交值与显示文案。 */
export type SelectOption = readonly [value: string, label: string];

/** 带标签下拉的通用属性。 */
interface SelectBaseProps {
  readonly label: string;
  readonly value: string;
  /** 控件 id；给出时标签同时用 `for` 指向它。清除筛选后的焦点目标依赖它。 */
  readonly id?: string | undefined;
  readonly name?: string | undefined;
  readonly autocomplete?: "off" | undefined;
  readonly onChange: (value: string) => void;
}

/** 选项由调用方给全的带标签下拉。 */
export function SelectField(
  props: SelectBaseProps & { readonly options: readonly SelectOption[] },
): JSX.Element {
  return (
    <label class="ui-field" for={props.id}>
      <span class="ui-field__label">{props.label}</span>
      <select
        class="ui-input ui-input--select"
        id={props.id}
        name={props.name}
        autocomplete={props.autocomplete}
        value={props.value}
        onChange={(event) => props.onChange(event.currentTarget.value)}
      >
        <For each={props.options} keyed={false}>
          {(option) => <option value={option()[0]}>{option()[1]}</option>}
        </For>
      </select>
    </label>
  );
}

/** 按闭集取值筛选列表的下拉；给出 `allLabel` 时首项是取值为空串的“全部”。 */
export function SelectFilter<Choice extends string>(
  props: SelectBaseProps & {
    readonly options: readonly Choice[];
    readonly optionLabel: (choice: Choice) => string;
    readonly allLabel?: string | undefined;
  },
): JSX.Element {
  const options = (): SelectOption[] => {
    const choices = props.options.map(
      (choice): SelectOption => [choice, props.optionLabel(choice)],
    );
    return props.allLabel === undefined ? choices : [["", props.allLabel], ...choices];
  };
  return (
    <SelectField
      label={props.label}
      value={props.value}
      id={props.id}
      name={props.name}
      autocomplete={props.autocomplete}
      options={options()}
      onChange={(value) => props.onChange(value)}
    />
  );
}

/** 文本字段的控件属性与错误呈现。 */
export interface TextFieldProps {
  readonly id: string;
  readonly label: JSX.Element;
  readonly value: string;
  readonly onInput: (value: string) => void;
  /** 省略表示该字段不做校验（不输出 `aria-invalid`）；`null` 表示当前无错误。 */
  readonly error?: string | null | undefined;
  /** 错误段落类名；默认是 `ui-field-message ui-field-message--error`。 */
  readonly errorClass?: string | undefined;
  /** 错误段落是否带 `role="alert"`，默认带。 */
  readonly errorAlert?: boolean | undefined;
  /** 给出时渲染多行 `textarea`。 */
  readonly rows?: number | undefined;
  /** 单行输入的类型，默认不写属性。 */
  readonly type?: "text" | "number" | "password" | "search" | "datetime-local" | undefined;
  readonly name?: string | undefined;
  /** 追加在 `ui-input` 之后。 */
  readonly class?: string | undefined;
  readonly labelClass?: string | undefined;
  readonly required?: boolean | undefined;
  readonly disabled?: boolean | undefined;
  readonly autocomplete?: "off" | undefined;
  /** 只用于关闭拼写检查；布尔 `false` 会让 Solid 删掉属性，因此取字符串。 */
  readonly spellcheck?: "false" | undefined;
  readonly inputmode?: "numeric" | undefined;
  readonly min?: string | undefined;
  readonly maxlength?: string | undefined;
}

/** 标签、输入控件与紧随其后的错误段落；错误段落 id 固定为 `{id}-error`。 */
export function TextField(props: TextFieldProps): JSX.Element {
  const errorId = (): string => `${props.id}-error`;
  const invalid = (): "true" | "false" | undefined => {
    if (props.error === undefined) return undefined;
    return props.error === null ? "false" : "true";
  };
  const describedBy = (): string | undefined => (invalid() === "true" ? errorId() : undefined);
  const controlClass = (): string =>
    props.class === undefined ? "ui-input" : `ui-input ${props.class}`;
  return (
    <>
      <label class={props.labelClass} for={props.id}>
        {props.label}
      </label>
      <Show
        when={props.rows !== undefined}
        fallback={
          <input
            class={controlClass()}
            id={props.id}
            name={props.name}
            type={props.type}
            inputmode={props.inputmode}
            min={props.min}
            maxlength={props.maxlength}
            required={props.required === true}
            disabled={props.disabled === true}
            autocomplete={props.autocomplete}
            spellcheck={props.spellcheck}
            aria-invalid={invalid()}
            aria-describedby={describedBy()}
            value={props.value}
            onInput={(event) => props.onInput(event.currentTarget.value)}
          />
        }
      >
        <textarea
          class={controlClass()}
          id={props.id}
          name={props.name}
          rows={props.rows}
          maxlength={props.maxlength}
          required={props.required === true}
          disabled={props.disabled === true}
          autocomplete={props.autocomplete}
          spellcheck={props.spellcheck}
          aria-invalid={invalid()}
          aria-describedby={describedBy()}
          value={props.value}
          onInput={(event) => props.onInput(event.currentTarget.value)}
        />
      </Show>
      <Show when={props.error}>
        {(message) => (
          <p
            id={errorId()}
            class={props.errorClass ?? "ui-field-message ui-field-message--error"}
            role={props.errorAlert === false ? undefined : "alert"}
          >
            {message()}
          </p>
        )}
      </Show>
    </>
  );
}

/** 单行字段消息；`message` 为空时不渲染。错误用 `alert`，成功用 `status`，提示不带角色。 */
export function FieldMessage(props: {
  readonly message: string | null | undefined;
  readonly tone?: "error" | "success" | "hint" | undefined;
  readonly id?: string | undefined;
}): JSX.Element {
  const tone = (): "error" | "success" | "hint" => props.tone ?? "error";
  const role = (): "alert" | "status" | undefined => {
    if (tone() === "hint") return undefined;
    return tone() === "error" ? "alert" : "status";
  };
  return (
    <Show when={props.message}>
      {(message) => (
        <p id={props.id} class={`ui-field-message ui-field-message--${tone()}`} role={role()}>
          {message()}
        </p>
      )}
    </Show>
  );
}
