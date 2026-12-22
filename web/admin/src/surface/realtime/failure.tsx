// Realtime failure 表格与分页组件。

import { createValueMemo } from "@auction/web-shared/reactive/memo";
import { utf8ByteLength } from "@auction/web-shared/text";
import { badgeClass } from "@auction/web-shared/ui/components/badge";
import { TableColumns } from "@auction/web-shared/ui/components/table-columns";
import { Time } from "@auction/web-shared/ui/components/time";
import { TruncatedText } from "@auction/web-shared/ui/components/truncated-text";
import { t } from "@auction/web-shared/ui/i18n";
import type { JSX } from "@solidjs/web";
import { For, Show } from "solid-js";

import type { RealtimeFailure, RealtimeFailurePage } from "../../api/realtime";
import { FilterEmptyState } from "../filter-empty";
import { requirePendingCommands } from "../pending";

interface FailureRow {
  readonly failure: RealtimeFailure;
  readonly errorDetail: string;
}

/** 展示可供操作员选择 replay 的 failure 安全投影。 */
export function RealtimeFailureTable(props: {
  readonly page: RealtimeFailurePage;
  readonly onSelect: (failure: RealtimeFailure) => void;
  /** 流、消费者、错误码或状态筛选是否生效；空页据此区分两种空态。 */
  readonly filtered: boolean;
  readonly onClearFilters: () => void;
}): JSX.Element {
  const pending = requirePendingCommands();
  // 操作负载与错误详情在渲染循环外配好，循环体根节点才能直接是带 key 的行。
  const rows = createValueMemo((): readonly FailureRow[] =>
    props.page.failures.map((failure) => ({
      failure,
      errorDetail: `${failure.code}: ${failure.safe_detail}`,
    })),
  );

  return (
    <>
      <div class={["ui-table-wrap", { "ui-table-wrap--empty": rows().length === 0 }]}>
        <table
          class="ui-table ui-card-table admin-realtime-table"
          aria-label={t("realtime-failure-title")}
        >
          <TableColumns layout="admin-realtime-failures" widths={[17, 20, 17, 9, 12, 12, 7, 6]} />
          <thead>
            <tr>
              <th scope="col">{t("realtime-failure-time")}</th>
              <th scope="col">{t("realtime-failure-error")}</th>
              <th scope="col">{t("realtime-stream")}</th>
              <th scope="col">{t("realtime-consumer")}</th>
              <th scope="col">{t("realtime-failure-event-id")}</th>
              <th scope="col">{t("realtime-failure-id")}</th>
              <th scope="col">{t("realtime-failure-state")}</th>
              <th scope="col">{t("catalog-actions")}</th>
            </tr>
          </thead>
          <tbody>
            <For each={rows()} keyed={(row) => row.failure.id}>
              {(row) => (
                // 按业务 ID 固定 key，避免刷新/重排后行内本地状态错位绑定到另一行。
                <tr class="admin-realtime__row">
                  <td data-label={t("realtime-failure-time")}>
                    <Time value={row().failure.failed_at} />
                  </td>
                  <td class="admin-realtime__error" data-label={t("realtime-failure-error")}>
                    <TruncatedText
                      display={row().failure.code}
                      size="wide"
                      value={row().errorDetail}
                    />
                  </td>
                  <td data-label={t("realtime-stream")}>
                    <TruncatedText value={row().failure.stream_key} />
                  </td>
                  <td data-label={t("realtime-consumer")}>
                    <TruncatedText value={row().failure.consumer_key} />
                  </td>
                  <td data-label={t("realtime-failure-event-id")}>
                    <TruncatedText
                      display={compactRealtimeId(row().failure.event_id)}
                      size="compact"
                      value={row().failure.event_id}
                    />
                  </td>
                  <td data-label={t("realtime-failure-id")}>
                    <TruncatedText
                      display={compactRealtimeId(row().failure.id)}
                      size="compact"
                      value={row().failure.id}
                    />
                  </td>
                  <td data-label={t("realtime-failure-state")}>
                    <span class={row().failure.resolved ? badgeClass("ok") : badgeClass("danger")}>
                      {row().failure.resolved
                        ? t("realtime-state-completed")
                        : t("realtime-state-dead-letter")}
                    </span>
                  </td>
                  <td class="ui-card-table__actions" data-label={t("catalog-actions")}>
                    <div class="admin-realtime__actions">
                      <Show when={!row().failure.resolved}>
                        <button
                          class="ui-button ui-button--sm"
                          type="button"
                          disabled={
                            pending.anyBusy() ||
                            pending.contains(`realtime-failure:${row().failure.id}`)
                          }
                          // 与 Rust 每次点击交出独立副本一致，回调修改不会回写行内 DTO。
                          onClick={() => props.onSelect({ ...row().failure })}
                        >
                          {t("realtime-replay")}
                        </button>
                      </Show>
                    </div>
                  </td>
                </tr>
              )}
            </For>
          </tbody>
        </table>
      </div>
      <Show when={props.page.failures.length === 0}>
        <FilterEmptyState
          filtered={props.filtered}
          title={t("realtime-failure-empty-none")}
          filteredTitle={t("realtime-failure-empty")}
          onClear={props.onClearFilters}
          focusId="outbox-status"
        />
      </Show>
    </>
  );
}

function compactRealtimeId(value: string): string {
  if (utf8ByteLength(value) <= 12) {
    return value;
  }
  return Array.from(value).slice(-8).join("");
}
