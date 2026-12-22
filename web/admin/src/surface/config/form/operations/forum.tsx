// 论坛同步参数编辑控件。

import { t } from "@auction/web-shared/ui/i18n";
import type { JSX } from "@solidjs/web";

import { NumberFields, SwitchField } from "..";
import { ManagedSection } from ".";

export function ForumFields(): JSX.Element {
  return (
    <ManagedSection
      path="operations.forum.managed"
      title={t("admin-runtime-op-section-forum")}
      note={t("admin-runtime-op-note-forum")}
    >
      <div class="admin-runtime-field-grid">
        <SwitchField path="operations.forum.enabled" label={t("admin-runtime-op-enabled")} />
        <NumberFields
          prefix="operations.forum"
          rows={[
            ["batch_size", "admin-runtime-op-batch-size", "1", "100"],
            ["poll_interval_seconds", "admin-runtime-op-poll-interval-seconds", "1", "86400"],
            ["jitter_seconds", "admin-runtime-op-jitter-seconds", "0", "86400"],
            ["maximum_response_bytes", "admin-runtime-op-maximum-response-bytes", "1", "8388608"],
            ["maximum_topic_pages", "admin-runtime-op-maximum-topic-pages", "1", "20"],
            [
              "minimum_request_interval_millis",
              "admin-runtime-op-minimum-request-interval-millis",
              "1",
              "60000",
            ],
            ["request_timeout_seconds", "admin-runtime-op-request-timeout-seconds", "1", "300"],
            ["item_timeout_seconds", "admin-runtime-op-item-timeout-seconds", "1", "3600"],
            ["lease_duration_seconds", "admin-runtime-op-lease-duration-seconds", "1", "86400"],
          ]}
        />
      </div>
    </ManagedSection>
  );
}
