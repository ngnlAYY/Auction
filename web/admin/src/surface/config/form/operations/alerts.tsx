// 运维告警参数编辑控件。

import { WORLDS } from "@auction/contracts/dto/world";
import { t } from "@auction/web-shared/ui/i18n";
import type { JSX } from "@solidjs/web";

import { adminWorldLabel } from "../../../presentation";
import { NumberFields, SelectField, SwitchField, TextField } from "..";
import { ManagedSection } from ".";

export function AlertsFields(): JSX.Element {
  return (
    <ManagedSection
      path="operations.alerts.managed"
      title={t("admin-runtime-op-section-alerts")}
      note={t("admin-runtime-op-note-alerts")}
    >
      <div class="admin-runtime-field-grid">
        <SwitchField path="operations.alerts.enabled" label={t("admin-runtime-op-enabled")} />
        <NumberFields
          prefix="operations.alerts"
          rows={[
            ["scan_interval_seconds", "admin-runtime-op-scan-interval-seconds", "1", "86400"],
            ["jitter_seconds", "admin-runtime-op-jitter-seconds", "0", "86400"],
            ["source_timeout_seconds", "admin-runtime-op-source-timeout-seconds", "1", "30"],
            ["batch_window_seconds", "admin-runtime-op-batch-window-seconds", "1", "3600"],
            ["cooldown_seconds", "admin-runtime-op-cooldown-seconds", "1", "604800"],
            ["claim_lease_seconds", "admin-runtime-op-claim-lease-seconds", "1", "86400"],
            ["retry_delay_seconds", "admin-runtime-op-retry-delay-seconds", "1", "86400"],
            ["max_signals_per_scan", "admin-runtime-op-max-signals-per-scan", "1", "64"],
            ["max_batch_items", "admin-runtime-op-max-batch-items", "1", "64"],
            ["max_body_bytes", "admin-runtime-op-max-body-bytes", "256", "16384"],
            [
              "delivery_pending_count_threshold",
              "admin-runtime-op-delivery-pending-count-threshold",
              "1",
              "9007199254740991",
            ],
            [
              "delivery_pending_age_seconds",
              "admin-runtime-op-delivery-pending-age-seconds",
              "1",
              "2592000",
            ],
            [
              "delivery_manual_reconcile_count_threshold",
              "admin-runtime-op-delivery-manual-reconcile-count-threshold",
              "1",
              "9007199254740991",
            ],
            [
              "fulfillment_backlog_count_threshold",
              "admin-runtime-op-fulfillment-backlog-count-threshold",
              "1",
              "9007199254740991",
            ],
            [
              "fulfillment_backlog_age_seconds",
              "admin-runtime-op-fulfillment-backlog-age-seconds",
              "1",
              "2592000",
            ],
            [
              "fulfillment_collection_overdue_age_seconds",
              "admin-runtime-op-fulfillment-collection-overdue-age-seconds",
              "1",
              "2592000",
            ],
            [
              "recovery_overdue_count_threshold",
              "admin-runtime-op-recovery-overdue-count-threshold",
              "1",
              "9007199254740991",
            ],
            [
              "recovery_overdue_age_seconds",
              "admin-runtime-op-recovery-overdue-age-seconds",
              "1",
              "2592000",
            ],
          ]}
        />
        <SelectField
          path="operations.alerts.world_id"
          label={t("admin-runtime-op-world-id")}
          options={WORLDS.map((world) => [world, adminWorldLabel(world)] as const)}
        />
        <TextField path="operations.alerts.recipient" label={t("admin-runtime-op-recipient")} />
      </div>
    </ManagedSection>
  );
}
