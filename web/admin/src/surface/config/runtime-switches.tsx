// 运行时开关卡片：展示数据库意图与本进程实际值，并提供外部访问暂停控制。

import type { RuntimeSwitchListResponse } from "@auction/contracts/dto/admin/runtime-switches";
import { sleep } from "@auction/web-shared/platform/timer";
import { createPageVisibility } from "@auction/web-shared/platform/visibility";
import { type Cell, createCell } from "@auction/web-shared/reactive/cell";
import { createTaskResource } from "@auction/web-shared/reactive/resource";
import { err } from "@auction/web-shared/result";
import { formatOneDecimal } from "@auction/web-shared/text";
import { AsyncState } from "@auction/web-shared/ui/components/async-state";
import { Notice } from "@auction/web-shared/ui/components/notice";
import { t } from "@auction/web-shared/ui/i18n";
import type { JSX } from "@solidjs/web";
import { For, Match, onSettled, Show, Switch } from "solid-js";
import {
  fetchRuntimeSwitches,
  prepareExternalAccessPauseOnce,
  submitExternalAccessPause,
} from "../../api/runtime-switches";
import type { AdminSessionHost } from "../../api/session";
import { useAdminSessionHost } from "../auth/shell";
import { rustJsonText } from "../json";
import type { PendingCommands } from "../pending";
import { PendingCommandPanel } from "../pending/panel";
import { createCommandReload, usePendingCommands } from "../pending/sources";
import { adminApiErrorMessage } from "../presentation";
import {
  CONSIGNMENT_MM_NOTIFY_ENTITY,
  ConsignmentMmNotificationsControl,
  consignmentMmNotificationsState,
  createConsignmentMmNotificationsState,
} from "./consignment-mm-notifications";
import {
  displayTimestamp,
  elapsedSnapshotMillis,
  formatTimestamp,
  PAUSE_HOURS,
  parsePauseHours,
  pauseExpiry,
  pauseRefreshMillis,
  pauseState,
  readSnapshotClock,
  type SnapshotClock,
} from "./runtime-switches-values";
import {
  createSwitchCommandState,
  SwitchCommandForm,
  type SwitchCommandState,
} from "./switch-command";

const PAUSE_ENTITY = "runtime-switch:external_access_paused";
const PAUSE_REASON_ID = "admin-pause-reason";
/** 浏览器定时器的单次上限；较长期限分片等待。 */
const MAX_TIMER_SLICE_MILLIS = 2_147_483_647;

/** 创建暂停卡片的状态与提交入口；宿主句柄由组件体显式传入。 */
function createPauseControlState(
  host: AdminSessionHost,
  pending: PendingCommands,
): SwitchCommandState {
  return createSwitchCommandState(pending, {
    entity: PAUSE_ENTITY,
    action: (paused) => (paused ? t("admin-pause-start") : t("admin-pause-resume")),
    doneText: () => t("admin-pause-done"),
    execution: (confirmation) => {
      let prepared: ReturnType<typeof prepareExternalAccessPauseOnce> | null = null;
      return async (commandId, signal) => {
        prepared ??= prepareExternalAccessPauseOnce({
          commandId,
          expectedRevision: confirmation.expectedRevision,
          paused: confirmation.target,
          expiresAt:
            confirmation.expiresAt === null ? null : formatTimestamp(confirmation.expiresAt, true),
          reason: confirmation.reason,
        });
        const command = prepared(commandId);
        return command.ok ? submitExternalAccessPause(host, command.value, signal) : command;
      };
    },
  });
}

/** 运行时开关卡片；读取世代与命令世代分开，手动刷新不丢弃确认草稿。 */
export function RuntimeSwitchCard(): JSX.Element {
  const host = useAdminSessionHost();
  const refresh = createCell(0);
  // 只把命令了结后的读取作为新意图的版本围栏；手动刷新期间保留原草稿和确认。
  const commandRefresh = createCommandReload();
  const pending = usePendingCommands(
    commandRefresh,
    (entity) => entity === PAUSE_ENTITY || entity === CONSIGNMENT_MM_NOTIFY_ENTITY,
  );
  const pause = createPauseControlState(host, pending);
  const pauseHours = createCell(2);
  const mmNotify = createConsignmentMmNotificationsState(host, pending);

  const snapshot = createTaskResource(
    () => [refresh(), commandRefresh()] as const,
    async (generation, context) => {
      try {
        const result = await fetchRuntimeSwitches(host, context.signal);
        return { generation, result, receivedAt: readSnapshotClock() };
      } catch {
        return { generation, result: err("network_error"), receivedAt: readSnapshotClock() };
      }
    },
  );

  const visibility = createPageVisibility();
  onSettled(() => {
    visibility.install(() => {
      refresh.set(refresh.peek() + 1);
    });
    return () => visibility.cleanup();
  });

  createTaskResource(
    () => {
      const generation = [refresh(), commandRefresh()] as const;
      const entry = snapshot();
      const delay =
        entry !== undefined &&
        entry.generation[0] === generation[0] &&
        entry.generation[1] === generation[1] &&
        entry.result.ok
          ? pauseRefreshMillis(entry.result.value)
          : null;
      return { generation, delay };
    },
    async ({ generation, delay }, context) => {
      if (delay === null) {
        return;
      }
      if (!context.alive()) {
        return;
      }
      let remaining = delay;
      // CLI 可写入较长的期限，需分片等待以免超出浏览器定时器上限。
      while (remaining > 0) {
        const slice = Math.min(remaining, MAX_TIMER_SLICE_MILLIS);
        if (!(await sleep(slice, context.signal)) || !context.alive()) {
          return;
        }
        remaining -= slice;
      }
      // 定时器仅唤醒读取，由数据库快照确认到期。复核已开始时旧任务不得再次刷新。
      if (refresh.peek() === generation[0] && commandRefresh.peek() === generation[1]) {
        refresh.set(generation[0] + 1);
      }
    },
  );

  const current = () => snapshot();
  const failure = (): { readonly code: string } | null => {
    const entry = current();
    return entry !== undefined && !entry.result.ok ? { code: entry.result.error } : null;
  };
  const loaded = (): {
    readonly generation: readonly [number, number];
    readonly data: RuntimeSwitchListResponse;
    readonly receivedAt: SnapshotClock;
  } | null => {
    const entry = current();
    return entry?.result.ok
      ? { generation: entry.generation, data: entry.result.value, receivedAt: entry.receivedAt }
      : null;
  };

  return (
    <section class="admin-runtime-switches ui-section">
      <h2>{t("admin-switches-title")}</h2>
      <p class="ui-panel__note">{t("admin-switches-note")}</p>
      <button class="ui-button" type="button" onClick={() => refresh.set(refresh.peek() + 1)}>
        {t("admin-switches-refresh")}
      </button>
      <PendingCommandPanel owner={pause.pending} />
      <div role="status">
        <Show when={pause.accepted()}>
          <Notice tone="success">{t("admin-pause-done")}</Notice>
        </Show>
      </div>
      <Switch fallback={<AsyncState kind="loading" title={t("admin-switches-loading")} />}>
        <Match when={failure()}>
          {(failed) => <AsyncState kind="error" title={adminApiErrorMessage(failed().code)} />}
        </Match>
        <Match when={loaded()}>
          {(entry) => {
            const data = () => entry().data;
            const pauseInfo = () => pauseState(data());
            const mmNotifyInfo = () => consignmentMmNotificationsState(data());
            const ageLabel = (): string => {
              const age = data().admin_last_success_age_seconds;
              return age === null ? t("admin-switches-unconfirmed") : `${formatOneDecimal(age)} s`;
            };
            const stale = (): boolean => {
              const age = data().admin_last_success_age_seconds;
              return age === null || age > 10;
            };
            return (
              <>
                <ExternalAccessPauseControl
                  state={pause}
                  revision={pauseInfo().revision}
                  paused={pauseInfo().paused}
                  pausedUntil={pauseInfo().pausedUntil}
                  databaseTime={data().database_time}
                  receivedAt={entry().receivedAt}
                  commandRefresh={commandRefresh}
                  loadedGeneration={entry().generation[1]}
                  hours={pauseHours}
                />
                <Show when={mmNotifyInfo()}>
                  {(info) => (
                    <ConsignmentMmNotificationsControl
                      state={mmNotify}
                      revision={info().revision}
                      enabled={info().enabled}
                      commandRefresh={commandRefresh}
                      loadedGeneration={entry().generation[1]}
                    />
                  )}
                </Show>
                <p>
                  {t("admin-switches-age")}
                  {": "}
                  {ageLabel()}
                </p>
                <Show when={stale()}>
                  <p class="ui-panel__note">{t("admin-switches-stale")}</p>
                </Show>
                <For each={data().database_intent} keyed={(intent) => intent.name}>
                  {(intent) => (
                    <article class="admin-runtime-switches__entry">
                      <h3>{intent().name}</h3>
                      <dl class="admin-runtime-switches__facts">
                        <div>
                          <dt>{t("admin-switches-intent")}</dt>
                          <dd>
                            {intent().operation ?? t("admin-switches-unset")}
                            {" / "}
                            {intent().value === null ? "—" : rustJsonText(intent().value)}
                            {` / r${intent().revision}`}
                          </dd>
                        </div>
                        {/* 没有值的到期、操作者与原因行不占位；有值才显示。 */}
                        <Show when={intent().expires_at !== null}>
                          <div>
                            <dt>{t("admin-switches-expiry")}</dt>
                            <dd>{displayTimestamp(intent().expires_at)}</dd>
                          </div>
                        </Show>
                        <Show when={intent().actor_id !== null || intent().entrypoint !== null}>
                          <div>
                            <dt>{t("admin-switches-actor")}</dt>
                            <dd>
                              {intent().actor_id ?? "—"}
                              {" / "}
                              {intent().entrypoint ?? "—"}
                            </dd>
                          </div>
                        </Show>
                        <Show when={intent().reason !== null}>
                          <div>
                            <dt>{t("common-reason")}</dt>
                            <dd>{intent().reason}</dd>
                          </div>
                        </Show>
                        <For
                          keyed={false}
                          each={data().admin_applied.filter(
                            (value) => value.name === intent().name,
                          )}
                        >
                          {(applied) => (
                            <>
                              <div>
                                <dt>{t("admin-switches-applied")}</dt>
                                <dd>
                                  {rustJsonText(applied().effective_value)}
                                  {` / r${applied().revision}`}
                                </dd>
                              </div>
                              <div>
                                <dt>{t("admin-switches-baseline")}</dt>
                                <dd>{rustJsonText(applied().toml_baseline)}</dd>
                              </div>
                            </>
                          )}
                        </For>
                      </dl>
                    </article>
                  )}
                </For>
              </>
            );
          }}
        </Match>
      </Switch>
    </section>
  );
}

/** 外部访问暂停的现状、时长与确认文案；提交流程与确认框由开关表单承担。 */
function ExternalAccessPauseControl(props: {
  readonly state: SwitchCommandState;
  readonly revision: number;
  readonly paused: boolean;
  readonly pausedUntil: bigint | null;
  /** 当前快照的数据库读取时刻与浏览器收到它时的本机时钟读数。 */
  readonly databaseTime: string;
  readonly receivedAt: SnapshotClock;
  readonly commandRefresh: Cell<number>;
  readonly loadedGeneration: number;
  readonly hours: Cell<number>;
}): JSX.Element {
  const pausedUntilLabel = (): string => {
    if (props.pausedUntil === null) {
      return t("admin-pause-no-expiry");
    }
    return formatTimestamp(props.pausedUntil, false) ?? "";
  };
  const expiryLabel = (expiresAt: bigint | null): string =>
    expiresAt === null ? "" : (formatTimestamp(expiresAt, false) ?? "");

  return (
    <SwitchCommandForm
      state={props.state}
      entity={PAUSE_ENTITY}
      revision={props.revision}
      active={props.paused}
      commandRefresh={props.commandRefresh}
      loadedGeneration={props.loadedGeneration}
      formClass="admin-runtime-pause"
      action="/api/v1/admin/runtime-switches/external-access-paused"
      titleId="admin-runtime-pause-title"
      title={t("admin-pause-title")}
      note={t("admin-pause-note")}
      status={
        <Show when={props.paused} fallback={<p>{t("admin-pause-inactive")}</p>}>
          <p>
            {t("admin-pause-active")}
            {": "}
            {pausedUntilLabel()}
          </p>
        </Show>
      }
      confirmText={(current) => (
        <Show when={current().target} fallback={<p>{t("admin-pause-confirm-resume")}</p>}>
          <p>
            {t("admin-pause-confirm-pause")}
            {": "}
            {expiryLabel(current().expiresAt)}
          </p>
        </Show>
      )}
      fields={
        <Show when={!props.paused}>
          <label class="ui-field">
            <span class="ui-field__label">{t("admin-pause-duration")}</span>
            <select
              class="ui-input ui-input--select"
              name="duration"
              disabled={props.state.pending.contains(PAUSE_ENTITY)}
              value={String(props.hours())}
              onChange={(event) => {
                const selected = parsePauseHours(event.currentTarget.value);
                props.hours.set(selected ?? 2);
              }}
            >
              <For each={PAUSE_HOURS} keyed={false}>
                {(hours) => <option value={String(hours())}>{`${hours()} h`}</option>}
              </For>
            </select>
          </label>
        </Show>
      }
      reasonId={PAUSE_REASON_ID}
      reasonName="reason"
      turnOnTone="danger"
      entryLabel={props.paused ? t("admin-pause-resume") : t("admin-pause-start")}
      expiry={() =>
        props.paused
          ? null
          : (pauseExpiry(
              props.hours(),
              props.databaseTime,
              elapsedSnapshotMillis(props.receivedAt, readSnapshotClock()),
            ) ?? undefined)
      }
    />
  );
}
