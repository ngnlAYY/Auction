// 运行时配置的分组表单控件。

import type { Cell } from "@auction/web-shared/reactive/cell";
import { createRefMemo, createValueMemo } from "@auction/web-shared/reactive/memo";
import {
  createKeyedRecordReader,
  createKeyedSetReader,
} from "@auction/web-shared/reactive/selector";
import { t } from "@auction/web-shared/ui/i18n";
import type { JSX } from "@solidjs/web";
import { useContext } from "solid-js";

import { adminWorldLabel } from "../../presentation";
import { FieldLiveRegion, useFieldAnnouncer } from "../field-announcement";
import { type RuntimeConfigForm, runtimeConfigFormSourceBoolean } from "../model";
import { FormIssuesContext } from "../validation";
import { EquipmentColorRulesField } from "./equipment-colors";
import {
  ListField,
  NumberField,
  RuntimeConfigFieldContext,
  type RuntimeConfigFieldReaders,
  RuntimeGroup,
  RuntimeSection,
  SwitchField,
  TextField,
} from "./fields";
import { ListenerSection } from "./listener";
import { MailboxesSection } from "./mailboxes";
import { FieldAnnouncerContext } from "./number";
import { OperationalConfigFields } from "./operations";

/** 运行时配置的全部分组；字段值来自草稿，禁用状态由页面统一给出。 */
export function RuntimeConfigFields(props: {
  readonly form: Cell<RuntimeConfigForm>;
  readonly disabled: boolean;
  readonly onDirty: () => void;
}): JSX.Element {
  const announcer = useFieldAnnouncer();
  const issues = useContext(FormIssuesContext);
  const inputEdits = createRefMemo(() => props.form().inputEdits);
  const inputs = createRefMemo(() => props.form().inputs);
  const booleanEdits = createRefMemo(() => props.form().booleanEdits);
  const sourceDocument = createRefMemo(() => props.form().document);
  const readInputEdit = createKeyedRecordReader(inputEdits);
  const readBooleanEdit = createKeyedRecordReader(booleanEdits);
  const issuePaths = createValueMemo(() => new Set(issues().map((issue) => issue.path)));
  const hasIssue = createKeyedSetReader(issuePaths);
  const fieldReaders: RuntimeConfigFieldReaders = {
    readInput: (path) => {
      const edited = readInputEdit(path);
      if (edited !== undefined) {
        return edited;
      }
      const baseline = inputs();
      return Object.hasOwn(baseline, path) ? (baseline[path] ?? "") : "";
    },
    readSourceInput: (path) => {
      const baseline = inputs();
      return Object.hasOwn(baseline, path) ? (baseline[path] ?? null) : null;
    },
    readBoolean: (path) => {
      const edited = readBooleanEdit(path);
      if (edited !== undefined) {
        return edited;
      }
      return runtimeConfigFormSourceBoolean(sourceDocument(), path);
    },
    hasIssue,
    get form() {
      return props.form;
    },
    disabled: () => props.disabled,
    onDirty: () => props.onDirty(),
  };

  return (
    <FieldAnnouncerContext value={announcer}>
      <RuntimeConfigFieldContext value={fieldReaders}>
        <div class="admin-runtime-fields">
          <RuntimeSection title={t("admin-runtime-section-auction")} open={false}>
            <div class="admin-runtime-field-grid">
              <SwitchField path="allow_manual_early_open" label={t("admin-runtime-manual-open")} />
              <SwitchField
                path="allow_manual_early_settlement"
                label={t("admin-runtime-manual-settlement")}
              />
              <ListField path="bot_players" label={t("admin-runtime-bot-players")} />
            </div>
          </RuntimeSection>

          <RuntimeSection title={t("admin-runtime-section-worlds")} open={false}>
            <div class="admin-runtime-world-grid">
              <RuntimeGroup title={adminWorldLabel("main")}>
                <SwitchField path="worlds.main.enabled" label={t("admin-runtime-world-enabled")} />
                <SwitchField
                  path="worlds.main.sender_allowlist_disabled"
                  label={t("admin-runtime-world-all-senders")}
                />
                <ListField
                  path="worlds.main.sender_allowlist"
                  label={t("admin-runtime-world-senders")}
                />
              </RuntimeGroup>
              <RuntimeGroup title={adminWorldLabel("isekai")}>
                <SwitchField
                  path="worlds.isekai.enabled"
                  label={t("admin-runtime-world-enabled")}
                />
                <SwitchField
                  path="worlds.isekai.sender_allowlist_disabled"
                  label={t("admin-runtime-world-all-senders")}
                />
                <ListField
                  path="worlds.isekai.sender_allowlist"
                  label={t("admin-runtime-world-senders")}
                />
              </RuntimeGroup>
            </div>
          </RuntimeSection>

          <OperationalConfigFields />

          <RuntimeSection title={t("admin-runtime-section-equipment")} open={false}>
            <RuntimeGroup title={t("admin-runtime-equipment-filter-title")}>
              <p class="admin-runtime-section-note">{t("admin-runtime-quality-gate-note")}</p>
              <div class="admin-runtime-field-grid">
                <SwitchField
                  path="equipment_filter.enabled"
                  label={t("admin-runtime-filter-enabled")}
                />
                <NumberField
                  path="equipment_filter.level.min"
                  label={t("admin-runtime-level-min")}
                  minimum="0"
                  maximum="1000"
                />
                <NumberField
                  path="equipment_filter.level.max"
                  label={t("admin-runtime-level-max")}
                  minimum="0"
                  maximum="1000"
                />
              </div>
              <div class="admin-runtime-field-grid admin-runtime-field-grid--lists">
                <ListField
                  path="equipment_filter.qualities"
                  label={t("admin-runtime-filter-qualities")}
                />
                <ListField
                  path="equipment_filter.prefixes"
                  label={t("admin-runtime-filter-prefixes")}
                />
                <ListField
                  path="equipment_filter.suffixes"
                  label={t("admin-runtime-filter-suffixes")}
                />
                <ListField
                  path="equipment_filter.categories"
                  label={t("admin-runtime-filter-categories")}
                />
                <ListField
                  path="equipment_filter.equipment_types"
                  label={t("admin-runtime-filter-types")}
                />
              </div>
            </RuntimeGroup>
            <RuntimeGroup title={t("admin-runtime-equipment-colors-title")}>
              <EquipmentColorRulesField
                form={props.form}
                disabled={props.disabled}
                onDirty={props.onDirty}
              />
            </RuntimeGroup>
            <RuntimeGroup title={t("admin-runtime-equipment-source-title")}>
              <div class="admin-runtime-field-grid">
                <SwitchField
                  path="equipment_source.allowlist_enabled"
                  label={t("admin-runtime-source-allowlist")}
                />
                <SwitchField
                  path="equipment_source.require_tradeable"
                  label={t("admin-runtime-source-tradeable")}
                />
                <NumberField
                  path="equipment_source.maximum_response_bytes"
                  label={t("admin-runtime-source-max-bytes")}
                  minimum="65536"
                  maximum="8388608"
                />
                <NumberField
                  path="equipment_source.minimum_request_interval_millis"
                  label={t("admin-runtime-source-min-interval")}
                  minimum="1"
                  maximum="60000"
                />
                <NumberField
                  path="equipment_source.request_timeout_seconds"
                  label={t("admin-runtime-source-timeout")}
                  minimum="1"
                  maximum="30"
                />
              </div>
              <div class="admin-runtime-field-grid admin-runtime-field-grid--lists">
                <ListField
                  path="equipment_source.allowed_hosts"
                  label={t("admin-runtime-source-hosts")}
                />
                <ListField
                  path="equipment_source.allowed_path_prefixes"
                  label={t("admin-runtime-source-paths")}
                />
              </div>
            </RuntimeGroup>
          </RuntimeSection>

          <MailboxesSection form={props.form} disabled={props.disabled} onDirty={props.onDirty} />

          <ListenerSection />

          <RuntimeSection title={t("admin-runtime-section-security")} open={false}>
            <p class="admin-runtime-section-warning">{t("admin-runtime-security-warning")}</p>
            <div class="admin-runtime-field-grid">
              <SwitchField
                path="security.allowed_origins_enabled"
                label={t("admin-runtime-security-origins-enabled")}
              />
              <SwitchField
                path="security.cookie_secure"
                label={t("admin-runtime-security-cookie-secure")}
              />
              <SwitchField
                path="security.trusted_unix_proxy"
                label={t("admin-runtime-security-trusted-unix")}
              />
              <NumberField
                path="security.login_rate_limit"
                label={t("admin-runtime-security-login-limit")}
                minimum="1"
                maximum="10000"
              />
              <NumberField
                path="security.mutation_rate_limit"
                label={t("admin-runtime-security-mutation-limit")}
                minimum="1"
                maximum="10000"
              />
              <NumberField
                path="security.rate_limit_window_seconds"
                label={t("admin-runtime-security-window")}
                minimum="1"
                maximum="3600"
              />
              <NumberField
                path="security.request_timeout_seconds"
                label={t("admin-runtime-security-timeout")}
                minimum="1"
                maximum="120"
              />
            </div>
            <div class="admin-runtime-field-grid admin-runtime-field-grid--lists">
              <ListField
                path="security.allowed_origins"
                label={t("admin-runtime-security-origins")}
              />
              <ListField
                path="security.trusted_proxy_cidrs"
                label={t("admin-runtime-security-proxy-cidrs")}
              />
            </div>
            <RuntimeGroup title={t("admin-runtime-session-title")}>
              <div class="admin-runtime-field-grid">
                <NumberField
                  path="session.idle_ttl_seconds"
                  label={t("admin-runtime-session-idle")}
                  minimum="60"
                  maximum="86400"
                />
                <NumberField
                  path="session.absolute_ttl_seconds"
                  label={t("admin-runtime-session-absolute")}
                  minimum="60"
                  maximum="2592000"
                />
                <NumberField
                  path="session.max_public_sessions"
                  label={t("admin-runtime-session-maximum")}
                  minimum="1"
                  maximum="100"
                />
              </div>
            </RuntimeGroup>
          </RuntimeSection>

          <RuntimeSection title={t("admin-runtime-section-observability")} open={false}>
            <div class="admin-runtime-field-grid">
              <SwitchField path="metrics.enabled" label={t("admin-runtime-metrics-enabled")} />
              <SwitchField path="tracing.enabled" label={t("admin-runtime-tracing-enabled")} />
              <TextField path="tracing.endpoint" label={t("admin-runtime-tracing-endpoint")} />
              <NumberField
                path="tracing.batch_timeout_seconds"
                label={t("admin-runtime-tracing-batch-timeout")}
                minimum="1"
                maximum="30"
              />
              <NumberField
                path="tracing.export_timeout_seconds"
                label={t("admin-runtime-tracing-export-timeout")}
                minimum="1"
                maximum="30"
              />
              <NumberField
                path="tracing.max_export_batch_size"
                label={t("admin-runtime-tracing-batch-size")}
                minimum="1"
                maximum="512"
              />
              <NumberField
                path="tracing.queue_capacity"
                label={t("admin-runtime-tracing-queue")}
                minimum="1"
                maximum="4096"
              />
              <NumberField
                path="tracing.sample_ratio_ppm"
                label={t("admin-runtime-tracing-sample")}
                minimum="0"
                maximum="1000000"
              />
              <NumberField
                path="tracing.shutdown_timeout_seconds"
                label={t("admin-runtime-tracing-shutdown")}
                minimum="1"
                maximum="30"
              />
            </div>
          </RuntimeSection>

          <RuntimeSection title={t("admin-runtime-section-worker")} open={false}>
            <div class="admin-runtime-field-grid">
              <TextField
                path="worker_control.socket_path"
                label={t("admin-runtime-worker-socket")}
              />
            </div>
          </RuntimeSection>
        </div>
      </RuntimeConfigFieldContext>
      <FieldLiveRegion announcer={announcer} />
    </FieldAnnouncerContext>
  );
}

export {
  ListField,
  NumberField,
  RuntimeConfigFieldContext,
  RuntimeGroup,
  RuntimeSection,
  SelectField,
  SwitchField,
  TextField,
} from "./fields";
