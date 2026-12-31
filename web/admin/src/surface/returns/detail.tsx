// 结算退件详情页：摘要与资产位置说明、处理动作与阻断原因、领回（Take）、代管、派发链与事件。
//
// 字段全部来自服务端安全投影；按钮只按服务端给出的 `allowed_actions` 展示，命令事务仍会锁内
// 复核。页面明确区分“已寄出”（邮件发出）、“退回仍在收件箱”、“已领回”与“代管”。

import { createCell } from "@auction/web-shared/reactive/cell";
import { createValueMemo } from "@auction/web-shared/reactive/memo";
import { createTaskScope } from "@auction/web-shared/reactive/tasks";
import { Notice } from "@auction/web-shared/ui/components/notice";
import { PageHeader } from "@auction/web-shared/ui/components/page-header";
import { t } from "@auction/web-shared/ui/i18n";
import { validUuid } from "@auction/web-shared/ui/validation";
import type { JSX } from "@solidjs/web";
import { Show, untrack } from "solid-js";

import { fetchSettlementReturn } from "../../api/returns";
import { useAdminSessionHost } from "../auth/shell";
import { PendingCommandsContext } from "../pending";
import { PendingCommandPanel } from "../pending/panel";
import { advanceCommandReload, createCommandReload, usePendingCommands } from "../pending/sources";
import { type AdminActionFeedback, adminApiErrorMessage } from "../presentation";
import { byRouteParam, RecordBody, restoreFocusIfLost, useRecordRead } from "../record";
import { ActionSection } from "./actions";
import {
  CustodySection,
  DispatchSection,
  EventSection,
  SummarySection,
  TakeSection,
} from "./detail-sections";
import { showsAssetLocation } from "./labels";

/** 路由复用同一组件实例，按案件身份重挂载资源与一次性状态。 */
export function detailPage(returnId: string): JSX.Element {
  return byRouteParam(
    () => returnId,
    (id) => <ReturnDetailPage returnId={id} />,
  );
}

interface ReturnDetailPageProps {
  readonly returnId: string;
}

interface ErrorCode {
  readonly code: string;
}

/** 单条退件案件的详情与处理入口。 */
function ReturnDetailPage(props: ReturnDetailPageProps): JSX.Element {
  const host = useAdminSessionHost();
  const returnId = untrack(() => props.returnId);
  const refresh = createCommandReload();
  // 命令成功后宿主递增 refresh 重读详情；结果未知的命令留在未决区按原 command_id 重试。
  const target = `settlement-return:${returnId}`;
  const commands = usePendingCommands(refresh, (entity) => entity === target);
  const notice = createCell<AdminActionFeedback | null>(null);
  // 动作区会随详情重读而卸载，还焦任务由保留标题的详情页持有。
  const focusTasks = createTaskScope();
  const restoreFocus = (): void => restoreFocusIfLost(focusTasks, "settlement-return-detail-title");
  const record = useRecordRead(refresh, (signal) => fetchSettlementReturn(host, returnId, signal));
  // 非法标识不会产生可重试请求：无论读取是否完成都直接展示标识错误，不提供无意义的刷新。
  const invalidIdView = createValueMemo(() => !validUuid(returnId));
  const noticeError = createValueMemo((): ErrorCode | null => {
    const current = notice();
    return current !== null && current.kind === "error" ? { code: current.code } : null;
  });

  return (
    <PendingCommandsContext value={commands}>
      <section
        class="admin-settlement-return-detail"
        aria-labelledby="settlement-return-detail-title"
      >
        <PageHeader
          title={t("settlement-return-detail-title")}
          headingId="settlement-return-detail-title"
          focusable={true}
          back={{ label: t("settlement-return-detail-back"), href: "/settlement-returns" }}
          actions={
            <Show when={record.value() !== null}>
              <button
                class="ui-button"
                type="button"
                onClick={() => {
                  advanceCommandReload(refresh);
                  // 重读期间本按钮会卸载，焦点交还给保留的标题。
                  restoreFocus();
                }}
              >
                {t("settlement-return-refresh-case")}
              </button>
            </Show>
          }
        />
        <PendingCommandPanel owner={commands} />
        {/* 案件详情重读会卸载动作区，处理回执仍须保留。 */}
        <div role="status">
          <Show when={notice()?.kind === "success"}>
            <Notice tone="success">{t("settlement-return-action-success")}</Notice>
          </Show>
        </div>
        <Show when={noticeError()}>
          {(error) => <Notice tone="danger">{adminApiErrorMessage(error().code)}</Notice>}
        </Show>
        <RecordBody
          read={record}
          loading={t("settlement-return-detail-loading")}
          message={adminApiErrorMessage}
          back={{ label: t("settlement-return-detail-back"), href: "/settlement-returns" }}
          onRetry={() => advanceCommandReload(refresh)}
          invalid={
            invalidIdView() ? adminApiErrorMessage("invalid_settlement_return_id") : undefined
          }
        >
          {(loadedDetail) => (
            <>
              {/* 待重新核验但没有能读取该世界 MoogleMail 的在线 Worker：说明案件为何不前进。 */}
              <Show when={loadedDetail().recheck_unavailable}>
                <Notice tone="warning">{t("settlement-return-recheck-unavailable")}</Notice>
              </Show>
              {/* 待领回但没有 Worker 能以数据库凭据身份执行该世界的 Take：说明案件为何不前进。 */}
              <Show when={loadedDetail().take_unavailable}>
                <Notice tone="warning">{t("settlement-return-take-unavailable")}</Notice>
              </Show>
              <SummarySection summary={loadedDetail().summary} />
              <ActionSection
                detail={loadedDetail()}
                notice={notice}
                refresh={refresh}
                loadedGeneration={refresh()}
                restoreFocus={restoreFocus}
              />
              <Show when={showsAssetLocation(loadedDetail().summary.status)}>
                <TakeSection
                  take={loadedDetail().take}
                  status={loadedDetail().summary.status}
                  unknownReason={loadedDetail().take_unknown_reason}
                />
                <Show when={loadedDetail().custody}>
                  {(custody) => <CustodySection custody={custody()} />}
                </Show>
              </Show>
              <DispatchSection
                dispatches={loadedDetail().dispatches}
                returnedDelivery={loadedDetail().summary.delivery_id}
                resendDispatchNo={loadedDetail().resend_dispatch_no}
              />
              <EventSection events={loadedDetail().events} />
            </>
          )}
        </RecordBody>
      </section>
    </PendingCommandsContext>
  );
}
