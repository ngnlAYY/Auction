// Admin 损失案件页：按 position 查看案件与全部人工结果，追加复核中或已办结。
// 本页只记录状态与说明，没有付款、退款或发行能力；未知写只能原样重试。

import type {
  AdminLossCase,
  AdminLossOutcome,
  LossCaseOutcomeKind,
  LossCaseOutcomeReceipt,
  LossCaseState,
} from "@auction/contracts/dto/admin/consignment/loss";
import { ConsignmentUuidSchema } from "@auction/contracts/dto/public/consignment/scalar";
import { createCell } from "@auction/web-shared/reactive/cell";
import type { RoutePageProps } from "@auction/web-shared/router";
import { rustTrim } from "@auction/web-shared/text";
import { KvRow } from "@auction/web-shared/ui/components/kv";
import { PageHeader } from "@auction/web-shared/ui/components/page-header";
import { Time } from "@auction/web-shared/ui/components/time";
import { t } from "@auction/web-shared/ui/i18n";
import type { JSX } from "@solidjs/web";
import { For, Match, Show, Switch, untrack } from "solid-js";
import { is } from "valibot";

import { delistReasonError } from "../../api/consignment/delist";
import { fetchAdminLossCase, prepareAdminLossOutcome } from "../../api/consignment/loss";
import { adminSessionWritesAllowed } from "../../api/session";
import { useAdminSessionHost } from "../auth/shell";
import { FieldMessage } from "../fields";
import { PendingCommandPanel } from "../pending/panel";
import { advanceCommandReload, createCommandReload, usePendingCommands } from "../pending/sources";
import { byRouteParam, RecordBody, useRecordRead } from "../record";
import { useFocusField } from "../validation";
import { consignmentErrorMessage } from "./presentation";

const STATE_KEYS = {
  opened: "consignment-loss-state-opened",
  reviewing: "consignment-loss-state-reviewing",
  closed: "consignment-loss-state-closed",
} satisfies Record<LossCaseState, string>;

type Feedback =
  | { readonly kind: "error"; readonly code: string }
  | { readonly kind: "recorded"; readonly receipt: LossCaseOutcomeReceipt };

/** 路由页内切换 position 时卸载旧案件、草稿和回执。 */
export function lossCasePage(props: RoutePageProps): JSX.Element {
  return byRouteParam(
    () => props.params.position_id ?? "",
    (id) => <LossCase untrackedId={id} />,
  );
}

function LossCase(props: { readonly untrackedId: string }): JSX.Element {
  const host = useAdminSessionHost();
  const positionId = untrack(() => props.untrackedId);
  const refresh = createCommandReload();
  const entity = `loss-case:${positionId}`;
  const commands = usePendingCommands(refresh, (candidate) => candidate === entity);
  const feedback = createCell<Feedback | null>(null);
  const preparing = createCell(false);
  const outcome = createCell<LossCaseOutcomeKind>("reviewing");
  const basisId = createCell("");
  const note = createCell("");
  const problem = createCell<"basis" | "required" | "invalid" | null>(null);
  const focusField = useFocusField();
  const record = useRecordRead(refresh, (signal) => fetchAdminLossCase(host, positionId, signal));
  const canSubmit = (): boolean =>
    record.value() !== null &&
    record.value()?.state !== "closed" &&
    adminSessionWritesAllowed(host) &&
    !commands.contains(entity) &&
    !commands.anyBusy() &&
    !preparing();

  const submit = async (event: SubmitEvent): Promise<void> => {
    event.preventDefault();
    const current = record.value();
    if (current === null || !canSubmit()) return;
    // 不变量 1、6、7：先校验依据与说明；提交后正文只保留在会话宿主固定的命令里。
    const basis = rustTrim(basisId.peek());
    if (!is(ConsignmentUuidSchema, basis)) {
      problem.set("basis");
      focusField("loss-basis");
      return;
    }
    const explanation = note.peek();
    const noteProblem = delistReasonError(explanation);
    problem.set(noteProblem);
    if (noteProblem !== null) {
      focusField("loss-note");
      return;
    }

    preparing.set(true);
    feedback.set(null);
    try {
      const operation = prepareAdminLossOutcome(host, positionId, {
        caseId: current.case_id,
        expectedCaseVersion: current.case_version,
        outcome: outcome.peek(),
        basisId: basis,
        privateNote: explanation,
      });
      const submitted = commands.submit(
        entity,
        t("consignment-loss-record"),
        operation,
        (receipt) => {
          feedback.set({ kind: "recorded", receipt });
          advanceCommandReload(refresh);
        },
        (code) => {
          // 版本落后由会话宿主了结命令后推进读取世代，页面重读后按新版本重新确认。
          if (!commands.contains(entity)) feedback.set({ kind: "error", code });
        },
      );
      if (submitted) {
        basisId.set("");
        note.set("");
      }
    } finally {
      preparing.set(false);
    }
  };

  return (
    <section class="ui-page" aria-labelledby="admin-loss-title">
      <PageHeader
        title={t("consignment-loss-title")}
        headingId="admin-loss-title"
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
      <p>{t("consignment-loss-no-money")}</p>
      <Show when={feedback()}>{(notice) => <FeedbackPanel feedback={notice()} />}</Show>
      <PendingCommandPanel owner={commands} />
      <RecordBody
        read={record}
        loading={t("consignment-loading")}
        message={consignmentErrorMessage}
        back={{ label: t("consignment-admin-title"), href: "/consignment" }}
        onRetry={() => advanceCommandReload(refresh)}
      >
        {(current) => (
          <>
            <CaseSummary current={current()} />
            <OutcomeList current={current()} />
            <Show
              when={current().state !== "closed"}
              fallback={<p role="status">{t("consignment-loss-closed-note")}</p>}
            >
              <form class="admin-consignment-actions__form" novalidate onSubmit={submit}>
                <h2>{t("consignment-loss-record")}</h2>
                <label for="loss-outcome">{t("consignment-loss-outcome-field")}</label>
                <select
                  class="ui-input ui-input--select"
                  id="loss-outcome"
                  value={outcome()}
                  onChange={(event) =>
                    outcome.set(event.currentTarget.value === "closed" ? "closed" : "reviewing")
                  }
                >
                  <option value="reviewing">{t(STATE_KEYS.reviewing)}</option>
                  <option value="closed">{t(STATE_KEYS.closed)}</option>
                </select>
                <label for="loss-basis">{t("consignment-loss-basis-field")}</label>
                <input
                  class="ui-input"
                  id="loss-basis"
                  type="text"
                  autocomplete="off"
                  spellcheck={false}
                  value={basisId()}
                  aria-invalid={problem() === "basis" ? "true" : "false"}
                  aria-describedby={problem() === "basis" ? "loss-form-error" : undefined}
                  onInput={(event) => {
                    basisId.set(event.currentTarget.value);
                    problem.set(null);
                  }}
                />
                <label for="loss-note">{t("consignment-loss-note-field")}</label>
                <textarea
                  class="ui-input"
                  id="loss-note"
                  required
                  autocomplete="off"
                  spellcheck={false}
                  rows={2}
                  value={note()}
                  aria-invalid={
                    problem() === "required" || problem() === "invalid" ? "true" : "false"
                  }
                  aria-describedby={
                    problem() === "required" || problem() === "invalid"
                      ? "loss-form-error"
                      : undefined
                  }
                  onInput={(event) => {
                    note.set(event.currentTarget.value);
                    problem.set(null);
                  }}
                />
                <FieldMessage id="loss-form-error" message={problemMessage(problem())} />
                <button class="ui-button ui-button--primary" type="submit" disabled={!canSubmit()}>
                  {t("consignment-loss-submit")}
                </button>
              </form>
            </Show>
          </>
        )}
      </RecordBody>
    </section>
  );
}

function lossErrorMessage(code: string): string {
  return code === "stale_version" ? t("consignment-loss-stale") : consignmentErrorMessage(code);
}

function problemMessage(reason: "basis" | "required" | "invalid" | null): string | null {
  if (reason === null) return null;
  if (reason === "basis") return t("consignment-loss-basis-invalid");
  return reason === "required"
    ? t("consignment-reason-required")
    : consignmentErrorMessage("invalid_reason");
}

function CaseSummary(props: { readonly current: AdminLossCase }): JSX.Element {
  return (
    <dl class="ui-kv">
      <Fact label="consignment-loss-case-id" value={props.current.case_id} code />
      <Fact label="consignment-loss-state" value={t(STATE_KEYS[props.current.state])} />
      <Fact label="consignment-loss-version" value={String(props.current.case_version)} />
      <Fact label="consignment-loss-generation" value={String(props.current.generation)} />
      <Fact label="consignment-loss-proof-source" value={props.current.proof_source_kind} />
      <Fact label="consignment-loss-proof-digest" value={props.current.proof_digest} code />
      <Fact label="consignment-loss-listing" value={props.current.listing_id} code />
      <Fact label="consignment-loss-seller" value={props.current.seller_user_id} code />
    </dl>
  );
}

function Fact(props: {
  readonly label: string;
  readonly value: string;
  readonly code?: boolean;
}): JSX.Element {
  return (
    <KvRow term={t(props.label)}>
      {props.code === true ? <code>{props.value}</code> : props.value}
    </KvRow>
  );
}

function OutcomeList(props: { readonly current: AdminLossCase }): JSX.Element {
  return (
    <section aria-labelledby="admin-loss-outcomes">
      <h2 id="admin-loss-outcomes">{t("consignment-loss-outcomes")}</h2>
      <ul>
        <For each={props.current.outcomes} keyed={(item) => item.outcome_id}>
          {(item) => <OutcomeRow item={item()} />}
        </For>
      </ul>
    </section>
  );
}

function OutcomeRow(props: { readonly item: AdminLossOutcome }): JSX.Element {
  return (
    <li>
      <span>{String(props.item.case_version)}</span>{" "}
      <span>{t(STATE_KEYS[props.item.state])}</span>{" "}
      <Time value={props.item.occurred_at} />
      <Show when={props.item.basis_id}>
        {(basis) => (
          <span>
            {t("consignment-loss-basis-field")} <code>{basis()}</code>
          </span>
        )}
      </Show>
      <Show when={props.item.private_note}>{(text) => <p>{text()}</p>}</Show>
    </li>
  );
}

function FeedbackPanel(props: { readonly feedback: Feedback }): JSX.Element {
  return (
    <Switch>
      <Match when={props.feedback.kind === "error" && props.feedback}>
        {(failure) => (
          <FieldMessage message={lossErrorMessage((failure() as { readonly code: string }).code)} />
        )}
      </Match>
      <Match when={props.feedback.kind === "recorded" && props.feedback}>
        {(done) => (
          <p class="ui-field-message" role="status">
            {t("consignment-loss-recorded", {
              version: String(
                (done() as { readonly receipt: LossCaseOutcomeReceipt }).receipt.case_version,
              ),
            })}
          </p>
        )}
      </Match>
    </Switch>
  );
}
