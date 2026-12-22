// 带字段错误反馈的筛选控件，实时与审计筛选共用。

import { createValueMemo } from "@auction/web-shared/reactive/memo";
import { t } from "@auction/web-shared/ui/i18n";
import type { JSX } from "@solidjs/web";
import { For, Show } from "solid-js";

import { type FilterValue, filterValueErrorValues, filterValueText } from "../filter-field";
import { controlCodes, rustDebugString } from "./debug-escape";

/** 单行或本地时间筛选框，关联字段错误与转义后的地址原值。 */
export function QueryFilterInput(props: {
  readonly id: string;
  readonly name: string;
  readonly label: string;
  readonly inputType: string;
  readonly value: string;
  readonly errorValues: readonly string[];
  readonly onInput: (value: string) => void;
}): JSX.Element {
  const errorId = createValueMemo(() => `${props.id}-error`);
  const labelId = createValueMemo(() => `${props.id}-label`);
  const invalid = createValueMemo(() => props.errorValues.length > 0);
  return (
    <label class="ui-field" for={props.id}>
      <span id={labelId()} class="ui-field__label">
        {props.label}
      </span>
      <input
        id={props.id}
        class="ui-input"
        name={props.name}
        value={props.value}
        type={props.inputType}
        autocapitalize="none"
        spellcheck="false"
        enterkeyhint="search"
        aria-labelledby={labelId()}
        aria-invalid={invalid() ? "true" : "false"}
        aria-describedby={invalid() ? errorId() : undefined}
        onInput={(event) => props.onInput(event.currentTarget.value)}
      />
      <Show when={invalid()}>
        <FilterError
          id={errorId()}
          originals={props.errorValues}
          isLocalTime={props.inputType === "datetime-local"}
        />
      </Show>
    </label>
  );
}

/** 闭集筛选显示无效地址，并等待用户从允许的选项中选择。 */
export function QueryFilterSelect(props: {
  readonly id: string;
  readonly name: string;
  readonly label: string;
  readonly value: FilterValue;
  readonly choices: readonly QueryFilterChoice[];
  readonly onChange: (value: string) => void;
}): JSX.Element {
  const selected = createValueMemo(() => filterValueText(props.value));
  const errorValues = createValueMemo(() => filterValueErrorValues(props.value, false));
  const invalid = createValueMemo(() => errorValues().length > 0);
  const errorId = createValueMemo(() => `${props.id}-error`);
  const labelId = createValueMemo(() => `${props.id}-label`);
  return (
    <label class="ui-field" for={props.id}>
      <span id={labelId()} class="ui-field__label">
        {props.label}
      </span>
      <select
        id={props.id}
        class="ui-input ui-input--select"
        name={props.name}
        aria-labelledby={labelId()}
        aria-invalid={invalid() ? "true" : "false"}
        aria-describedby={invalid() ? errorId() : undefined}
        onChange={(event) => props.onChange(event.currentTarget.value)}
      >
        <Show when={invalid()}>
          <option
            value={INVALID_OPTION}
            disabled
            ref={(element) => {
              element.selected = true;
            }}
          >
            {t("value-empty")}
          </option>
        </Show>
        <For each={props.choices} keyed={(choice) => choice[0]}>
          {(choice) => (
            <option
              value={choice()[0]}
              selected={selected() === choice()[0]}
              disabled={choice()[2]}
            >
              {choice()[1]}
            </option>
          )}
        </For>
      </select>
      <Show when={invalid()}>
        <FilterError id={errorId()} originals={errorValues()} isLocalTime={false} />
      </Show>
    </label>
  );
}

/** 闭集筛选的选项：稳定取值、显示文案与是否禁用。 */
export type QueryFilterChoice = readonly [choice: string, label: string, disabled: boolean];

const INVALID_OPTION = "invalid";

function FilterError(props: {
  readonly id: string;
  readonly originals: readonly string[];
  readonly isLocalTime: boolean;
}): JSX.Element {
  const message = createValueMemo(() =>
    props.isLocalTime && props.originals.length === 1
      ? t("admin-audit-invalid-time")
      : t("admin-error-invalid-request"),
  );
  const originals = createValueMemo(() =>
    props.originals.map((value, index) => ({
      index,
      escaped: rustDebugString(value),
      controls: controlCodes(value),
    })),
  );
  return (
    <span id={props.id} class="ui-field__error" role="alert">
      {message()}
      <For each={originals()} keyed={(original) => original.index}>
        {(original) => (
          <span>
            {" "}
            <code>
              <For each={escapedParts(original().escaped)} keyed={false}>
                {(part, partIndex) => (
                  <>
                    <Show when={partIndex > 0}>
                      <wbr />
                    </Show>
                    {part()}
                  </>
                )}
              </For>
            </code>
            <Show when={original().controls !== ""}>
              <strong>{` (${original().controls})`}</strong>
            </Show>
          </span>
        )}
      </For>
    </span>
  );
}

function escapedParts(escaped: string): string[] {
  const parts: string[] = [];
  let run = 0;
  let start = 0;
  let index = 0;
  // 只补连续 ASCII 的折行机会，连接各段仍得到完整的转义值。
  for (const character of escaped) {
    index += character.length;
    const code = character.codePointAt(0) ?? 0;
    if (code < 0x21 || code > 0x7e) {
      run = 0;
      continue;
    }
    run += 1;
    if (run < 16) {
      continue;
    }
    run = 0;
    parts.push(escaped.slice(start, index));
    start = index;
  }
  if (start < escaped.length) {
    parts.push(escaped.slice(start));
  }
  return parts;
}
