// Admin 告警台页面。
// 活动/历史列表、确认与带到期的静默、处置手册锚点。静默只抑制重复通知，不修改阈值或
// signal 状态；服务端仍是唯一判定者，页面只展示安全投影。

import { createCell } from "@auction/web-shared/reactive/cell";
import { createValueMemo } from "@auction/web-shared/reactive/memo";
import { createAliveFlag } from "@auction/web-shared/reactive/tasks";
import { err } from "@auction/web-shared/result";
import { AsyncState } from "@auction/web-shared/ui/components/async-state";
import { PageHeader } from "@auction/web-shared/ui/components/page-header";
import { t } from "@auction/web-shared/ui/i18n";
import type { JSX } from "@solidjs/web";
import { Match, Show, Switch } from "solid-js";

import { fetchAdminAlerts } from "../../api/alerts";
import { ActionFeedbackNotice } from "../action-feedback";
import { useAdminSessionHost } from "../auth/shell";
import { SelectField } from "../fields";
import { AdminPager, useAdminPage, useAdminPagination } from "../pagination";
import { PendingCommandsContext } from "../pending";
import { PendingCommandPanel } from "../pending/panel";
import { advanceCommandReload, createCommandReload, usePendingCommands } from "../pending/sources";
import { type AdminActionFeedback, adminApiErrorMessage } from "../presentation";
import {
  type AlertsQuery,
  alertStatusChoice,
  alertsQueryCleared,
  alertsQueryFiltered,
  useAlertsQueryState,
} from "../query/alerts";
import { useSectionReads } from "../section-reads";
import { useAlertReasonDraft } from "./reason";
import { AlertTable } from "./table";
import { WebhookTable } from "./webhooks";

export function page(): JSX.Element {
  const host = useAdminSessionHost();
  // 状态筛选与分页跟地址栏双向同步；备注、静默时长与命令反馈是瞬态，不入 URL。
  const query = useAlertsQueryState();
  const queryState = query.state;
  const refresh = createCommandReload();
  const notice = createCell<AdminActionFeedback | null>(null);
  const reason = useAlertReasonDraft();
  const alive = createAliveFlag();
  // 命令成功后宿主递增 refresh，列表与 webhook 视图随之重读。
  const pending = usePendingCommands(refresh, (entity) => entity.startsWith("alert:"));
  const pagination = useAdminPagination("alerts", ["page_size"], 100, 100_000);
  const alerts = useAdminPage(
    pagination,
    () => {
      refresh();
      return queryState();
    },
    async (request: AlertsQuery, size, signal) => {
      try {
        return await fetchAdminAlerts(host, request.status, Number(request.page), size, signal);
      } catch {
        // 读取异常按稳定传输失败收尾，现有错误视图与重试入口继续生效。
        return err("network_error");
      }
    },
  );
  const { page: ready, error } = useSectionReads(alerts, createValueMemo);
  const statusQuery = query;

  return (
    <PendingCommandsContext value={pending}>
      <section class="ui-page admin-alert-console-page" aria-labelledby="alert-console-title">
        <PageHeader
          title={t("page-alerts-title")}
          headingId="alert-console-title"
          lede={t("alert-console-hint")}
        />
        <PendingCommandPanel owner={pending} />
        <div class="ui-toolbar admin-alert-console__filters">
          <SelectField
            id="alert-console-status"
            label={t("alert-console-status")}
            value={queryState().status}
            options={[
              ["active", t("alert-console-status-active")],
              ["resolved", t("alert-console-status-resolved")],
              ["all", t("alert-console-status-all")],
            ]}
            onChange={(value) => {
              // 未知值不改变筛选；切换筛选回到第一页，避免落在不存在的深页。
              const status = alertStatusChoice(value);
              if (status !== null) {
                statusQuery.push({ status, page: 1n });
              }
            }}
          />
        </div>
        <Show when={notice()}>
          {(feedback) => (
            <ActionFeedbackNotice feedback={feedback()} success={t("alert-console-action-ok")} />
          )}
        </Show>
        <Switch fallback={<AsyncState kind="loading" title={t("alert-console-loading")} />}>
          <Match when={error()}>
            {(failure) => (
              <AsyncState
                kind="error"
                title={adminApiErrorMessage(failure().code)}
                retry={{ label: t("admin-retry"), onRetry: () => advanceCommandReload(refresh) }}
              />
            )}
          </Match>
          <Match when={ready()}>
            {(current) => (
              <>
                <AlertTable
                  page={current()}
                  reason={reason}
                  notice={notice}
                  refresh={refresh}
                  pageAlive={alive}
                  filtered={alertsQueryFiltered(queryState())}
                  onClearFilters={() => query.push(alertsQueryCleared())}
                />
                <AdminPager
                  pagination={pagination}
                  page={current().page}
                  pageSize={current().page_size}
                  total={current().total}
                  label={t("page-alerts-title")}
                  onPageChange={(nextPage) => {
                    const next = { ...queryState(), page: BigInt(nextPage) };
                    query.push(next);
                  }}
                />
              </>
            )}
          </Match>
        </Switch>
        <WebhookTable refresh={refresh} />
      </section>
    </PendingCommandsContext>
  );
}
