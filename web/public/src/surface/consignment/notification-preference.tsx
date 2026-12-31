// 本人寄售 MoogleMail 互动通知开关面板（管理员总开关 + 个人分类开关，双层默认关闭）。

import { createUuidV4 } from "@auction/web-shared/platform/uuid";
import { createCell } from "@auction/web-shared/reactive/cell";
import { createTaskResource } from "@auction/web-shared/reactive/resource";
import { createTaskScope } from "@auction/web-shared/reactive/tasks";
import { AsyncState } from "@auction/web-shared/ui/components/async-state";
import { Notice } from "@auction/web-shared/ui/components/notice";
import { t } from "@auction/web-shared/ui/i18n";
import type { JSX } from "@solidjs/web";
import { createEffect, Match, Show, Switch } from "solid-js";

import {
  fetchConsignmentNotificationPreference,
  interactionWriteRejected,
  updateConsignmentNotificationPreference,
} from "../../api/consignment-interaction";
import type { ConsignmentPrivateError } from "../../api/consignment-private";
import { PendingRetryPanel } from "./pending-view";
import { consignmentErrorMessage, PrivateReadError } from "./private-page";

interface PendingPrefSave {
  readonly commandId: string;
  readonly expectedVersion: number;
  readonly offers: boolean;
  readonly comments: boolean;
  readonly sales: boolean;
}

/** 寄售 MM 邮件通知设置卡片：显示管理员总开关状态并保存个人分类开关。 */
export function NotificationPreferencePanel(props: {
  readonly userId: string;
  readonly canUse: () => boolean;
}): JSX.Element {
  const refreshCounter = createCell(0);
  const read = createTaskResource(
    () => (props.canUse() ? refreshCounter() : null),
    async (gen, context) =>
      gen === null ? null : fetchConsignmentNotificationPreference(props.userId, context.signal),
  );
  const offers = createCell(false);
  const comments = createCell(false);
  const sales = createCell(false);
  const syncedVersion = createCell<number | null>(null);
  const busy = createCell(false);
  const feedback = createCell<ConsignmentPrivateError | null>(null);
  const savedNotice = createCell(false);
  const pending = createCell<PendingPrefSave | null>(null);
  const tasks = createTaskScope();

  // 保存成功或版本冲突后旧快照作废：读回新版本前不接受改动，避免被回填覆盖或带旧版本提交。
  const stale = () => syncedVersion() === null;

  const current = () => {
    const res = read();
    return res?.ok ? res.value : null;
  };
  const readError = () => {
    const res = read();
    return res?.ok === false ? res.error : null;
  };

  createEffect(current, (loaded) => {
    if (loaded === null || loaded === undefined) return;
    if (syncedVersion.peek() !== loaded.version) {
      offers.set(loaded.offers);
      comments.set(loaded.comments);
      sales.set(loaded.sales);
      syncedVersion.set(loaded.version);
    }
  });

  const submitSave = () => {
    const loaded = current();
    if (!props.canUse() || loaded === null || busy.peek() || !tasks.alive()) return;
    let frozen = pending.peek();
    if (frozen === null && syncedVersion.peek() === null) return;
    const replay = frozen !== null;
    if (frozen === null) {
      frozen = {
        commandId: createUuidV4(),
        expectedVersion: loaded.version,
        offers: offers.peek(),
        comments: comments.peek(),
        sales: sales.peek(),
      };
      pending.set(frozen);
    }
    const active = frozen;
    busy.set(true);
    feedback.set(null);
    savedNotice.set(false);
    tasks.spawn(async (context) => {
      const res = await updateConsignmentNotificationPreference(
        props.userId,
        {
          command_id: active.commandId,
          expected_version: active.expectedVersion,
          offers: active.offers,
          comments: active.comments,
          sales: active.sales,
        },
        context.signal,
      );
      if (!context.alive()) return;
      busy.set(false);
      if (res.ok) {
        pending.set(null);
        syncedVersion.set(null);
        savedNotice.set(true);
        refreshCounter.set(refreshCounter.peek() + 1);
      } else {
        feedback.set(res.error);
        if (interactionWriteRejected(res.error, replay)) {
          pending.set(null);
          if (res.error.code === "version_conflict" || res.error.code === "stale_version") {
            syncedVersion.set(null);
            refreshCounter.set(refreshCounter.peek() + 1);
          }
        }
      }
    });
  };

  return (
    <section
      class="ui-panel public-consignment-notify"
      aria-label={t("consignment-mm-notify-settings")}
    >
      <h3>{t("consignment-mm-notify-settings")}</h3>
      <Switch fallback={<AsyncState kind="loading" title={t("data-loading")} detail="" />}>
        <Match when={readError()}>
          {(error) => (
            <PrivateReadError
              error={error()}
              retry={() => refreshCounter.set(refreshCounter.peek() + 1)}
            />
          )}
        </Match>
        <Match when={current()}>
          {(pref) => (
            <>
              <p class="ui-panel__note" role="status">
                {t(
                  pref().global_enabled
                    ? "consignment-mm-notify-global-on"
                    : "consignment-mm-notify-global-off",
                )}
              </p>
              <Show when={feedback()}>
                {(error) => (
                  <Notice tone="danger">
                    {error().code === "version_conflict"
                      ? t("consignment-notify-version-conflict")
                      : consignmentErrorMessage(error())}
                  </Notice>
                )}
              </Show>
              <Show when={savedNotice()}>
                <Notice tone="info">{t("consignment-mm-notify-saved")}</Notice>
              </Show>
              <Show when={pending()}>
                <PendingRetryPanel
                  busy={busy()}
                  label={t("data-retry")}
                  buttonClass="ui-button"
                  onRetry={submitSave}
                />
              </Show>
              <form
                class="public-consignment-account__form"
                onSubmit={(event) => {
                  event.preventDefault();
                  submitSave();
                }}
              >
                <label class="ui-check" for="mm-notify-offers">
                  <input
                    id="mm-notify-offers"
                    type="checkbox"
                    checked={offers()}
                    disabled={busy() || pending() !== null || stale()}
                    onChange={(event) => offers.set(event.currentTarget.checked)}
                  />
                  <span>{t("consignment-mm-notify-offers")}</span>
                </label>
                <label class="ui-check" for="mm-notify-comments">
                  <input
                    id="mm-notify-comments"
                    type="checkbox"
                    checked={comments()}
                    disabled={busy() || pending() !== null || stale()}
                    onChange={(event) => comments.set(event.currentTarget.checked)}
                  />
                  <span>{t("consignment-mm-notify-comments")}</span>
                </label>
                <label class="ui-check" for="mm-notify-sales">
                  <input
                    id="mm-notify-sales"
                    type="checkbox"
                    checked={sales()}
                    disabled={busy() || pending() !== null || stale()}
                    onChange={(event) => sales.set(event.currentTarget.checked)}
                  />
                  <span>{t("consignment-mm-notify-sales")}</span>
                </label>
                <button
                  class="ui-button ui-button--primary"
                  type="submit"
                  disabled={busy() || !props.canUse() || pending() !== null || stale()}
                >
                  {t("consignment-mm-notify-save")}
                </button>
              </form>
            </>
          )}
        </Match>
      </Switch>
    </section>
  );
}
