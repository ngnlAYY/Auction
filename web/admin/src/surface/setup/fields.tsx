// 首次部署的字段控件和可定位错误摘要；标签、帮助与错误全部使用当前语言。

import type { Cell } from "@auction/web-shared/reactive/cell";
import { createCell } from "@auction/web-shared/reactive/cell";
import { createValueMemo } from "@auction/web-shared/reactive/memo";
import { t, useLocaleSession } from "@auction/web-shared/ui/i18n";
import type { JSX } from "@solidjs/web";
import { createEffect, For, Show } from "solid-js";

import { FieldError, useFocusField } from "../validation";
import {
  SETUP_FIELD_ADVANCED,
  SETUP_FIELD_WEEKDAYS,
  type SetupDraft,
  type SetupField,
  setupDraftGenerateAdminSecret,
  setupDraftSet,
  setupDraftValue,
  setupFieldAutocomplete,
  setupFieldId,
  setupFieldInputType,
  setupFieldIsScheduleTime,
  setupFieldIsWeekday,
  setupFieldMaximumBytes,
  setupFieldNumberBounds,
  setupFieldRelated,
} from "./draft";
import { issue, type SetupIssue } from "./validation";

const issueReaders = new WeakMap<
  Cell<readonly SetupIssue[]>,
  (field: SetupField) => string | undefined
>();

/** 把 O(1) 按字段错因读取器登记到对应的 `issues` 信号上，避免在 30+ 表单控件 JSX 中重复传参。 */
export function registerSetupIssueReader(
  issues: Cell<readonly SetupIssue[]>,
  reader: (field: SetupField) => string | undefined,
): void {
  issueReaders.set(issues, reader);
}

/** 单个 Setup 字段控件；仅在 DOM 值变化时写回，避免打断数字输入尚未提交的编辑。 */
export function SetupInput(props: {
  readonly field: SetupField;
  readonly draft: Cell<SetupDraft>;
  readonly issues: Cell<readonly SetupIssue[]>;
  readonly busy: boolean;
}): JSX.Element {
  const locale = useLocaleSession();
  // `current()` 返回生效语言码，但也会收到在途目标与加载错误的变化通知。
  const effectiveLocale = createValueMemo(() => locale.current());
  const id = createValueMemo(() => setupFieldId(props.field));
  const helpId = createValueMemo(() => `${id()}-help`);
  const errorId = createValueMemo(() => `${id()}-error`);
  const revealSecret = createCell(false);
  const actorEdited = createCell(false);
  const actorBlurIssue = createCell<string | null>(null);
  let inputElement: HTMLInputElement | null = null;
  let selectElement: HTMLSelectElement | null = null;
  const draftValue = createValueMemo(() => setupDraftValue(props.draft(), props.field));
  const readIssue = issueReaders.get(props.issues);
  const submittedIssue = createValueMemo(() =>
    readIssue !== undefined
      ? (readIssue(props.field) ?? null)
      : (props.issues().find((item) => item.field === props.field)?.key ?? null),
  );
  const error = createValueMemo(() => {
    const key = submittedIssue() ?? actorBlurIssue();
    return key === null ? null : t(key);
  });
  const invalid = createValueMemo(() => error() !== null);
  const description = createValueMemo(() => (invalid() ? `${helpId()} ${errorId()}` : helpId()));
  const bounds = createValueMemo(() => setupFieldNumberBounds(props.field));
  const minimum = createValueMemo(() => {
    const value = bounds();
    return value === null ? null : String(value[0]);
  });
  const maximum = createValueMemo(() => {
    const value = bounds();
    return value === null ? null : String(value[1]);
  });
  const step = createValueMemo(() => {
    if (setupFieldIsScheduleTime(props.field)) {
      return "60";
    }
    const value = bounds();
    return value === null ? null : String(value[2]);
  });
  const maxlength = createValueMemo(() => {
    const value = setupFieldMaximumBytes(props.field);
    return value === null ? null : String(value);
  });
  const help = () => (
    <p id={helpId()} class="ui-field__hint">
      {t(`${id()}-help`)}
    </p>
  );
  const syncValue = (element: HTMLInputElement | HTMLSelectElement | null, next: string) => {
    if (element !== null && element.value !== next) {
      element.value = next;
    }
  };
  const syncDraftValue = () => {
    const next = setupDraftValue(props.draft.peek(), props.field);
    syncValue(inputElement, next);
    syncValue(selectElement, next);
  };
  createEffect(
    () => {
      // 只订阅本字段自身的草稿与错误值，避免编辑单字段时触发全部 30+ 控件重同步 DOM。
      draftValue();
      submittedIssue();
      revealSecret();
      actorBlurIssue();
      // 译文生效后重渲染标签与帮助文本，按 Rust 行为重新比较 DOM 与草稿。
      effectiveLocale();
      return props.busy;
    },
    () => {
      syncDraftValue();
    },
  );
  const attachInput = (element: HTMLInputElement) => {
    inputElement = element;
    syncValue(element, setupDraftValue(props.draft.peek(), props.field));
  };
  const attachSelect = (element: HTMLSelectElement) => {
    selectElement = element;
    syncValue(element, setupDraftValue(props.draft.peek(), props.field));
  };
  const clearFieldIssue = () => {
    if (props.issues.peek().length > 0) {
      props.issues.update((currentIssues) =>
        currentIssues.filter((item) => !setupFieldRelated(props.field, item.field)),
      );
    }
  };

  return (
    <div class="ui-field admin-setup__field">
      <label class="ui-field__label" for={id()}>
        {t(id())}
      </label>
      <Show
        when={setupFieldIsWeekday(props.field)}
        fallback={
          <input
            id={id()}
            class="ui-input"
            name={id()}
            type={
              props.field === "admin_secret" && revealSecret()
                ? "text"
                : setupFieldInputType(props.field)
            }
            inputmode={
              bounds() !== null
                ? "numeric"
                : setupFieldInputType(props.field) === "url"
                  ? "url"
                  : "text"
            }
            autocomplete={setupFieldAutocomplete(props.field)}
            autocapitalize="none"
            autocorrect="off"
            spellcheck="false"
            required={true}
            disabled={props.busy}
            min={minimum() ?? undefined}
            max={maximum() ?? undefined}
            step={step() ?? undefined}
            maxlength={maxlength() ?? undefined}
            aria-invalid={invalid() ? "true" : "false"}
            aria-describedby={description()}
            ref={attachInput}
            onInput={(event) => {
              if (props.busy) {
                return;
              }
              const value = event.currentTarget.value;
              const field = props.field;
              const current = props.draft.peek();
              if (
                field === "admin_actor" &&
                !actorEdited.peek() &&
                setupDraftValue(current, field) !== value
              ) {
                actorEdited.set(true);
              }
              const next = setupDraftSet(current, field, value);
              props.draft.set(next);
              // 输入被浏览器规范化成旧值时，也要把控件显示纠正回草稿。
              syncValue(event.currentTarget, setupDraftValue(next, field));
              clearFieldIssue();
              if (field === "admin_actor") {
                if (issue(next, field) !== null) {
                  return;
                }
                if (actorBlurIssue.peek() !== null) {
                  actorBlurIssue.set(null);
                }
              }
            }}
            onBlur={() => {
              if (!props.busy && props.field === "admin_actor" && actorEdited()) {
                actorBlurIssue.set(issue(props.draft.peek(), props.field));
              }
            }}
          />
        }
      >
        <select
          id={id()}
          class="ui-input ui-input--select"
          name={id()}
          autocomplete="off"
          required={true}
          disabled={props.busy}
          aria-invalid={invalid() ? "true" : "false"}
          aria-describedby={description()}
          ref={attachSelect}
          onInput={(event) => {
            if (props.busy) {
              return;
            }
            const next = setupDraftSet(props.draft.peek(), props.field, event.currentTarget.value);
            props.draft.set(next);
            syncValue(event.currentTarget, setupDraftValue(next, props.field));
            clearFieldIssue();
          }}
        >
          <For each={SETUP_FIELD_WEEKDAYS} keyed={false}>
            {(weekday) => <option value={weekday()[0]}>{t(weekday()[1])}</option>}
          </For>
        </select>
      </Show>
      <Show when={props.field === "admin_secret"}>
        <div class="admin-setup__actions">
          <button
            type="button"
            class="ui-button"
            disabled={props.busy}
            onClick={() => {
              if (props.busy) {
                return;
              }
              props.draft.update(setupDraftGenerateAdminSecret);
              clearFieldIssue();
              revealSecret.set(true);
            }}
          >
            {t("setup-admin-secret-generate")}
          </button>
          <button
            type="button"
            class="ui-button"
            disabled={props.busy}
            aria-controls={id()}
            aria-pressed={revealSecret() ? "true" : "false"}
            onClick={() => {
              if (!props.busy) {
                revealSecret.update((revealed) => !revealed);
              }
            }}
          >
            {revealSecret() ? t("setup-admin-secret-hide") : t("setup-admin-secret-show")}
          </button>
        </div>
      </Show>
      <Show
        when={props.field === "admin_actor"}
        fallback={
          <>
            {help()}
            <FieldError id={errorId()} message={error()} />
          </>
        }
      >
        <div>
          {help()}
          <div aria-live={submittedIssue() !== null ? "off" : "polite"}>
            <Show when={error() !== null}>
              <p id={errorId()} class="ui-field__error">
                {error()}
              </p>
            </Show>
          </div>
        </div>
      </Show>
    </div>
  );
}

/** 可定位的错误摘要；点击进阶字段条目会展开进阶区域，所有条目都会聚焦对应控件。 */
export function SetupErrors(props: {
  readonly issues: Cell<readonly SetupIssue[]>;
  readonly advancedOpen: Cell<boolean>;
}): JSX.Element {
  const focusField = useFocusField();
  return (
    <Show when={props.issues().length > 0}>
      <section
        class="ui-notice ui-notice--danger admin-setup__errors"
        role="alert"
        aria-labelledby="setup-errors-title"
      >
        <h2 id="setup-errors-title">{t("setup-errors-title")}</h2>
        <ul>
          <For each={props.issues()} keyed={(issue) => setupFieldId(issue.field)}>
            {(issue) => (
              <li>
                <a
                  href={`#${setupFieldId(issue().field)}`}
                  onClick={(event) => {
                    event.preventDefault();
                    const field = issue().field;
                    if (SETUP_FIELD_ADVANCED.includes(field)) {
                      props.advancedOpen.set(true);
                    }
                    focusField(setupFieldId(field));
                  }}
                >
                  {t(setupFieldId(issue().field))}
                </a>
              </li>
            )}
          </For>
        </ul>
      </section>
    </Show>
  );
}
