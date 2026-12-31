// 审计筛选表单：草稿留在表单内，只有九项都有效时才提交到地址栏。

import { useFocusElementByIdAfterRender } from "@auction/web-shared/platform/a11y";
import type { Cell } from "@auction/web-shared/reactive/cell";
import { createCell } from "@auction/web-shared/reactive/cell";
import { createValueMemo } from "@auction/web-shared/reactive/memo";
import { unreachable } from "@auction/web-shared/result";
import { t } from "@auction/web-shared/ui/i18n";
import type { JSX } from "@solidjs/web";
import { type Accessor, createEffect, For, Show, untrack } from "solid-js";

import { type AdminAuditFilter, adminAuditFilterDefault } from "../../api/audit";
import {
  filterValueErrorValues,
  filterValueFromText,
  filterValueInputValue,
  filterValueText,
} from "../realtime/filter-field";
import { QueryFilterInput, QueryFilterSelect } from "../realtime/filters/fields";
import {
  AUDIT_ADVANCED_FIELDS,
  AUDIT_PRIMARY_FIELDS,
  type AuditField,
  type AuditFilterState,
  auditFieldChoices,
  auditFieldNames,
  auditFieldNormalize,
  auditFilterStateDefault,
  auditFilterStateEquals,
  auditFilterStateFromFilter,
  auditFilterStatePrepare,
  auditFilterStateWithValue,
  auditTimeInput,
} from "./filter-state";
import { auditActorTypeLabel, auditResultLabel, auditSourceLabel } from "./labels";

/** 已应用筛选变化时刷新草稿，但翻页、排序和同一筛选的重读不能抹去未提交输入。 */
export function AuditFilters(props: {
  readonly applied: AuditFilterState;
  readonly onSubmit: (filter: AdminAuditFilter) => void;
}): JSX.Element {
  const applied = createValueMemo(() => props.applied);
  const [draft, submitted] = useAuditFilterDraft(applied);
  const focusField = useFocusElementByIdAfterRender();

  const advancedActive = createValueMemo(() => {
    const { values } = draft();
    return AUDIT_ADVANCED_FIELDS.some((field) => {
      const text = filterValueText(values[field]);
      return text === null || text !== "";
    });
  });

  // 开合状态独立保存：只在需要时自动展开，清空字段不能把正在编辑的面板收起。
  const advancedOpen = createCell(untrack(advancedActive));
  createEffect(advancedActive, (active) => {
    if (active) {
      advancedOpen.set(true);
    }
  });

  return (
    <form
      class="ui-panel admin-audit-filter"
      autocomplete="off"
      onSubmit={(event) => {
        event.preventDefault();
        const next = auditFilterStatePrepare(draft.peek());
        if (next.ok) {
          submitted.set(false);
          draft.set(auditFilterStateFromFilter(next.value));
          props.onSubmit(next.value);
          return;
        }
        submitted.set(true);
        if (AUDIT_ADVANCED_FIELDS.some((field) => field === next.error)) {
          advancedOpen.set(true);
        }
        focusField(auditFieldNames(next.error)[1]);
      }}
    >
      <p class="ui-panel__note admin-audit-filter__hint">{t("admin-audit-filter-hint")}</p>
      <div class="admin-audit-filter__primary">
        <For each={AUDIT_PRIMARY_FIELDS} keyed={(field) => field}>
          {(field) => <AuditFilterControl field={field()} draft={draft} showErrors={submitted()} />}
        </For>
      </div>
      <details
        class="ui-disclosure ui-disclosure--link admin-filter-advanced"
        open={advancedOpen()}
        onToggle={(event) => advancedOpen.set(event.currentTarget.open)}
      >
        <summary class="ui-disclosure__summary">{t("admin-audit-advanced-filters")}</summary>
        <div class="admin-filter-advanced__grid">
          <For each={AUDIT_ADVANCED_FIELDS} keyed={(field) => field}>
            {(field) => (
              <AuditFilterControl field={field()} draft={draft} showErrors={submitted()} />
            )}
          </For>
        </div>
      </details>
      <div class="admin-audit-filter__actions">
        <button class="ui-button ui-button--primary" type="submit">
          {t("admin-audit-load")}
        </button>
        <button
          type="button"
          class="ui-button"
          onClick={() => {
            draft.set(auditFilterStateDefault());
            submitted.set(false);
            props.onSubmit(adminAuditFilterDefault());
          }}
        >
          {t("admin-audit-clear")}
        </button>
      </div>
    </form>
  );
}

function useAuditFilterDraft(
  applied: Accessor<AuditFilterState>,
): readonly [Cell<AuditFilterState>, Cell<boolean>] {
  const draft = createCell<AuditFilterState>(untrack(applied));
  const submitted = createCell(false);
  // 草稿只订阅已应用的筛选，排序、翻页和重读不能抹去未提交输入。
  createEffect(applied, (next) => {
    if (!auditFilterStateEquals(draft.peek(), next)) {
      draft.set(next);
    }
    submitted.set(false);
  });
  return [draft, submitted];
}

function AuditFilterControl(props: {
  readonly field: AuditField;
  readonly draft: Cell<AuditFilterState>;
  readonly showErrors: boolean;
}): JSX.Element {
  // 字段与草稿在同一次响应式读取中取值；在组件体顶层读取 props 会冻结字段。
  const value = createValueMemo(() => props.draft().values[props.field]);
  const name = createValueMemo(() => auditFieldNames(props.field)[0]);
  const id = createValueMemo(() => auditFieldNames(props.field)[1]);
  const label = createValueMemo(() => auditFieldLabel(props.field));
  const choices = createValueMemo(() => {
    const options = auditFieldChoices(props.field);
    if (options === null) {
      return null;
    }
    const values: [string, string, boolean][] = [["", t("common-all"), false]];
    for (const key of options) {
      values.push([key, auditFieldChoiceLabel(props.field, key), false]);
    }
    return values;
  });
  const inputValue = createValueMemo(() => {
    const raw = filterValueInputValue(value());
    return props.field === "from" || props.field === "to" ? auditTimeInput(raw) : raw;
  });
  const invalidDraft = createValueMemo(() => {
    const text = filterValueText(value());
    return props.showErrors && text !== null && auditFieldNormalize(props.field, text) === null;
  });
  const errorValues = createValueMemo(() => filterValueErrorValues(value(), invalidDraft()));
  const onInput = (next: string): void => {
    props.draft.set(
      auditFilterStateWithValue(props.draft.peek(), props.field, filterValueFromText(next)),
    );
  };

  return (
    <>
      <Show when={choices()}>
        {(options) => (
          <QueryFilterSelect
            id={id()}
            name={name()}
            label={label()}
            value={value()}
            choices={options()}
            onChange={onInput}
          />
        )}
      </Show>
      <Show when={choices() === null}>
        <QueryFilterInput
          id={id()}
          name={name()}
          label={label()}
          inputType={props.field === "from" || props.field === "to" ? "datetime-local" : "search"}
          value={inputValue()}
          errorValues={errorValues()}
          onInput={onInput}
        />
      </Show>
    </>
  );
}

const AUDIT_FIELD_LABELS: Record<AuditField, () => string> = {
  actor: () => t("admin-audit-actor-id"),
  entity: () => t("admin-audit-entity-identity"),
  action: () => t("admin-audit-action"),
  request_id: () => t("admin-audit-request-id"),
  actor_type: () => t("admin-audit-actor-type"),
  source: () => t("admin-audit-source"),
  result: () => t("admin-audit-result"),
  from: () => t("admin-audit-from"),
  to: () => t("admin-audit-to"),
};

function auditFieldLabel(field: AuditField): string {
  return AUDIT_FIELD_LABELS[field]();
}

function auditFieldChoiceLabel(field: AuditField, value: string): string {
  switch (field) {
    case "actor_type":
      return auditActorTypeLabel(value);
    case "source":
      return auditSourceLabel(value);
    case "result":
      return auditResultLabel(value);
    case "actor":
    case "entity":
    case "action":
    case "request_id":
    case "from":
    case "to":
      return value;
    default:
      return unreachable(field);
  }
}
