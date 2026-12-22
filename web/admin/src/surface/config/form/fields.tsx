// 运行时配置的通用字段控件与分组容器。

import type { Cell } from "@auction/web-shared/reactive/cell";
import { createValueMemo } from "@auction/web-shared/reactive/memo";
import { t } from "@auction/web-shared/ui/i18n";
import type { JSX } from "@solidjs/web";
import { createContext, For, Show, useContext } from "solid-js";

import { isHot } from "../hot-fields";
import {
  type RuntimeConfigForm,
  runtimeConfigFormSetBoolean,
  runtimeConfigFormSetInput,
} from "../model";
import { fieldId } from "../validation";
import { NumberInput } from "./number";

/** 表单级按路径细分读取器：单字段输入只唤醒对应路径的控件，不广播给全部 70 个字段。 */
export interface RuntimeConfigFieldReaders {
  readInput(path: string): string;
  readSourceInput(path: string): string | null;
  readBoolean(path: string): boolean;
  hasIssue(path: string): boolean;
  /** 草稿单元格、整表禁用状态与变更回调：各字段共用，不再逐个传 props。 */
  readonly form: Cell<RuntimeConfigForm>;
  disabled(): boolean;
  onDirty(): void;
}

/** 由 `RuntimeConfigFields` 向下层字段提供按路径订阅的读取器；仅单独测试 `NumberInput` 时为 null。 */
export const RuntimeConfigFieldContext = createContext<RuntimeConfigFieldReaders | null>(null);

/** 获取表单级按路径细分读取器；未包裹 `RuntimeConfigFields` 时立即报错。 */
export function useRuntimeConfigFieldReaders(): RuntimeConfigFieldReaders {
  const readers = useContext(RuntimeConfigFieldContext);
  if (readers === null) {
    throw new Error("运行配置字段读取器上下文缺失");
  }
  return readers;
}

export function RuntimeSection(props: {
  readonly title: string;
  readonly open: boolean;
  readonly children: JSX.Element;
}): JSX.Element {
  return (
    <details class="ui-disclosure ui-disclosure--panel admin-runtime-section" open={props.open}>
      <summary class="ui-disclosure__summary">
        <span>{props.title}</span>
      </summary>
      <div class="ui-disclosure__body admin-runtime-section__body">{props.children}</div>
    </details>
  );
}

export function RuntimeGroup(props: {
  readonly title: string;
  readonly children: JSX.Element;
}): JSX.Element {
  return (
    <section class="admin-runtime-group">
      <h3>{props.title}</h3>
      {props.children}
    </section>
  );
}

export function SwitchField(props: { readonly path: string; readonly label: string }): JSX.Element {
  const readers = useRuntimeConfigFieldReaders();
  // 整份草稿会随每次输入变化；走按路径拆分的读取器，避免唤醒无关字段。
  const checked = createValueMemo(() => readers.readBoolean(props.path));
  return (
    <label class="ui-switch">
      <input
        id={fieldId(props.path)}
        name={props.path}
        data-runtime-label={props.label}
        type="checkbox"
        disabled={readers.disabled()}
        checked={checked()}
        onChange={(event) => {
          const value = event.currentTarget.checked;
          readers.form.update((current) => runtimeConfigFormSetBoolean(current, props.path, value));
          readers.onDirty();
        }}
      />
      <span class="ui-switch__track" aria-hidden="true" />
      <span>
        {props.label}
        <Show when={isHot(props.path)}>
          <span class="admin-runtime-hot-badge" title={t("admin-runtime-hot-field-title")}>
            {t("admin-runtime-hot-field-badge")}
          </span>
        </Show>
      </span>
    </label>
  );
}

export function TextField(props: { readonly path: string; readonly label: string }): JSX.Element {
  const readers = useRuntimeConfigFieldReaders();
  const value = createValueMemo(() => readers.readInput(props.path));
  return (
    <label class="ui-field admin-runtime-field">
      <span class="ui-field__label">
        {props.label}
        <Show when={isHot(props.path)}>
          <span class="admin-runtime-hot-badge" title={t("admin-runtime-hot-field-title")}>
            {t("admin-runtime-hot-field-badge")}
          </span>
        </Show>
      </span>
      <input
        class="ui-input"
        id={fieldId(props.path)}
        name={props.path}
        autocomplete="off"
        autocapitalize="none"
        spellcheck="false"
        data-runtime-label={props.label}
        type="text"
        disabled={readers.disabled()}
        value={value()}
        onInput={(event) => {
          const next = event.currentTarget.value;
          readers.form.update((current) => runtimeConfigFormSetInput(current, props.path, next));
          readers.onDirty();
        }}
      />
    </label>
  );
}

/** 数值字段；原始值的范围错误由 `NumberInput` 就地标出。 */
export function NumberField(props: {
  readonly path: string;
  readonly label: string;
  readonly minimum: string;
  readonly maximum: string;
}): JSX.Element {
  const readers = useRuntimeConfigFieldReaders();
  // 由控件报告原始值的范围错误，未编辑的候选字段仍保留原值。
  const value = createValueMemo(() => readers.readInput(props.path));
  const original = createValueMemo(() => readers.readSourceInput(props.path));
  return (
    <NumberInput
      path={props.path}
      label={props.label}
      minimum={props.minimum}
      maximum={props.maximum}
      original={original()}
      value={value()}
      disabled={readers.disabled()}
      onInput={(next) => {
        readers.form.update((current) => runtimeConfigFormSetInput(current, props.path, next));
        readers.onDirty();
      }}
    />
  );
}

/** 数值行：叶子键名、译文键、下限与上限；键名保持字面量，供未引用译文检查识别。 */
export type NumberRow = readonly [leaf: string, labelKey: string, minimum: string, maximum: string];

/** 同一区块下的一串数值字段，按给定顺序直接排列，不加包装节点。 */
export function NumberFields(props: {
  readonly prefix: string;
  readonly rows: readonly NumberRow[];
}): JSX.Element {
  return (
    <For each={props.rows} keyed={false}>
      {(row) => (
        <NumberField
          path={`${props.prefix}.${row()[0]}`}
          label={t(row()[1])}
          minimum={row()[2]}
          maximum={row()[3]}
        />
      )}
    </For>
  );
}

export function ListField(props: { readonly path: string; readonly label: string }): JSX.Element {
  const readers = useRuntimeConfigFieldReaders();
  const value = createValueMemo(() => readers.readInput(props.path));
  return (
    <label class="ui-field admin-runtime-field admin-runtime-field--list">
      <span class="ui-field__label">{props.label}</span>
      <textarea
        class="ui-input"
        id={fieldId(props.path)}
        name={props.path}
        autocomplete="off"
        autocapitalize="none"
        spellcheck="false"
        data-runtime-label={props.label}
        disabled={readers.disabled()}
        rows="3"
        value={value()}
        onInput={(event) => {
          const next = event.currentTarget.value;
          readers.form.update((current) => runtimeConfigFormSetInput(current, props.path, next));
          readers.onDirty();
        }}
      />
      <small class="ui-field__hint">{t("admin-runtime-list-hint")}</small>
    </label>
  );
}

export function SelectField(props: {
  readonly path: string;
  readonly label: string;
  readonly options: readonly (readonly [value: string, label: string])[];
}): JSX.Element {
  const readers = useRuntimeConfigFieldReaders();
  const value = createValueMemo(() => readers.readInput(props.path));
  // Solid 在插入选项后绑定 value；没有匹配项时沿用首次挂载的首项占位。
  const displayedValue = (): string => {
    const current = value();
    const options = props.options;
    return options.some(([option]) => option === current) ? current : (options[0]?.[0] ?? "");
  };
  return (
    <label class="ui-field admin-runtime-field">
      <span class="ui-field__label">{props.label}</span>
      <select
        class="ui-input ui-input--select"
        id={fieldId(props.path)}
        name={props.path}
        autocomplete="off"
        data-runtime-label={props.label}
        disabled={readers.disabled()}
        value={displayedValue()}
        onChange={(event) => {
          const next = event.currentTarget.value;
          readers.form.update((current) => runtimeConfigFormSetInput(current, props.path, next));
          readers.onDirty();
        }}
      >
        <For each={props.options} keyed={(option) => option[0]}>
          {(option) => <option value={option()[0]}>{option()[1]}</option>}
        </For>
      </select>
    </label>
  );
}
