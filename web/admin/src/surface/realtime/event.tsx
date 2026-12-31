// Realtime 事件元数据表格与分页组件。

import { TableColumns } from "@auction/web-shared/ui/components/table-columns";
import { Time } from "@auction/web-shared/ui/components/time";
import { TruncatedText } from "@auction/web-shared/ui/components/truncated-text";
import { t } from "@auction/web-shared/ui/i18n";
import type { JSX } from "@solidjs/web";
import { For, Show } from "solid-js";

import type { RealtimeEventPage } from "../../api/realtime";
import { FilterEmptyState } from "../filter-empty";

/** 展示不含 payload 与内部来源字段的最近事件元数据。 */
export function RealtimeEventTable(props: {
  readonly page: RealtimeEventPage;
  /** 流或种类筛选是否生效；空页据此区分“没有事件”与“筛选后无结果”。 */
  readonly filtered: boolean;
  readonly onClearFilters: () => void;
}): JSX.Element {
  return (
    <>
      <div class="ui-table-wrap">
        <table
          class="ui-table ui-card-table admin-realtime-table admin-realtime-event-table"
          aria-label={t("realtime-event-title")}
        >
          <TableColumns layout="admin-realtime-events" widths={[17, 21, 25, 10, 7, 20]} />
          <thead>
            <tr>
              <th scope="col">{t("realtime-event-created-at")}</th>
              <th scope="col">{t("realtime-event-kind")}</th>
              <th scope="col">{t("realtime-stream")}</th>
              <th scope="col">{t("realtime-event-sequence")}</th>
              <th scope="col">{t("realtime-event-schema")}</th>
              <th scope="col">{t("realtime-event-id")}</th>
            </tr>
          </thead>
          <tbody>
            <For each={props.page.events} keyed={(event) => event.event_id}>
              {(event) => (
                <tr class="admin-realtime__row">
                  <td data-label={t("realtime-event-created-at")}>
                    <Time value={event().created_at} />
                  </td>
                  <td data-label={t("realtime-event-kind")}>
                    <TruncatedText value={event().kind} />
                  </td>
                  <td data-label={t("realtime-stream")}>
                    <TruncatedText value={event().stream_key} />
                  </td>
                  <td class="admin-realtime__number" data-label={t("realtime-event-sequence")}>
                    {event().stream_sequence}
                  </td>
                  <td
                    class="admin-realtime__number"
                    data-label={t("realtime-event-schema")}
                  >{`v${event().schema_version}`}</td>
                  <td class="ui-card-table__full" data-label={t("realtime-event-id")}>
                    <TruncatedText value={event().event_id} size="compact" />
                  </td>
                </tr>
              )}
            </For>
          </tbody>
        </table>
      </div>
      <Show when={props.page.events.length === 0}>
        <FilterEmptyState
          filtered={props.filtered}
          title={t("realtime-event-empty-none")}
          filteredTitle={t("realtime-event-empty")}
          onClear={props.onClearFilters}
          focusId="realtime-event-stream"
        />
      </Show>
    </>
  );
}
