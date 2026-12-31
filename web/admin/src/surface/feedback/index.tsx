// Admin 用户反馈页。
// 玩家在 Public 站点提交的“问题/建议”按状态分页展示；运营只能把未处置条目标记为“已处理”
// 或“不采纳”并留内部备注，不向玩家回复。服务端是唯一判定者，页面只展示安全投影。

import { createCell } from "@auction/web-shared/reactive/cell";
import { createValueMemo } from "@auction/web-shared/reactive/memo";
import { createAliveFlag } from "@auction/web-shared/reactive/tasks";
import { err } from "@auction/web-shared/result";
import { PageHeader } from "@auction/web-shared/ui/components/page-header";
import { t } from "@auction/web-shared/ui/i18n";
import type { JSX } from "@solidjs/web";
import { createEffect, Show, useContext } from "solid-js";

import { fetchAdminFeedback } from "../../api/feedback";
import { ActionFeedbackNotice } from "../action-feedback";
import { AdminPendingCountsContext } from "../auth/navigation";
import { useAdminSessionHost } from "../auth/shell";
import { SelectField } from "../fields";
import { PageStates } from "../page-states";
import { AdminPager, useAdminPage, useAdminPagination } from "../pagination";
import { PendingCommandsContext } from "../pending";
import { PendingCommandPanel } from "../pending/panel";
import { advanceCommandReload, createCommandReload, usePendingCommands } from "../pending/sources";
import { type AdminActionFeedback, adminApiErrorMessage } from "../presentation";
import {
  type FeedbackQuery,
  feedbackQueryCleared,
  feedbackQueryFiltered,
  feedbackStatusChoice,
  useFeedbackQueryState,
} from "../query/feedback";
import { useSectionReads } from "../section-reads";
import { FeedbackTable } from "./table";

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
  const { page: ready, error } = useSectionReads(feedback, createValueMemo);
  // 处置掉末页最后一条后当前页超出范围；改到最后一页，避免空表被读成队列已清空。
  const pageCorrection = createValueMemo(() => {
    const current = ready();
    if (!current) {
      return null;
    }
    const lastPage = 1 + Math.floor((Math.max(current.total, 1) - 1) / current.page_size);
    return current.page > lastPage ? { previousPage: BigInt(current.page), lastPage } : null;
  });
  createEffect(pageCorrection, (correction) => {
    const current = queryState.peek();
    if (correction !== null && correction.previousPage === current.page) {
      query.replace({ ...current, page: BigInt(correction.lastPage) });
    }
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
          <SelectField
            id="feedback-status"
            label={t("common-status")}
            value={queryState().status}
            options={[
              ["open", t("feedback-status-open")],
              ["handled", t("feedback-status-handled")],
              ["all", t("common-all")],
            ]}
            onChange={(value) => {
              // 未知值不改变筛选；切换筛选回到第一页，避免落在不存在的深页。
              const status = feedbackStatusChoice(value);
              if (status !== null) {
                query.push({ status, page: 1n });
              }
            }}
          />
          <Show when={ready()}>
            {(current) => (
              <p class="ui-panel__note admin-feedback__totals">
                {t("feedback-totals", {
                  open: String(current().open_total),
                  handled: String(current().handled_total),
                })}
              </p>
            )}
          </Show>
        </div>
        <Show when={notice()}>
          {(feedbackNotice) => (
            <ActionFeedbackNotice feedback={feedbackNotice()} success={t("feedback-action-ok")} />
          )}
        </Show>
        <PageStates
          loading={t("feedback-loading")}
          error={error()}
          message={adminApiErrorMessage}
          onRetry={() => advanceCommandReload(refresh)}
          ready={ready()}
        >
          {(current) => (
            <>
              <FeedbackTable
                page={current()}
                notice={notice}
                refresh={refresh}
                pageAlive={alive}
                refreshCounts={() => counts?.restart()}
                filtered={feedbackQueryFiltered(queryState())}
                onClearFilters={() => query.push(feedbackQueryCleared())}
              />
              <AdminPager
                pagination={pagination}
                page={current().page}
                pageSize={current().page_size}
                total={current().total}
                label={t("page-feedback-title")}
                onPageChange={(nextPage) => {
                  query.push({ ...queryState(), page: BigInt(nextPage) });
                }}
              />
            </>
          )}
        </PageStates>
      </section>
    </PendingCommandsContext>
  );
}
