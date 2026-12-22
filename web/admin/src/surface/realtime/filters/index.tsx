// Realtime 运维页面的事件与失败筛选表单。
// 草稿留在表单内，只有通过校验的筛选才能提交到地址栏。

import { useFocusElementByIdAfterRender } from "@auction/web-shared/platform/a11y";
import type { Cell } from "@auction/web-shared/reactive/cell";
import { createCell } from "@auction/web-shared/reactive/cell";
import { structuralEquals } from "@auction/web-shared/reactive/equality";
import { createValueMemo } from "@auction/web-shared/reactive/memo";
import { t } from "@auction/web-shared/ui/i18n";
import type { JSX } from "@solidjs/web";
import { type Accessor, createEffect, untrack } from "solid-js";

import {
  type FilterField,
  type FilterValue,
  filterFieldInputId,
  filterFieldNormalize,
  filterValueErrorValues,
  filterValueFromText,
  filterValueInputValue,
  filterValueText,
} from "../filter-field";
import { QueryFilterInput, QueryFilterSelect } from "./fields";

/** 事件筛选表单的稳定 ID。 */
const EVENT_FILTER_FORM_ID = "realtime-event-filters";
/** 失败筛选表单的稳定 ID。 */
const FAILURE_FILTER_FORM_ID = "realtime-failure-filters";

/** 申请 realtime 事件元数据查询筛选条件。 */
export function RealtimeEventFilters(props: {
  readonly applied:
    | readonly [FilterValue, FilterValue]
    | Accessor<readonly [FilterValue, FilterValue]>;
  readonly invalidApplied: boolean;
  readonly onLoad: (value: readonly [string, string]) => void;
}): JSX.Element {
  const submitted = createCell(false);
  const applied = createValueMemo((): readonly [FilterValue, FilterValue] => {
    const source = props.applied;
    // 兼容仍传访问器的调用点；两种形状都按值进入草稿的依赖。
    return typeof source === "function" ? source() : source;
  });
  const draft = useFilterDraft(applied, submitted);
  const showErrors = createValueMemo(() => props.invalidApplied || submitted());
  const focusField = useFocusElementByIdAfterRender();
  const submit = (event: SubmitEvent): void => {
    event.preventDefault();
    const current = draft();
    const fields = [
      ["event_stream", current[0]],
      ["event_kind", current[1]],
    ] as const;
    const values = validateFields(fields, submitted, focusField);
    if (values !== null) {
      props.onLoad([values[0], values[1]]);
    }
  };
  return (
    <form
      id={EVENT_FILTER_FORM_ID}
      class="ui-toolbar admin-realtime-filter"
      autocomplete="off"
      onSubmit={submit}
    >
      <FilterInput
        field="event_stream"
        name="stream"
        label={t("realtime-filter-stream")}
        value={draft()[0]}
        showErrors={showErrors()}
        onInput={(value) => draft.update((current) => [filterValueFromText(value), current[1]])}
      />
      <FilterInput
        field="event_kind"
        name="kind"
        label={t("realtime-filter-kind")}
        value={draft()[1]}
        showErrors={showErrors()}
        onInput={(value) => draft.update((current) => [current[0], filterValueFromText(value)])}
      />
      <button type="submit" class="ui-button">
        {t("realtime-filter-apply")}
      </button>
    </form>
  );
}

/** 申请 realtime failure 查询筛选条件。 */
export function RealtimeFailureFilters(props: {
  readonly applied:
    | readonly [FilterValue, FilterValue, FilterValue, FilterValue]
    | Accessor<readonly [FilterValue, FilterValue, FilterValue, FilterValue]>;
  readonly invalidApplied: boolean;
  readonly onLoad: (value: readonly [string, string, string]) => void;
}): JSX.Element {
  const submitted = createCell(false);
  const applied = createValueMemo(
    (): readonly [FilterValue, FilterValue, FilterValue, FilterValue] => {
      const source = props.applied;
      return typeof source === "function" ? source() : source;
    },
  );
  const draft = useFilterDraft(applied, submitted);
  const showErrors = createValueMemo(() => props.invalidApplied || submitted());
  const focusField = useFocusElementByIdAfterRender();
  const submit = (event: SubmitEvent): void => {
    event.preventDefault();
    const current = draft();
    const fields = [
      ["failure_stream", current[0]],
      ["failure_consumer", current[1]],
      ["failure_code", current[2]],
      ["failure_state", current[3]],
    ] as const;
    const values = validateFields(fields, submitted, focusField);
    if (values !== null) {
      props.onLoad([values[0], values[1], values[2]]);
    }
  };
  return (
    <details
      class="ui-disclosure ui-disclosure--panel admin-realtime-disclosure"
      open={props.invalidApplied}
    >
      <summary class="ui-disclosure__summary">{t("realtime-failure-filters")}</summary>
      <form
        id={FAILURE_FILTER_FORM_ID}
        class="ui-toolbar admin-realtime-filter"
        autocomplete="off"
        onSubmit={submit}
      >
        <FilterInput
          field="failure_stream"
          name="stream"
          label={t("realtime-filter-stream")}
          value={draft()[0]}
          showErrors={showErrors()}
          onInput={(value) =>
            draft.update((current) => [
              filterValueFromText(value),
              current[1],
              current[2],
              current[3],
            ])
          }
        />
        <FilterInput
          field="failure_consumer"
          name="consumer"
          label={t("realtime-filter-consumer")}
          value={draft()[1]}
          showErrors={showErrors()}
          onInput={(value) =>
            draft.update((current) => [
              current[0],
              filterValueFromText(value),
              current[2],
              current[3],
            ])
          }
        />
        <FilterInput
          field="failure_code"
          name="code"
          label={t("realtime-filter-code")}
          value={draft()[2]}
          showErrors={showErrors()}
          onInput={(value) =>
            draft.update((current) => [
              current[0],
              current[1],
              filterValueFromText(value),
              current[3],
            ])
          }
        />
        <button type="submit" class="ui-button">
          {t("realtime-filter-apply")}
        </button>
      </form>
    </details>
  );
}

/** 状态选择沿用立即应用的交互，保留非法历史值并允许从正常选项中修正。 */
export function RealtimeFailureStateFilter(props: {
  readonly value: FilterValue;
  readonly onChange: (value: string) => void;
}): JSX.Element {
  const field: FilterField = "failure_state";
  return (
    <div class="admin-realtime-status">
      <QueryFilterSelect
        id={filterFieldInputId(field)}
        name="failure_state"
        label={t("realtime-filter-state")}
        value={props.value}
        choices={[
          ["", t("realtime-filter-all"), false],
          ["pending", t("realtime-state-pending"), true],
          ["retry", t("realtime-state-retry"), true],
          ["dead_letter", t("realtime-state-dead-letter"), false],
          ["completed", t("realtime-state-completed"), false],
        ]}
        onChange={(value) => {
          const normalized = filterFieldNormalize(field, value);
          if (normalized !== null) {
            props.onChange(normalized);
          }
        }}
      />
    </div>
  );
}

function FilterInput(props: {
  readonly field: FilterField;
  readonly name: string;
  readonly label: string;
  readonly value: FilterValue;
  readonly showErrors: boolean;
  readonly onInput: (value: string) => void;
}): JSX.Element {
  const invalidDraft = createValueMemo(() => {
    if (!props.showErrors) {
      return false;
    }
    const text = filterValueText(props.value);
    return text !== null && filterFieldNormalize(props.field, text) === null;
  });
  return (
    <QueryFilterInput
      id={filterFieldInputId(props.field)}
      name={props.name}
      label={props.label}
      onInput={props.onInput}
      inputType="search"
      value={filterValueInputValue(props.value)}
      errorValues={filterValueErrorValues(props.value, invalidDraft())}
    />
  );
}

function validateFields(
  fields: readonly [readonly [FilterField, FilterValue], readonly [FilterField, FilterValue]],
  submitted: Cell<boolean>,
  focusField: (elementId: string) => void,
): readonly [string, string] | null;
function validateFields(
  fields: readonly [
    readonly [FilterField, FilterValue],
    readonly [FilterField, FilterValue],
    readonly [FilterField, FilterValue],
    readonly [FilterField, FilterValue],
  ],
  submitted: Cell<boolean>,
  focusField: (elementId: string) => void,
): readonly [string, string, string, string] | null;
function validateFields(
  fields: readonly (readonly [FilterField, FilterValue])[],
  submitted: Cell<boolean>,
  focusField: (elementId: string) => void,
): readonly string[] | null {
  const values: string[] = [];
  for (const [field, value] of fields) {
    const text = filterValueText(value);
    const normalized = text === null ? null : filterFieldNormalize(field, text);
    if (normalized === null) {
      submitted.set(true);
      focusField(filterFieldInputId(field));
      return null;
    }
    values.push(normalized);
  }
  submitted.set(false);
  return values;
}

function useFilterDraft<T>(applied: Accessor<T>, submitted: Cell<boolean>): Cell<T> {
  const draft = createCell<T>(untrack(applied));
  // 只有已应用条件改变才替换输入；同条件翻页或轮询不改变这个 memo。
  createEffect(applied, (next) => {
    if (!structuralEquals(draft.peek(), next)) {
      draft.set(next);
    }
    submitted.set(false);
  });
  return draft;
}
