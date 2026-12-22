// Worker 各循环参数编辑控件。

import { t } from "@auction/web-shared/ui/i18n";
import type { JSX } from "@solidjs/web";

import { NumberFields, RuntimeGroup } from "..";
import { ManagedSection } from ".";

/** Worker 生命周期、投递、履约与恢复循环参数。 */
export function WorkerFields(): JSX.Element {
  return (
    <ManagedSection
      path="operations.worker.managed"
      title={t("admin-runtime-op-section-worker")}
      note={t("admin-runtime-op-note-worker")}
    >
      <RuntimeGroup title={t("admin-runtime-op-section-lifecycle")}>
        <div class="admin-runtime-field-grid">
          <NumberFields
            prefix="operations.worker"
            rows={[
              ["concurrency", "admin-runtime-op-concurrency", "1", "1000"],
              ["poll_interval_seconds", "admin-runtime-op-poll-interval-seconds", "1", "86400"],
              ["batch_limit", "admin-runtime-op-batch-limit", "1", "1000"],
              ["jitter_seconds", "admin-runtime-op-jitter-seconds", "0", "86400"],
              ["item_timeout_seconds", "admin-runtime-op-item-timeout-seconds", "1", "86400"],
              [
                "recovery_retry_delay_seconds",
                "admin-runtime-op-recovery-retry-delay-seconds",
                "1",
                "86400",
              ],
            ]}
          />
        </div>
      </RuntimeGroup>
      <RuntimeGroup title={t("admin-runtime-op-section-delivery")}>
        <div class="admin-runtime-field-grid">
          <NumberFields
            prefix="operations.worker.delivery"
            rows={[
              ["batch_limit", "admin-runtime-op-batch-limit", "1", "1000"],
              ["poll_interval_seconds", "admin-runtime-op-poll-interval-seconds", "1", "86400"],
              ["jitter_seconds", "admin-runtime-op-jitter-seconds", "0", "86400"],
              ["lease_duration_seconds", "admin-runtime-op-lease-duration-seconds", "1", "86400"],
              ["renew_interval_seconds", "admin-runtime-op-renew-interval-seconds", "1", "86400"],
              ["sending_grace_seconds", "admin-runtime-op-sending-grace-seconds", "1", "86400"],
              ["request_timeout_seconds", "admin-runtime-op-request-timeout-seconds", "1", "86400"],
              ["finalize_timeout_seconds", "admin-runtime-op-finalize-timeout-seconds", "1", "300"],
            ]}
          />
        </div>
      </RuntimeGroup>
      <RuntimeGroup title={t("admin-runtime-op-section-fulfillment")}>
        <div class="admin-runtime-field-grid">
          <NumberFields
            prefix="operations.worker.fulfillment"
            rows={[
              ["batch_limit", "admin-runtime-op-batch-limit", "1", "1000"],
              ["concurrency", "admin-runtime-op-concurrency", "1", "1000"],
              ["poll_interval_seconds", "admin-runtime-op-poll-interval-seconds", "1", "86400"],
              ["jitter_seconds", "admin-runtime-op-jitter-seconds", "0", "86400"],
              ["lease_duration_seconds", "admin-runtime-op-lease-duration-seconds", "1", "86400"],
              ["item_timeout_seconds", "admin-runtime-op-item-timeout-seconds", "1", "86400"],
              ["retry_delay_seconds", "admin-runtime-op-retry-delay-seconds", "1", "86400"],
            ]}
          />
        </div>
      </RuntimeGroup>
      <RuntimeGroup title={t("admin-runtime-op-section-recovery")}>
        <div class="admin-runtime-field-grid">
          <NumberFields
            prefix="operations.worker.recovery"
            rows={[
              ["batch_limit", "admin-runtime-op-batch-limit", "1", "1000"],
              ["concurrency", "admin-runtime-op-concurrency", "1", "1000"],
              ["poll_interval_seconds", "admin-runtime-op-poll-interval-seconds", "1", "86400"],
              ["jitter_seconds", "admin-runtime-op-jitter-seconds", "0", "86400"],
              ["lease_duration_seconds", "admin-runtime-op-lease-duration-seconds", "1", "86400"],
              ["item_timeout_seconds", "admin-runtime-op-item-timeout-seconds", "1", "86400"],
              [
                "low_balance_threshold",
                "admin-runtime-op-low-balance-threshold",
                "0",
                "9007199254740991",
              ],
              [
                "health_refresh_interval_seconds",
                "admin-runtime-op-health-refresh-interval-seconds",
                "1",
                "86400",
              ],
              [
                "evidence_stale_after_seconds",
                "admin-runtime-op-evidence-stale-after-seconds",
                "1",
                "86400",
              ],
            ]}
          />
        </div>
      </RuntimeGroup>
    </ManagedSection>
  );
}
