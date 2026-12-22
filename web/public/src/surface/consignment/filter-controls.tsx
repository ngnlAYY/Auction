// 寄售筛选控件：本人列表的下拉筛选条，以及公开目录工具栏与手机面板的单选按钮组。

import { t } from "@auction/web-shared/ui/i18n";
import type { JSX } from "@solidjs/web";
import { For, Show } from "solid-js";

import { type ConsignmentFilterQuery, MODES, STATES } from "./filter-query";

/** 挂单模式单选项；null 表示不限。 */
export const MODE_CHOICES: readonly ConsignmentFilterQuery["mode"][] = [null, ...MODES];

/** 挂单状态单选项；null 表示不限。 */
export const STATE_CHOICES: readonly ConsignmentFilterQuery["state"][] = [null, ...STATES];

/** 一组互斥按钮：`segmented` 用于工具栏分段控件，`chip` 用于面板药丸。 */
export function ToggleOptions<Value extends string | null>(props: {
  readonly options: readonly Value[];
  readonly selected: Value;
  readonly variant: "segmented" | "chip";
  readonly label: (value: Value) => string;
  readonly onSelect: (value: Value) => void;
}): JSX.Element {
  return (
    <For each={props.options} keyed={false}>
      {(option) => (
        <button
          type="button"
          class={props.variant === "chip" ? "ui-chip" : "ui-segmented__item"}
          aria-current={
            props.variant === "chip" ? undefined : props.selected === option() ? "true" : "false"
          }
          aria-pressed={props.selected === option() ? "true" : "false"}
          onClick={() => props.onSelect(option())}
        >
          {props.label(option())}
        </button>
      )}
    </For>
  );
}

/** 本人列表筛选条；有生效筛选时在末尾给出清除按钮。 */
export function AccountFilterBar(props: {
  readonly active: boolean;
  readonly onClear: () => void;
  readonly children: JSX.Element;
}): JSX.Element {
  return (
    <div class="ui-toolbar ui-toolbar--card public-consignment-account__filters">
      {props.children}
      <Show when={props.active}>
        <button
          type="button"
          class="ui-button ui-button--sm public-consignment-account__filters-clear"
          onClick={props.onClear}
        >
          {t("filter-clear")}
        </button>
      </Show>
    </div>
  );
}

/** 筛选条里的一个下拉；空值表示全部，闭集之外的取值同样按全部处理。 */
export function FilterSelect<Choice extends string>(props: {
  /** 供清除筛选后接收焦点的控件 ID。 */
  readonly id?: string;
  readonly label: string;
  readonly name: string;
  readonly value: Choice | null;
  readonly options: readonly Choice[];
  readonly optionLabel: (choice: Choice) => string;
  readonly onSelect: (choice: Choice | null) => void;
}): JSX.Element {
  return (
    <label class="ui-field">
      {props.label}
      <select
        id={props.id}
        class="ui-input ui-input--select"
        name={props.name}
        value={props.value ?? ""}
        onChange={(event) =>
          props.onSelect(
            props.options.find((choice) => choice === event.currentTarget.value) ?? null,
          )
        }
      >
        <option value="">{t("filter-all")}</option>
        <For each={props.options} keyed={(choice) => choice}>
          {(choice) => <option value={choice()}>{props.optionLabel(choice())}</option>}
        </For>
      </select>
    </label>
  );
}
