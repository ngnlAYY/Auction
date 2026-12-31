// 投递水位面板：按状态展示待处理、失败与人工核对数量。

import { createValueMemo } from "@auction/web-shared/reactive/memo";
import { t } from "@auction/web-shared/ui/i18n";
import type { JSX } from "@solidjs/web";
import { Show } from "solid-js";

import type { AdminDashboardSnapshot } from "../../../api/dashboard";
import {
  Badge,
  Card,
  CountBadge,
  DashboardNote,
  DurationValue,
  SemanticCard,
  sectionEmptyKind,
  sectionEmptyText,
} from "./widgets";

/** 投递水位面板的输入；面板保持挂载，随快照更新。 */
export interface DeliveriesPanelProps {
  readonly snapshot: AdminDashboardSnapshot;
}

/** 投递水位面板；未知分区只显示无数据提示。 */
export function DeliveriesPanel(props: DeliveriesPanelProps): JSX.Element {
  const delivery = createValueMemo(() => props.snapshot.delivery.data);
  const deliveryState = createValueMemo(() =>
    props.snapshot.delivery.status === "degraded" ? "warn" : "ok",
  );
  return (
    <section class="ui-panel admin-dashboard-panel" aria-labelledby="dashboard-deliveries-title">
      <h2 id="dashboard-deliveries-title">{t("dashboard-legacy-deliveries-by-status")}</h2>
      <Show
        when={delivery()}
        fallback={
          <DashboardNote
            kind={sectionEmptyKind(props.snapshot.delivery)}
            text={sectionEmptyText(props.snapshot.delivery)}
          />
        }
      >
        {(current) => (
          <div class="admin-dashboard-cards">
            {/* 降级还可能来自本面板未列出的维度（退件、队列延迟），状态以服务端裁决为准。 */}
            <SemanticCard
              id="dashboard-delivery-state"
              label={t("common-status")}
              state={deliveryState()}
              value={
                <Badge
                  state={deliveryState()}
                  value={
                    deliveryState() === "warn" ? t("common-needs-attention") : t("common-healthy")
                  }
                />
              }
            />
            <Card
              label={t("dashboard-legacy-delivery-pending")}
              value={current().water.pending.toString()}
            />
            <Card
              label={t("dashboard-legacy-delivery-failed")}
              value={<CountBadge count={current().water.failed} alert="error" />}
            />
            <Card
              label={t("common-manual-reconcile")}
              value={<CountBadge count={current().water.manual_reconcile} alert="error" />}
            />
            <Card
              label={t("dashboard-legacy-delivery-oldest-pending")}
              value={<DurationValue seconds={current().water.oldest_pending_age_seconds} />}
            />
            <Card
              label={t("dashboard-legacy-delivery-oldest-manual-reconcile")}
              value={
                <DurationValue seconds={current().water.oldest_manual_reconcile_age_seconds} />
              }
            />
          </div>
        )}
      </Show>
    </section>
  );
}
