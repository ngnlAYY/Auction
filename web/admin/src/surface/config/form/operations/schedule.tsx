// 自动周排期与赛季早鸟期参数编辑控件。

import { createValueMemo } from "@auction/web-shared/reactive/memo";
import { t } from "@auction/web-shared/ui/i18n";
import type { JSX } from "@solidjs/web";
import { Show, useContext } from "solid-js";

import { runtimeConfigFormEditedInput, runtimeConfigFormSetInput } from "../../model";
import { FormIssuesContext, fieldId, timeIssue, timeIssueMessage } from "../../validation";
import {
  ListField,
  NumberField,
  NumberFields,
  RuntimeGroup,
  SelectField,
  SwitchField,
  TextField,
} from "..";
import { useRuntimeConfigFieldReaders } from "../fields";
import { ManagedSection } from ".";

/** 自动周排期分组及其赛季早鸟期参数。 */
export function ScheduleFields(): JSX.Element {
  return (
    <ManagedSection
      path="operations.schedule.managed"
      title={t("admin-runtime-op-section-schedule")}
      note={t("admin-runtime-op-note-schedule")}
    >
      <div class="admin-runtime-field-grid">
        <SwitchField path="operations.schedule.enabled" label={t("admin-runtime-op-enabled")} />
        <TextField path="operations.schedule.timezone" label={t("admin-runtime-op-timezone")} />
        <SelectField
          path="operations.schedule.preview_day"
          label={t("admin-runtime-op-preview-day")}
          options={weekdayOptions()}
        />
        <TimeField
          path="operations.schedule.preview_time"
          label={t("admin-runtime-op-preview-time")}
        />
        <SelectField
          path="operations.schedule.open_day"
          label={t("admin-runtime-op-open-day")}
          options={weekdayOptions()}
        />
        <TimeField path="operations.schedule.open_time" label={t("admin-runtime-op-open-time")} />
        <SelectField
          path="operations.schedule.nominal_end_day"
          label={t("admin-runtime-op-nominal-end-day")}
          options={weekdayOptions()}
        />
        <TimeField
          path="operations.schedule.nominal_end_time"
          label={t("admin-runtime-op-nominal-end-time")}
        />
        <ListField path="operations.schedule.worlds" label={t("admin-runtime-op-worlds")} />
      </div>
      <EarlyBirdFields />
    </ManagedSection>
  );
}

/** 赛季早鸟期：赛季前场次与窗口内场次替代重叠的常规周场、使用单独品质并在赛季前暂停收件。 */
function EarlyBirdFields(): JSX.Element {
  return (
    <RuntimeGroup title={t("admin-runtime-op-early-bird")}>
      <p class="admin-runtime-section-note">{t("admin-runtime-op-early-bird-note")}</p>
      <div class="admin-runtime-field-grid">
        <SwitchField
          path="operations.schedule.early_bird.enabled"
          label={t("admin-runtime-op-enabled")}
        />
        <TextField
          path="operations.schedule.early_bird.timezone"
          label={t("admin-runtime-op-timezone")}
        />
        <ListField
          path="operations.schedule.early_bird.worlds"
          label={t("admin-runtime-op-worlds")}
        />
        <ListField
          path="operations.schedule.early_bird.season_starts"
          label={t("admin-runtime-op-early-bird-season-starts")}
        />
        <TimeField
          path="operations.schedule.early_bird.season_start_time"
          label={t("admin-runtime-op-early-bird-season-start-time")}
        />
        <NumberField
          path="operations.schedule.early_bird.window_days"
          label={t("admin-runtime-op-early-bird-window-days")}
          minimum="1"
          maximum="31"
        />
        <ListField
          path="operations.schedule.early_bird.session_days"
          label={t("admin-runtime-op-early-bird-session-days")}
        />
        <TimeField
          path="operations.schedule.early_bird.open_time"
          label={t("admin-runtime-op-open-time")}
        />
        <NumberFields
          prefix="operations.schedule.early_bird"
          rows={[
            ["preview_lead_minutes", "admin-runtime-op-early-bird-preview-lead", "120", "10080"],
            ["live_minutes", "admin-runtime-op-early-bird-live-minutes", "1", "10080"],
          ]}
        />
        <SwitchField
          path="operations.schedule.early_bird.pre_season_session"
          label={t("admin-runtime-op-early-bird-pre-season")}
        />
        <NumberField
          path="operations.schedule.early_bird.pre_season_days_before"
          label={t("admin-runtime-op-early-bird-pre-season-days")}
          minimum="1"
          maximum="31"
        />
        <ListField
          path="operations.schedule.early_bird.qualities"
          label={t("admin-runtime-op-early-bird-qualities")}
        />
        <SwitchField
          path="operations.schedule.early_bird.pause_intake_before_season"
          label={t("admin-runtime-op-early-bird-pause-intake")}
        />
      </div>
    </RuntimeGroup>
  );
}

function weekdayOptions(): readonly (readonly [value: string, label: string])[] {
  return [
    ["Monday", t("common-day-monday")],
    ["Tuesday", t("common-day-tuesday")],
    ["Wednesday", t("common-day-wednesday")],
    ["Thursday", t("common-day-thursday")],
    ["Friday", t("common-day-friday")],
    ["Saturday", t("common-day-saturday")],
    ["Sunday", t("common-day-sunday")],
  ];
}

function TimeField(props: { readonly path: string; readonly label: string }): JSX.Element {
  const readers = useRuntimeConfigFieldReaders();
  const value = createValueMemo(() => readers.readInput(props.path));
  const issues = useContext(FormIssuesContext);
  const error = createValueMemo(() => {
    if (runtimeConfigFormEditedInput(readers.form(), props.path) === null) {
      return null;
    }
    const issue = timeIssue(value());
    if (issue === null || !issues().some((entry) => entry.path === props.path)) {
      return null;
    }
    return timeIssueMessage(issue);
  });
  const displayed = createValueMemo(() => paddedClock(value()));
  const errorId = `${fieldId(props.path)}-error`;
  return (
    <label class="ui-field admin-runtime-field">
      <span class="ui-field__label">{props.label}</span>
      <input
        class="ui-input"
        id={fieldId(props.path)}
        type="time"
        step="60"
        disabled={readers.disabled()}
        value={displayed()}
        name={props.path}
        autocomplete="off"
        data-runtime-time={props.path}
        data-runtime-label={props.label}
        aria-invalid={error() === null ? "false" : "true"}
        aria-describedby={error() === null ? undefined : errorId}
        onInput={(event) => {
          const next = event.currentTarget.value;
          readers.form.update((current) => runtimeConfigFormSetInput(current, props.path, next));
          readers.onDirty();
        }}
      />
      <Show when={error()}>
        {(text) => (
          <small id={errorId} class="ui-field__error">
            {text()}
          </small>
        )}
      </Show>
    </label>
  );
}

/**
 * 服务端接受 `9:05` 一类未补零的钟点，而 `type="time"` 控件会把它清成空白。
 * 只补零用于展示，草稿与提交值保持原文。
 */
function paddedClock(value: string): string {
  const match = /^([0-9]{1,2}):([0-9]{1,2})$/u.exec(value);
  if (match === null) {
    return value;
  }
  const [, hour = "", minute = ""] = match;
  return `${hour.padStart(2, "0")}:${minute.padStart(2, "0")}`;
}
