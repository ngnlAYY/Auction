// 后续新拍卖经济参数编辑控件。

import { t } from "@auction/web-shared/ui/i18n";
import type { JSX } from "@solidjs/web";

import { NumberFields, SelectField, SwitchField } from "..";
import { ManagedSection } from ".";

export function EconomicsFields(): JSX.Element {
  return (
    <ManagedSection
      path="operations.economics.managed"
      title={t("admin-runtime-op-section-economics")}
      note={t("admin-runtime-op-note-economics")}
    >
      <div class="admin-runtime-field-grid">
        <NumberFields
          prefix="operations.economics"
          rows={[
            ["start_price", "admin-runtime-op-start-price", "1000", "1000000000"],
            ["bid_increment_ppm", "admin-runtime-op-bid-increment-ppm", "0", "1000000"],
            [
              "soft_close_window_seconds",
              "admin-runtime-op-soft-close-window-seconds",
              "0",
              "604800",
            ],
            [
              "soft_close_extension_seconds",
              "admin-runtime-op-soft-close-extension-seconds",
              "1",
              "604800",
            ],
            ["cancel_cutoff_seconds", "admin-runtime-op-cancel-cutoff-seconds", "0", "604800"],
          ]}
        />
        <SwitchField
          path="operations.economics.proxy_enabled"
          label={t("admin-runtime-op-proxy-enabled")}
        />
        <SelectField
          path="operations.economics.proxy_default_mode"
          label={t("admin-runtime-op-proxy-default-mode")}
          options={[
            ["fast", t("admin-runtime-op-mode-fast")],
            ["slow", t("admin-runtime-op-mode-slow")],
          ]}
        />
        <NumberFields
          prefix="operations.economics"
          rows={[
            [
              "proxy_slow_interval_seconds",
              "admin-runtime-op-proxy-slow-interval-seconds",
              "1",
              "604800",
            ],
            ["proxy_max_outbid_uses", "admin-runtime-op-proxy-max-outbid-uses", "0", "1000"],
            [
              "final_phase_lead_seconds",
              "admin-runtime-op-final-phase-lead-seconds",
              "1",
              "604800",
            ],
          ]}
        />
      </div>
    </ManagedSection>
  );
}
