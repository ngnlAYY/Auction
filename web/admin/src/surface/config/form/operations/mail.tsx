// MoogleMail 调度与处理预算编辑器；保存候选不会触发邮件轮询。

import { t } from "@auction/web-shared/ui/i18n";
import type { JSX } from "@solidjs/web";

import { NumberFields, RuntimeGroup, SwitchField, TextField } from "..";
import { ManagedSection } from ".";

export function MailFields(): JSX.Element {
  return (
    <ManagedSection
      path="operations.mail.managed"
      title={t("admin-runtime-op-section-mail")}
      note={t("admin-runtime-op-note-mail")}
    >
      <RuntimeGroup title={t("admin-runtime-op-mail-intervals")}>
        <p class="admin-runtime-section-note">{t("admin-runtime-op-mail-intervals-note")}</p>
        <div class="admin-runtime-field-grid">
          <NumberFields
            prefix="operations.mail.send_intervals"
            rows={[
              ["outbid_seconds", "admin-runtime-op-mail-interval-outbid", "0", "86400"],
              ["account_seconds", "admin-runtime-op-mail-interval-account", "0", "86400"],
              ["intake_seconds", "admin-runtime-op-mail-interval-intake", "0", "86400"],
              ["settlement_seconds", "admin-runtime-op-mail-interval-settlement", "0", "86400"],
              ["equipment_seconds", "admin-runtime-op-mail-interval-equipment", "0", "86400"],
              ["operations_seconds", "admin-runtime-op-mail-interval-operations", "0", "86400"],
              ["manual_seconds", "admin-runtime-op-mail-interval-manual", "0", "86400"],
            ]}
          />
        </div>
      </RuntimeGroup>
      <RuntimeGroup title={t("admin-runtime-op-mail-scheduling")}>
        <div class="admin-runtime-field-grid">
          <TextField path="operations.mail.schedule" label={t("admin-runtime-op-mail-schedule")} />
          <NumberFields
            prefix="operations.mail"
            rows={[
              ["jitter_seconds", "admin-runtime-op-jitter-seconds", "0", "86400"],
              ["lease_duration_seconds", "admin-runtime-op-lease-duration-seconds", "1", "86400"],
              ["renew_interval_seconds", "admin-runtime-op-renew-interval-seconds", "1", "86399"],
            ]}
          />
        </div>
      </RuntimeGroup>
      <RuntimeGroup title={t("admin-runtime-op-mail-fetch")}>
        <div class="admin-runtime-field-grid">
          <NumberFields
            prefix="operations.mail"
            rows={[
              ["batch_size", "admin-runtime-op-mail-batch-size", "1", "1000"],
              ["maximum_pages", "admin-runtime-op-maximum-pages", "1", "100"],
              ["maximum_response_bytes", "admin-runtime-op-maximum-response-bytes", "1", "8388608"],
              [
                "minimum_request_interval_millis",
                "admin-runtime-op-minimum-request-interval-millis",
                "1",
                "60000",
              ],
              ["request_timeout_seconds", "admin-runtime-op-request-timeout-seconds", "1", "300"],
              ["fetch_attempts", "admin-runtime-op-fetch-attempts", "1", "10"],
              ["fetch_timeout_seconds", "admin-runtime-op-fetch-timeout-seconds", "1", "300"],
            ]}
          />
        </div>
      </RuntimeGroup>
      <RuntimeGroup title={t("admin-runtime-op-mail-processing")}>
        <div class="admin-runtime-field-grid">
          <NumberFields
            prefix="operations.mail"
            rows={[
              ["process_attempts", "admin-runtime-op-process-attempts", "1", "10"],
              ["item_timeout_seconds", "admin-runtime-op-item-timeout-seconds", "1", "300"],
              [
                "batch_timeout_seconds",
                "admin-runtime-op-mail-batch-timeout-seconds",
                "1",
                "86400",
              ],
              ["retry_base_seconds", "admin-runtime-op-retry-base-seconds", "1", "300"],
              ["retry_maximum_seconds", "admin-runtime-op-retry-maximum-seconds", "1", "300"],
            ]}
          />
        </div>
      </RuntimeGroup>
      <RuntimeGroup title={t("admin-runtime-op-mail-send-classes")}>
        <p class="admin-runtime-section-note">{t("admin-runtime-op-mail-send-classes-note")}</p>
        <div class="admin-runtime-field-grid">
          <SwitchField
            path="operations.mail.send_classes.account_reply"
            label={t("admin-runtime-op-mail-class-account-reply")}
          />
          <SwitchField
            path="operations.mail.send_classes.intake_reply"
            label={t("admin-runtime-op-mail-class-intake-reply")}
          />
          <SwitchField
            path="operations.mail.send_classes.settlement_notice"
            label={t("admin-runtime-op-mail-class-settlement-notice")}
          />
          <SwitchField
            path="operations.mail.send_classes.outbid_reminder"
            label={t("admin-runtime-op-mail-class-outbid-reminder")}
          />
          <SwitchField
            path="operations.mail.send_classes.player_summary"
            label={t("admin-runtime-op-mail-class-player-summary")}
          />
          <SwitchField
            path="operations.mail.send_classes.operations_alert"
            label={t("admin-runtime-op-mail-class-operations-alert")}
          />
        </div>
      </RuntimeGroup>
      <RuntimeGroup title={t("admin-runtime-op-mail-replies")}>
        <div class="admin-runtime-field-grid">
          <SwitchField
            path="operations.mail.rekey_enabled"
            label={t("admin-runtime-op-mail-rekey-enabled")}
          />
          <NumberFields
            prefix="operations.mail"
            rows={[
              [
                "account_reply_window_seconds",
                "admin-runtime-op-mail-account-reply-window-seconds",
                "60",
                "604800",
              ],
              [
                "explanation_mail_window_seconds",
                "admin-runtime-op-mail-explanation-window-seconds",
                "60",
                "604800",
              ],
              ["explanation_mail_limit", "admin-runtime-op-mail-explanation-limit", "0", "100"],
            ]}
          />
        </div>
      </RuntimeGroup>
    </ManagedSection>
  );
}
