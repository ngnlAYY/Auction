// Admin 隔离详情：观察列表、重检、六种解除分支回执与安全错误。

import type {
  QuarantineDecisionKind,
  QuarantineDetail,
  QuarantineObservation,
  QuarantineRecheckReceipt,
  QuarantineReleaseReceipt,
} from "@auction/contracts/dto/admin/consignment/quarantine";
import { createCell } from "@auction/web-shared/reactive/cell";
import type { RoutePageProps } from "@auction/web-shared/router";
import { KvRow } from "@auction/web-shared/ui/components/kv";
import { PageHeader } from "@auction/web-shared/ui/components/page-header";
import { Time } from "@auction/web-shared/ui/components/time";
import { t } from "@auction/web-shared/ui/i18n";
import type { JSX } from "@solidjs/web";
import { createEffect, For, Match, Show, Switch, untrack } from "solid-js";

import {
  fetchAdminQuarantine,
  prepareAdminQuarantineRecheck,
  prepareAdminQuarantineRelease,
} from "../../api/consignment/quarantine";
import { useAdminSessionHost } from "../auth/shell";
import { FieldMessage } from "../fields";
import { PendingCommandPanel } from "../pending/panel";
import { advanceCommandReload, createCommandReload, usePendingCommands } from "../pending/sources";
import { adminWorldLabel } from "../presentation";
import { byRouteParam, RecordBody, useRecordRead } from "../record";
import { consignmentErrorMessage } from "./presentation";
import {
  boolLabel,
  DECISION_KEYS,
  DECISION_KINDS,
  ITEM_KEYS,
  isDecisionKind,
  quarantineErrorMessage,
  REASON_KEYS,
  releaseReceiptFields,
  STATE_KEYS,
} from "./quarantine-labels";

interface Feedback {
  readonly kind: "error" | "recheck" | "release";
  readonly code?: string;
  readonly recheck?: QuarantineRecheckReceipt;
  readonly release?: QuarantineReleaseReceipt;
}

/** 路由页内切换隔离时卸载旧观察、草稿和回执。 */
export function quarantinePage(props: RoutePageProps): JSX.Element {
  return byRouteParam(
    () => props.params.quarantine_id ?? "",
    (id) => <Quarantine untrackedId={id} />,
  );
}

function Quarantine(props: { readonly untrackedId: string }): JSX.Element {
  const host = useAdminSessionHost();
  const quarantineId = untrack(() => props.untrackedId);
  const refresh = createCommandReload();
  const entity = `quarantine:${quarantineId}`;
  const commands = usePendingCommands(refresh, (candidate) => candidate === entity);
  const feedback = createCell<Feedback | null>(null);
  const preparing = createCell(false);
  const record = useRecordRead(refresh, (signal) =>
    fetchAdminQuarantine(host, quarantineId, signal),
  );

  const submitRecheck = async () => {
    const current = record.value();
    if (current === null || preparing() || commands.contains(entity) || commands.anyBusy()) {
      return;
    }
    preparing.set(true);
    feedback.set(null);
    try {
      const operation = await prepareAdminQuarantineRecheck(host, quarantineId, current.version);
      // 准备期间刷新可能已替换投影；旧版本的命令不能覆盖新的权威状态。
      const latest = record.value();
      if (latest === null || latest.version !== current.version) return;
      commands.submit(
        entity,
        t("consignment-quarantine-recheck"),
        operation,
        (receipt) => {
          feedback.set({ kind: "recheck", recheck: receipt });
          advanceCommandReload(refresh);
        },
        (code) => feedback.set({ kind: "error", code }),
      );
    } finally {
      preparing.set(false);
    }
  };

  const submitRelease = async (observationId: string, kind: QuarantineDecisionKind) => {
    const current = record.value();
    if (current === null || preparing() || commands.contains(entity) || commands.anyBusy()) {
      return;
    }
    preparing.set(true);
    feedback.set(null);
    try {
      const operation = await prepareAdminQuarantineRelease(
        host,
        quarantineId,
        current.version,
        observationId,
        kind,
      );
      // 版本或观察在准备期间变化时，旧详情构造的命令不再成立。
      const latest = record.value();
      if (
        latest === null ||
        latest.version !== current.version ||
        !latest.observations.some((item) => item.observation_id === observationId)
      ) {
        return;
      }
      commands.submit(
        entity,
        t("consignment-quarantine-release"),
        operation,
        (receipt) => feedback.set({ kind: "release", release: receipt }),
        (code) => feedback.set({ kind: "error", code }),
      );
    } finally {
      preparing.set(false);
    }
  };

  return (
    <section class="ui-page" aria-labelledby="admin-quarantine-title">
      <PageHeader
        title={t("consignment-quarantine-title")}
        headingId="admin-quarantine-title"
        focusable={true}
        back={{ label: t("consignment-admin-title"), href: "/consignment" }}
        actions={
          <Show when={record.value()}>
            <button type="button" class="ui-button" onClick={() => advanceCommandReload(refresh)}>
              {t("admin-record-refresh")}
            </button>
          </Show>
        }
      />
      <Show when={feedback()}>{(notice) => <FeedbackPanel feedback={notice()} />}</Show>
      <PendingCommandPanel owner={commands} />
      <RecordBody
        read={record}
        loading={t("consignment-loading")}
        message={(code) => quarantineErrorMessage(code, consignmentErrorMessage)}
        back={{ label: t("consignment-admin-title"), href: "/consignment" }}
        onRetry={() => advanceCommandReload(refresh)}
      >
        {(current) => (
          <>
            <QuarantineSummary detail={current()} />
            <ObservationList detail={current()} />
            <QuarantineActions
              detail={current()}
              disabled={preparing() || commands.contains(entity) || commands.anyBusy()}
              onRecheck={submitRecheck}
              onRelease={submitRelease}
            />
          </>
        )}
      </RecordBody>
    </section>
  );
}

function QuarantineSummary(props: { readonly detail: QuarantineDetail }): JSX.Element {
  return (
    <dl class="ui-kv">
      <KvRow term={t("consignment-quarantine-id")}><code>{props.detail.quarantine_id}</code></KvRow>
      <KvRow term={t("consignment-quarantine-state")}>{t(STATE_KEYS[props.detail.state])}</KvRow>
      <KvRow term={t("consignment-quarantine-reason")}>{t(REASON_KEYS[props.detail.reason])}</KvRow>
      <KvRow term={t("consignment-quarantine-world")}>{adminWorldLabel(props.detail.world)}</KvRow>
      <KvRow term={t("consignment-quarantine-mid")}><code>{props.detail.external_mid}</code></KvRow>
    </dl>
  );
}

function ObservationList(props: { readonly detail: QuarantineDetail }): JSX.Element {
  return (
    <section aria-labelledby="admin-quarantine-observations">
      <h2 id="admin-quarantine-observations">{t("consignment-quarantine-observations")}</h2>
      <Show when={props.detail.observation_total > props.detail.observations.length}>
        <p role="status">
          {t("consignment-quarantine-observation-total", {
            count: String(props.detail.observations.length),
            total: String(props.detail.observation_total),
          })}
        </p>
      </Show>
      <ul>
        <For each={props.detail.observations} keyed={(item) => item.observation_id}>
          {(observation) => <Observation observation={observation()} />}
        </For>
      </ul>
    </section>
  );
}

function Observation(props: { readonly observation: QuarantineObservation }): JSX.Element {
  return (
    <li>
      <dl class="ui-kv">
        <KvRow term={t("consignment-quarantine-observation")}>
          <code>{props.observation.observation_id}</code>
        </KvRow>
        <KvRow term={t("consignment-quarantine-observed-at")}>
          <Time value={props.observation.observed_at} />
        </KvRow>
        <KvRow term={t("consignment-quarantine-parser")}>{props.observation.parser_version}</KvRow>
        <KvRow term={t("consignment-quarantine-digest")}>
          <code>{props.observation.digest}</code>
        </KvRow>
        <KvRow term={t("consignment-quarantine-attachments")}>
          {props.observation.attachment_count}
        </KvRow>
        <KvRow term={t("consignment-quarantine-returnable")}>
          {boolLabel(props.observation.returnable)}
        </KvRow>
        <KvRow term={t("consignment-quarantine-takeable")}>
          {boolLabel(props.observation.takeable)}
        </KvRow>
        <KvRow term={t("consignment-quarantine-credits")}>
          {props.observation.credits ?? t("value-empty")}
        </KvRow>
        <KvRow term={t("consignment-quarantine-cod")}>
          {props.observation.cod ?? t("value-empty")}
        </KvRow>
      </dl>
      <ul>
        <For each={props.observation.items} keyed={(item) => item.ordinal}>
          {(item) => (
            <li>
              <span>{t(ITEM_KEYS[item().kind])}</span>
              <span>{item().external_equipment_id ?? item().amount ?? t("value-empty")}</span>
            </li>
          )}
        </For>
      </ul>
    </li>
  );
}

function QuarantineActions(props: {
  readonly detail: QuarantineDetail;
  readonly disabled: boolean;
  readonly onRecheck: () => void;
  readonly onRelease: (observationId: string, kind: QuarantineDecisionKind) => void;
}): JSX.Element {
  const observation = createCell(props.detail.observations[0]?.observation_id ?? "");
  const kind = createCell<QuarantineDecisionKind>("accept");
  // 详情刷新后旧观察可能已不在列表；回落到首个观察，避免用旧 ID 配新版本提交。
  createEffect(
    () => props.detail.observations,
    (observations) => {
      if (!observations.some((item) => item.observation_id === observation.peek())) {
        observation.set(observations[0]?.observation_id ?? "");
      }
    },
  );
  const allowedRecheck = () => props.detail.allowed_actions.includes("recheck");
  const allowedRelease = () => props.detail.allowed_actions.includes("release");
  return (
    <section class="admin-consignment-actions" aria-labelledby="admin-quarantine-actions">
      <h2 id="admin-quarantine-actions">{t("consignment-quarantine-actions")}</h2>
      <Show when={allowedRecheck()}>
        <button class="ui-button" type="button" disabled={props.disabled} onClick={props.onRecheck}>
          {t("consignment-quarantine-recheck")}
        </button>
      </Show>
      <Show when={allowedRelease()}>
        <form
          class="admin-consignment-actions__form"
          onSubmit={(event) => {
            event.preventDefault();
            const selected = props.detail.observations.find(
              (item) => item.observation_id === observation(),
            );
            if (props.disabled || selected === undefined) return;
            props.onRelease(selected.observation_id, kind());
          }}
        >
          <label>
            {t("consignment-quarantine-release-observation")}
            <select
              class="ui-input ui-input--select"
              value={observation()}
              onChange={(event) => observation.set(event.currentTarget.value)}
            >
              <For each={props.detail.observations} keyed={(item) => item.observation_id}>
                {(item) => (
                  <option value={item().observation_id}>
                    {item().observation_id} · {item().observed_at}
                  </option>
                )}
              </For>
            </select>
          </label>
          <label>
            {t("consignment-quarantine-release-kind")}
            <select
              class="ui-input ui-input--select"
              value={kind()}
              onChange={(event) => {
                const value = event.currentTarget.value;
                if (isDecisionKind(value)) kind.set(value);
              }}
            >
              <For each={DECISION_KINDS} keyed={(value) => value}>
                {(value) => <option value={value()}>{t(DECISION_KEYS[value()])}</option>}
              </For>
            </select>
          </label>
          <button class="ui-button" type="submit" disabled={props.disabled}>
            {t("consignment-quarantine-release")}
          </button>
        </form>
      </Show>
    </section>
  );
}

function FeedbackPanel(props: { readonly feedback: Feedback }): JSX.Element {
  return (
    <Switch>
      <Match when={props.feedback.kind === "error"}>
        <FieldMessage
          message={quarantineErrorMessage(
            props.feedback.code ?? "unknown_error",
            consignmentErrorMessage,
          )}
        />
      </Match>
      <Match when={props.feedback.recheck}>
        {(receipt) => (
          <p role="status">
            {t("consignment-quarantine-recheck-queued", { work_id: receipt().work_id })}
          </p>
        )}
      </Match>
      <Match when={props.feedback.release}>
        {(receipt) => <ReleaseReceiptPanel receipt={receipt()} />}
      </Match>
    </Switch>
  );
}

function ReleaseReceiptPanel(props: { readonly receipt: QuarantineReleaseReceipt }): JSX.Element {
  return (
    <section aria-label={t("consignment-quarantine-release-result")}>
      <p role="status">{t("consignment-quarantine-released")}</p>
      <dl class="ui-kv">
        <KvRow term={t("consignment-quarantine-release-result")}>
          {t(DECISION_KEYS[props.receipt.decision_kind])}
        </KvRow>
        <KvRow term={t("consignment-quarantine-release-id")}>
          <code>{props.receipt.release_id}</code>
        </KvRow>
        <KvRow term={t("consignment-quarantine-decision-id")}>
          <code>{props.receipt.decision_id}</code>
        </KvRow>
        <Show when={props.receipt.decision_kind === "accept"}>
          <KvRow term={t("consignment-quarantine-release-accept")}>
            <For
              each={props.receipt.decision_kind === "accept" ? props.receipt.listing_changes : []}
              keyed={(listing) => listing.listing_id}
            >
              {(listing) => (
                <p>
                  <code>{listing().listing_id}</code> · {listing().listing_version} ·{" "}
                  {listing().state}
                </p>
              )}
            </For>
          </KvRow>
        </Show>
        <For each={releaseReceiptFields(props.receipt)} keyed={(field) => field.labelKey}>
          {(field) => (
            <KvRow term={t(field().labelKey)}>
              {field().code ? <code>{field().value}</code> : field().value}
            </KvRow>
          )}
        </For>
      </dl>
    </section>
  );
}
