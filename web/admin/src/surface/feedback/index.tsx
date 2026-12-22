// Admin 用户反馈页。
// 玩家在 Public 站点提交的“问题/建议”按状态分页展示；运营只能把未处置条目标记为“已处理”
// 或“不采纳”并留内部备注，不向玩家回复。服务端是唯一判定者，页面只展示安全投影。

import { createCell } from "@auction/web-shared/reactive/cell";
import { createValueMemo } from "@auction/web-shared/reactive/memo";
import { createAliveFlag } from "@auction/web-shared/reactive/tasks";
import { err } from "@auction/web-shared/result";
import { AsyncState } from "@auction/web-shared/ui/components/async-state";
import { PageHeader } from "@auction/web-shared/ui/components/page-header";
import { t } from "@auction/web-shared/ui/i18n";
import type { JSX } from "@solidjs/web";
import { Match, Show, Switch, useContext } from "solid-js";

import { type AdminFeedbackPage, fetchAdminFeedback } from "../../api/feedback";
import { AdminPendingCountsContext } from "../auth/navigation";
import { useAdminSessionHost } from "../auth/shell";
import { AdminPager, useAdminPage, useAdminPagination } from "../pagination";
import { PendingCommandsContext } from "../pending";
import { PendingCommandPanel } from "../pending/panel";
import { advanceCommandReload, createCommandReload, usePendingCommands } from "../pending/sources";
import {
  type AdminActionFeedback,
  adminActionFeedbackIsSuccess,
  adminActionFeedbackMessage,
  adminApiErrorMessage,
} from "../presentation";
import {
  type FeedbackQuery,
  feedbackQueryCleared,
  feedbackQueryFiltered,
  feedbackStatusChoice,
  useFeedbackQueryState,
} from "../query/feedback";
import { FeedbackTable } from "./table";

type FeedbackView =
  | { readonly kind: "loading" }
  | { readonly kind: "error"; readonly code: string }
  | { readonly kind: "ready"; readonly page: AdminFeedbackPage };

export function page(): JSX.Element {
  const host = useAdminSessionHost();
  // 状态筛选与分页跟地址栏双向同步；命令反馈与确认框草稿是瞬态，不入 URL。
  const query = useFeedbackQueryState();
  const queryState = query.state;
  const refresh = createCommandReload();
  const notice = createCell<AdminActionFeedback | null>(null);
  const counts = useContext(AdminPendingCountsContext);
  const alive = createAliveFlag();
  // 命令成功后宿主递增 refresh，列表随之重读。
  const pending = usePendingCommands(refresh, (entity) => entity.startsWith("feedback:"));
  const pagination = useAdminPagination("feedback", ["page_size"], 100, 100_000);
  const feedback = useAdminPage(
    pagination,
    () => {
      refresh();
      return queryState();
    },
    async (request: FeedbackQuery, size, signal) => {
      try {
        return await fetchAdminFeedback(host, request.status, Number(request.page), size, signal);
      } catch {
        // 读取异常按稳定传输失败收尾，现有错误视图与重试入口继续生效。
        return err("network_error");
      }
    },
  );
  const view = createValueMemo((): FeedbackView => {
    const current = feedback();
    if (current === null) {
      return { kind: "loading" };
    }
    if (!current.ok) {
      return { kind: "error", code: current.error };
    }
    return { kind: "ready", page: current.value };
  });
  const errorView = createValueMemo((): { readonly code: string } | null => {
    const current = view();
    return current.kind === "error" ? current : null;
  });
  const readyView = createValueMemo((): { readonly page: AdminFeedbackPage } | null => {
    const current = view();
    return current.kind === "ready" ? current : null;
  });

  return (
    <PendingCommandsContext value={pending}>
      <section class="ui-page admin-feedback-page" aria-labelledby="feedback-title">
        <PageHeader
          title={t("page-feedback-title")}
          headingId="feedback-title"
          lede={t("feedback-hint")}
        />
        <PendingCommandPanel owner={pending} />
        <div class="ui-toolbar admin-feedback__filters">
          <label class="ui-field">
            <span class="ui-field__label">{t("feedback-status")}</span>
            <select
              id="feedback-status"
              class="ui-input ui-input--select"
              value={queryState().status}
              onChange={(event) => {
                // 未知值不改变筛选；切换筛选回到第一页，避免落在不存在的深页。
                const status = feedbackStatusChoice(event.currentTarget.value);
                if (status !== null) {
                  query.push({ status, page: 1n });
                }
              }}
            >
              <option value="open">{t("feedback-status-open")}</option>
              <option value="handled">{t("feedback-status-handled")}</option>
              <option value="all">{t("feedback-status-all")}</option>
            </select>
          </label>
          <Show when={readyView()}>
            {(current) => (
              <p class="ui-panel__note admin-feedback__totals">
                {t("feedback-totals", {
                  open: String(current().page.open_total),
                  handled: String(current().page.handled_total),
                })}
              </p>
            )}
          </Show>
        </div>
        <Show when={notice()}>
          {(feedbackNotice) => (
            <p
              class={
                adminActionFeedbackIsSuccess(feedbackNotice())
                  ? "ui-field-message ui-field-message--success"
                  : "ui-field-message ui-field-message--error"
              }
              role={adminActionFeedbackIsSuccess(feedbackNotice()) ? "status" : "alert"}
            >
              {adminActionFeedbackMessage(feedbackNotice(), t("feedback-action-ok"))}
            </p>
          )}
        </Show>
        <Switch fallback={<AsyncState kind="loading" title={t("feedback-loading")} />}>
          <Match when={errorView()}>
            {(failure) => (
              <AsyncState
                kind="error"
                title={adminApiErrorMessage(failure().code)}
                retry={{ label: t("admin-retry"), onRetry: () => advanceCommandReload(refresh) }}
              />
            )}
          </Match>
          <Match when={readyView()}>
            {(current) => (
              <>
                <FeedbackTable
                  page={current().page}
                  notice={notice}
                  refresh={refresh}
                  pageAlive={alive}
                  refreshCounts={() => counts?.restart()}
                  filtered={feedbackQueryFiltered(queryState())}
                  onClearFilters={() => query.push(feedbackQueryCleared())}
                />
                <AdminPager
                  pagination={pagination}
                  page={current().page.page}
                  pageSize={current().page.page_size}
                  total={current().page.total}
                  label={t("page-feedback-title")}
                  onPageChange={(nextPage) => {
                    query.push({ ...queryState(), page: BigInt(nextPage) });
                  }}
                />
              </>
            )}
          </Match>
        </Switch>
      </section>
    </PendingCommandsContext>
  );
}
