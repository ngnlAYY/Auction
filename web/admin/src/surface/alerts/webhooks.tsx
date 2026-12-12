// 最近 webhook 投递投影；读取失败只提示不可用，不触发重试或修改投递状态。

import type { Cell } from "@auction/web-shared/reactive/cell";
import { createValueMemo } from "@auction/web-shared/reactive/memo";
import { createTaskResource } from "@auction/web-shared/reactive/resource";
import { err } from "@auction/web-shared/result";
import { AsyncState } from "@auction/web-shared/ui/components/async-state";
import { Time } from "@auction/web-shared/ui/components/time";
import { t } from "@auction/web-shared/ui/i18n";
import type { JSX } from "@solidjs/web";
import { For, Match, Show, Switch } from "solid-js";
import { type AdminAlertWebhook, fetchAdminWebhooks } from "../../api/alerts";
import { useAdminSessionHost } from "../auth/shell";
import { tableValue } from "../label-table";

type WebhookView =
  | { readonly kind: "loading" }
  | { readonly kind: "unavailable" }
  | { readonly kind: "empty" }
  | { readonly kind: "entries"; readonly entries: readonly AdminAlertWebhook[] };

export function WebhookTable(props: { readonly refresh: Cell<number> }): JSX.Element {
  const host = useAdminSessionHost();
  const webhooks = createTaskResource(
    () => props.refresh(),
    async (_generation, context) => {
      try {
        return await fetchAdminWebhooks(host, 50, context.signal);
      } catch {
        // 读取异常按稳定传输失败收尾，页面仍显示「Webhook 不可用」。
        return err("network_error");
      }
    },
  );
  const view = createValueMemo((): WebhookView => {
    const current = webhooks();
    if (current === undefined) {
      return { kind: "loading" };
    }
    if (!current.ok) {
      return { kind: "unavailable" };
    }
    return current.value.length === 0
      ? { kind: "empty" }
      : { kind: "entries", entries: current.value };
  });
  const entriesView = createValueMemo(
    (): { readonly entries: readonly AdminAlertWebhook[] } | null => {
      const current = view();
      return current.kind === "entries" ? current : null;
    },
  );
  const emptyView = createValueMemo((): { readonly kind: "empty" } | null => {
    const current = view();
    return current.kind === "empty" ? current : null;
  });
  const unavailableView = createValueMemo((): { readonly kind: "unavailable" } | null => {
    const current = view();
    return current.kind === "unavailable" ? current : null;
  });
  const loadingView = createValueMemo((): { readonly kind: "loading" } | null => {
    const current = view();
    return current.kind === "loading" ? current : null;
  });
  return (
    <Switch>
      <Match when={loadingView()}>
        <AsyncState kind="loading" variant="embedded" title={t("alert-webhooks-loading")} />
      </Match>
      <Match when={unavailableView()}>
        <AsyncState kind="unavailable" variant="embedded" title={t("alert-webhooks-unavailable")} />
      </Match>
      <Match when={emptyView()}>
        <section>
          <h3>{t("alert-webhooks-title")}</h3>
          <AsyncState kind="empty" variant="embedded" title={t("alert-webhooks-empty")} />
        </section>
      </Match>
      <Match when={entriesView()}>
        {(current) => (
          <section>
            <h3>{t("alert-webhooks-title")}</h3>
            <div class="ui-table-wrap">
              <table class="ui-table ui-card-table" aria-label={t("alert-webhooks-title")}>
                <thead>
                  <tr>
                    <th scope="col">{t("alert-webhooks-status")}</th>
                    <th scope="col">{t("alert-webhooks-kind")}</th>
                    <th scope="col">{t("alert-webhooks-attempts")}</th>
                    <th scope="col">{t("alert-webhooks-next")}</th>
                    <th scope="col">{t("alert-webhooks-failure")}</th>
                    <th scope="col">{t("alert-webhooks-created")}</th>
                  </tr>
                </thead>
                <tbody>
                  <For each={current().entries} keyed={(entry) => entry.id}>
                    {(entry) => (
                      <tr>
                        <td data-label={t("alert-webhooks-status")}>
                          {webhookStatusLabel(entry().status)}
                        </td>
                        <td
                          data-label={t("alert-webhooks-kind")}
                        >{`${entry().kind} / ${entry().source} / ${entry().scope}`}</td>
                        <td data-label={t("alert-webhooks-attempts")}>{entry().attempt_count}</td>
                        <td data-label={t("alert-webhooks-next")}>
                          <Show when={present(entry().next_attempt_at)}>
                            {(next) => <Time value={next().value} />}
                          </Show>
                        </td>
                        <td data-label={t("alert-webhooks-failure")}>
                          {entry().failure_code ?? ""}
                        </td>
                        <td data-label={t("alert-webhooks-created")}>
                          <Time value={entry().created_at} />
                        </td>
                      </tr>
                    )}
                  </For>
                </tbody>
              </table>
            </div>
          </section>
        )}
      </Match>
    </Switch>
  );
}

const WEBHOOK_STATUS_LABELS: Readonly<Record<string, () => string>> = {
  pending: () => t("delivery-status-pending"),
  sending: () => t("delivery-status-sending"),
  succeeded: () => t("delivery-status-succeeded"),
  failed: () => t("delivery-status-failed"),
  manual_reconcile: () => t("delivery-status-manual"),
};

/** Webhook 状态是数据库闭集；界面复用投递状态译文，未知值保留原码供诊断。 */
function webhookStatusLabel(status: string): string {
  return tableValue(WEBHOOK_STATUS_LABELS, status)?.() ?? status;
}

/** `Option<T>` 的非空视图；避免把空字符串当成缺失值。 */
function present<T>(value: T | null): { readonly value: T } | null {
  return value === null ? null : { value };
}
