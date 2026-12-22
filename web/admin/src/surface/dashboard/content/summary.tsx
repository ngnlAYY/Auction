// Dashboard 快捷入口与顶部摘要卡。
// 快捷入口顺序、语义卡片 id 与轮询状态徽标沿用旧版 Dashboard。

import { createValueMemo } from "@auction/web-shared/reactive/memo";
import { Link } from "@auction/web-shared/router";
import { t } from "@auction/web-shared/ui/i18n";
import type { JSX } from "@solidjs/web";
import { For } from "solid-js";

import type { AdminDashboardSnapshot } from "../../../api/dashboard";
import type { DashboardDerived } from "./derived";
import { countText } from "./widgets";

/** 顶部六格指标的输入；指标在稳定挂载的摘要里随快照更新。 */
export interface SummaryMetricsProps {
  readonly snapshot: AdminDashboardSnapshot;
  readonly derived: DashboardDerived;
}

/** 顶部六格指标；值、副标题与 `data-state` 与旧版逐个一致。 */
export function SummaryMetrics(props: SummaryMetricsProps): JSX.Element {
  const workerUp = createValueMemo(() => props.snapshot.worker.condition === "available");
  const activeAlerts = createValueMemo(() => {
    const data = props.snapshot.alerting.data;
    return data === null ? null : data.active_signal_count;
  });
  return (
    <div class="console-kpi console-kpi--6">
      <div class="console-kpi__cell">
        <div class="console-kpi__label">{t("dashboard-legacy-worker-channel")}</div>
        <div class="console-kpi__value">{props.snapshot.worker.condition}</div>
        <div class="console-kpi__sub">
          {workerUp() ? t("dashboard-legacy-channel-up") : t("dashboard-legacy-channel-down")}
        </div>
      </div>
      <div class="console-kpi__cell">
        <div class="console-kpi__label">{t("dashboard-legacy-serving")}</div>
        <div class="console-kpi__value">
          {props.snapshot.worker.ready ? t("dashboard-legacy-yes") : t("dashboard-legacy-no")}
        </div>
      </div>
      <div class="console-kpi__cell" data-state={props.derived.pollState}>
        <div class="console-kpi__label">{t("dashboard-legacy-poll-status")}</div>
        <div class="console-kpi__value">{props.derived.pollStatus}</div>
      </div>
      <div class="console-kpi__cell">
        <div class="console-kpi__label">{t("dashboard-legacy-audit-health")}</div>
        <div class="console-kpi__value">{props.derived.auditStatus}</div>
      </div>
      <div class="console-kpi__cell">
        <div class="console-kpi__label">{t("dashboard-legacy-outbox-pending")}</div>
        <div class="console-kpi__value">{countText(props.derived.pending)}</div>
      </div>
      <div class="console-kpi__cell">
        <div class="console-kpi__label">{t("dashboard-legacy-alerting-active")}</div>
        <div class="console-kpi__value">{countText(activeAlerts())}</div>
      </div>
    </div>
  );
}

/** 带说明的快捷入口，按显示顺序；配置入口没有说明，单独书写。 */
const QUICK_LINKS: readonly {
  readonly href: string;
  readonly iconClass: string;
  readonly label: () => string;
  readonly note: () => string;
}[] = [
  {
    href: "/auctions",
    iconClass: "admin-quick-link__icon",
    label: () => t("dashboard-open-auctions"),
    note: () => t("dashboard-open-auctions-note"),
  },
  {
    href: "/mails",
    iconClass: "admin-quick-link__icon admin-quick-link__icon--mail",
    label: () => t("dashboard-open-mail"),
    note: () => t("dashboard-open-mail-note"),
  },
  {
    href: "/deliveries",
    iconClass: "admin-quick-link__icon admin-quick-link__icon--delivery",
    label: () => t("dashboard-open-deliveries"),
    note: () => t("dashboard-open-deliveries-note"),
  },
  {
    href: "/settlement",
    iconClass: "admin-quick-link__icon admin-quick-link__icon--settlement",
    label: () => t("nav-settlement"),
    note: () => t("dashboard-open-settlement-note"),
  },
  {
    href: "/outbox",
    iconClass: "admin-quick-link__icon admin-quick-link__icon--status",
    label: () => t("dashboard-open-status"),
    note: () => t("dashboard-open-status-note"),
  },
];

/** 顶部摘要与快捷入口的输入；快捷入口在稳定挂载的摘要里保留原节点。 */
export interface SummarySectionProps {
  readonly snapshot: AdminDashboardSnapshot;
  readonly derived: DashboardDerived;
}

/** 顶部摘要与快捷入口；入口标题、图标装饰与正文层级按旧版输出。 */
export function SummarySection(props: SummarySectionProps): JSX.Element {
  return (
    <>
      <SummaryMetrics snapshot={props.snapshot} derived={props.derived} />
      <section class="admin-dashboard-overview" aria-labelledby="dashboard-shortcuts-title">
        <div class="admin-dashboard-overview__head">
          <h2 id="dashboard-shortcuts-title">{t("dashboard-shortcuts-title")}</h2>
        </div>
        <nav class="admin-quick-links" aria-label={t("dashboard-shortcuts-title")}>
          <For each={QUICK_LINKS} keyed={false}>
            {(link) => (
              <Link class="admin-quick-link" href={link().href} title={link().note()}>
                <span class={link().iconClass} aria-hidden="true" />
                <span class="admin-quick-link__body">
                  <strong>{link().label()}</strong>
                  <small>{link().note()}</small>
                </span>
              </Link>
            )}
          </For>
          <Link class="admin-quick-link" href="/config">
            <span
              class="admin-quick-link__icon admin-quick-link__icon--config"
              aria-hidden="true"
            />
            <span class="admin-quick-link__body">
              <strong>{t("nav-config")}</strong>
            </span>
          </Link>
        </nav>
      </section>
    </>
  );
}
