// 反馈列表与单行操作：提交者、纯文本正文、处置情况与“标记已处理/不采纳”。
// 正文与备注一律作为文本节点渲染，绝不经 innerHTML；换行由样式的 pre-wrap 保留。

import type { Cell } from "@auction/web-shared/reactive/cell";
import { createCell } from "@auction/web-shared/reactive/cell";
import { createValueMemo } from "@auction/web-shared/reactive/memo";
import { badgeClass } from "@auction/web-shared/ui/components/badge";
import { Time } from "@auction/web-shared/ui/components/time";
import { t } from "@auction/web-shared/ui/i18n";
import type { JSX } from "@solidjs/web";
import { For, Show } from "solid-js";

import type {
  AdminFeedbackDispositionKind,
  AdminFeedbackEntry,
  AdminFeedbackPage,
} from "../../api/feedback";
import { useAdminSessionHost } from "../auth/shell";
import { FilterEmptyState } from "../filter-empty";
import { requirePendingCommands } from "../pending";
import type { AdminActionFeedback } from "../presentation";
import { feedbackCommandEntity, submitFeedbackDisposition } from "./commands";
import { FeedbackDispositionDialog } from "./dialog";
import { feedbackCategoryLabel, feedbackDispositionLabel } from "./labels";

/** 正在确认的处置：冻结点击时的那条反馈与处置结果。 */
interface Confirming {
  readonly entry: AdminFeedbackEntry;
  readonly disposition: AdminFeedbackDispositionKind;
}

export function FeedbackTable(props: {
  readonly page: AdminFeedbackPage;
  readonly notice: Cell<AdminActionFeedback | null>;
  readonly refresh: Cell<number>;
  readonly pageAlive: () => boolean;
  readonly refreshCounts: () => void;
  /** 状态筛选是否偏离缺省；空页据此区分“没有未处置反馈”与“筛选后无结果”。 */
  readonly filtered: boolean;
  readonly onClearFilters: () => void;
}): JSX.Element {
  const host = useAdminSessionHost();
  const pending = requirePendingCommands();
  const confirming = createCell<Confirming | null>(null);
  const hasEntries = createValueMemo(() => props.page.entries.length > 0);
  return (
    <Show
      when={hasEntries()}
      fallback={
        <FilterEmptyState
          filtered={props.filtered}
          title={t("feedback-empty-none")}
          filteredTitle={t("feedback-empty")}
          onClear={props.onClearFilters}
          focusId="feedback-status"
        />
      }
    >
      <div class="ui-table-wrap">
        <table
          class="ui-table ui-table--roomy ui-card-table admin-feedback__table"
          aria-label={t("page-feedback-title")}
        >
          <thead>
            <tr>
              <th scope="col">{t("feedback-column-time")}</th>
              <th scope="col">{t("feedback-column-category")}</th>
              <th scope="col">{t("feedback-column-submitter")}</th>
              <th scope="col">{t("feedback-column-body")}</th>
              <th scope="col">{t("feedback-column-disposition")}</th>
              <th scope="col">{t("feedback-column-actions")}</th>
            </tr>
          </thead>
          <tbody>
            <For each={props.page.entries} keyed={(entry) => entry.id}>
              {(entry) => (
                <FeedbackRow
                  entry={entry()}
                  onAction={(disposition) => confirming.set({ entry: entry(), disposition })}
                />
              )}
            </For>
          </tbody>
        </table>
      </div>
      <Show when={confirming()}>
        {(current) => (
          <FeedbackDispositionDialog
            entry={current().entry}
            disposition={current().disposition}
            blocked={pending.contains(feedbackCommandEntity(current().entry.id))}
            onClose={() => confirming.set(null)}
            onConfirm={(note) => {
              const submitted = submitFeedbackDisposition(
                host,
                pending,
                props.notice,
                props.refresh,
                props.pageAlive,
                props.refreshCounts,
                {
                  feedbackId: current().entry.id,
                  disposition: current().disposition,
                  note,
                },
              );
              if (submitted) {
                confirming.set(null);
              }
            }}
          />
        )}
      </Show>
    </Show>
  );
}

/** 单条反馈；已处置的条目只展示处置情况，不再提供操作。 */
function FeedbackRow(props: {
  readonly entry: AdminFeedbackEntry;
  readonly onAction: (disposition: AdminFeedbackDispositionKind) => void;
}): JSX.Element {
  const pending = requirePendingCommands();
  // 同一条反馈最多保留一个已提交意图；结果未知时只能在未决区按原 command_id 重试。
  const blocked = (): boolean => pending.contains(feedbackCommandEntity(props.entry.id));
  return (
    <tr>
      <td data-label={t("feedback-column-time")}>
        <Time value={props.entry.created_at} />
      </td>
      <td data-label={t("feedback-column-category")}>
        <span class={props.entry.category === "problem" ? badgeClass("warn") : badgeClass("info")}>
          {feedbackCategoryLabel(props.entry.category)}
        </span>
      </td>
      <td data-label={t("feedback-column-submitter")}>
        <Submitter entry={props.entry} />
      </td>
      <td data-label={t("feedback-column-body")}>
        <div class="admin-feedback__body">{props.entry.body}</div>
      </td>
      <td data-label={t("feedback-column-disposition")}>
        <DispositionCell entry={props.entry} />
      </td>
      <td data-label={t("feedback-column-actions")}>
        <Show when={props.entry.disposition === null}>
          <div class="admin-feedback__actions">
            <button
              class="ui-button ui-button--sm"
              type="button"
              disabled={blocked()}
              onClick={() => props.onAction("resolved")}
            >
              {t("feedback-action-resolve")}
            </button>
            <button
              class="ui-button ui-button--sm"
              type="button"
              disabled={blocked()}
              onClick={() => props.onAction("declined")}
            >
              {t("feedback-action-decline")}
            </button>
          </div>
        </Show>
      </td>
    </tr>
  );
}

/** 提交者：登录用户显示用户名与用户 ID；访客显示“访客”与自填称呼并标注未经核实。 */
function Submitter(props: { readonly entry: AdminFeedbackEntry }): JSX.Element {
  return (
    <Show
      when={props.entry.submitter_kind === "user"}
      fallback={
        <>
          <div>{t("feedback-submitter-guest")}</div>
          <Show when={props.entry.guest_name}>
            {(name) => (
              <>
                <div>{name()}</div>
                <div class="admin-feedback__hint">{t("feedback-guest-unverified")}</div>
              </>
            )}
          </Show>
        </>
      }
    >
      <div>{props.entry.username}</div>
      <div class="admin-feedback__user-id">{props.entry.user_id}</div>
    </Show>
  );
}

/** 处置情况：结果、内部备注、操作者与处置时间。 */
function DispositionCell(props: { readonly entry: AdminFeedbackEntry }): JSX.Element {
  return (
    <Show
      when={props.entry.disposition}
      fallback={<span class={badgeClass("warn")}>{t("feedback-disposition-open")}</span>}
    >
      {(fact) => (
        <>
          <span
            class={fact().disposition === "resolved" ? badgeClass("ok") : badgeClass("neutral")}
          >
            {feedbackDispositionLabel(fact().disposition)}
          </span>
          <Show when={fact().note !== ""}>
            <div class="admin-feedback__note">
              {t("feedback-disposition-note", { note: fact().note })}
            </div>
          </Show>
          <div class="admin-feedback__hint">
            {t("feedback-disposition-actor", { actor: fact().actor_id })}
          </div>
          <div class="admin-feedback__hint">
            <Time value={fact().handled_at} />
          </div>
        </>
      )}
    </Show>
  );
}
