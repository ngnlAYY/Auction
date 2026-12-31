// 本人寄件指引页：none/active 两态、复制预约码、签发与过期刷新。

import type { DepositInstructions } from "@auction/contracts/dto/public/consignment/deposit";
import type { OwnedListingV2 } from "@auction/contracts/dto/public/consignment/listing-v2";
import { useConditionalSecondTick } from "@auction/web-shared/platform/clock";
import { type Cell, createCell } from "@auction/web-shared/reactive/cell";
import { createValueMemo } from "@auction/web-shared/reactive/memo";
import { ok, type Result } from "@auction/web-shared/result";
import type { RoutePageProps } from "@auction/web-shared/router";
import { AsyncState } from "@auction/web-shared/ui/components/async-state";
import { KvRow } from "@auction/web-shared/ui/components/kv";
import { Notice } from "@auction/web-shared/ui/components/notice";
import { Time } from "@auction/web-shared/ui/components/time";
import { t } from "@auction/web-shared/ui/i18n";
import type { JSX } from "@solidjs/web";
import { createEffect, Match, Show, Switch } from "solid-js";
import { estimatedNow } from "../../api/clock";
import { fetchDepositInstructions } from "../../api/consignment-deposit";
import { fetchOwnedConsignmentListingV2 } from "../../api/consignment-owned-v2";
import type { ConsignmentPrivateError } from "../../api/consignment-private";
import { consignmentWorldLabel } from "./filters";
import { type ConsignmentIntent, useConsignmentPending } from "./pending";
import { PendingCommand } from "./pending-view";
import {
  consignmentErrorMessage,
  listingNotFoundTarget,
  listingSubpageBack,
  OwnedListingPage,
  PrivateReadError,
} from "./private-page";
import { useConsignmentRefresh } from "./refresh";
import { createResultResource } from "./result-resource";

type CopyStatus = "copied" | "copied-bot" | "copied-subject" | "failed" | null;

interface Loaded {
  readonly listing: OwnedListingV2;
  readonly instructions: DepositInstructions;
}

/** 路由 `/consignment/me/{listing_id}/deposit-instructions`：本人寄件指引。 */
export function DepositInstructionsPage(props: RoutePageProps): JSX.Element {
  return (
    <OwnedListingPage
      params={props.params}
      title={t("consignment-deposit-instructions")}
      back={listingSubpageBack}
    >
      {(userId, listingId, canUse) => (
        <Instructions userId={userId} listingId={listingId} canUse={canUse} />
      )}
    </OwnedListingPage>
  );
}

function Instructions(props: {
  readonly userId: string;
  readonly listingId: string;
  readonly canUse: () => boolean;
}): JSX.Element {
  const read = createResultResource(
    props.canUse,
    async (authorized, signal): Promise<Result<Loaded, ConsignmentPrivateError> | null> => {
      if (!authorized) return null;
      const listing = await fetchOwnedConsignmentListingV2(props.userId, props.listingId, signal);
      if (!listing.ok) return listing;
      const instructions = await fetchDepositInstructions(props.userId, props.listingId, signal);
      if (!instructions.ok) return instructions;
      return ok({ listing: listing.value, instructions: instructions.value });
    },
  );
  const feedback = createCell<ConsignmentPrivateError | null>(null);
  const copy = createCell<CopyStatus>(null);
  const pending = useConsignmentPending(props.canUse, (result, record) => {
    if (record.operation === "register" || record.listing_id !== props.listingId) return;
    if (result.ok) {
      feedback.set(null);
      copy.set(null);
      read.reload();
      return;
    }
    feedback.set(result.error);
    if (result.error.code === "stale_version" || result.error.code === "listing_not_active") {
      read.reload();
    }
  });
  const relevantPending = () => {
    const record = pending.record();
    return (
      record !== null && record.operation !== "register" && record.listing_id === props.listingId
    );
  };
  // 读到不同的预约码后，先前的复制提示不再指向屏幕上的内容。
  const activeCode = createValueMemo(() => {
    const instructions = read.value()?.instructions;
    return instructions?.state === "active" ? instructions.body : null;
  });
  createEffect(activeCode, () => copy.set(null));
  useConsignmentRefresh(
    () => props.canUse() && (read.value() !== null || relevantPending()),
    () => {
      if (!props.canUse()) return;
      read.restart();
      if (relevantPending() && !pending.missing()) pending.check();
    },
  );
  const submitReservation = () => {
    const current = read.value();
    if (
      current === null ||
      !current.listing.allowed_actions.includes("issue_reservation") ||
      pending.blocked() ||
      !props.canUse()
    ) {
      return;
    }
    feedback.set(null);
    copy.set(null);
    pending.submit({
      operation: "issue_reservation",
      listing_id: props.listingId,
      expected_version: current.listing.version,
    } satisfies ConsignmentIntent);
  };

  return (
    <>
      <PendingCommand pending={pending} canUse={props.canUse()} listingId={props.listingId} />
      <Show when={feedback()}>
        {(error) => <Notice tone="danger">{depositErrorMessage(error())}</Notice>}
      </Show>
      <Switch fallback={<AsyncState kind="loading" title={t("data-loading")} detail="" />}>
        <Match when={read.error()}>
          {(error) => (
            <PrivateReadError
              error={error()}
              retry={read.restart}
              notFound={listingNotFoundTarget()}
            />
          )}
        </Match>
        <Match when={read.value()}>
          {(current) => (
            <section class="ui-panel public-consignment-account__detail">
              <InstructionBody
                instructions={current().instructions}
                canIssue={current().listing.allowed_actions.includes("issue_reservation")}
                disabled={!props.canUse() || pending.blocked()}
                copyDisabled={!props.canUse() || relevantPending()}
                copy={copy}
                onIssue={submitReservation}
                onRefresh={read.reload}
              />
            </section>
          )}
        </Match>
      </Switch>
    </>
  );
}

function InstructionBody(props: {
  readonly instructions: DepositInstructions;
  readonly canIssue: boolean;
  readonly disabled: boolean;
  /** 复制是本地操作：只在失去授权或本挂单有未决命令时停用。 */
  readonly copyDisabled: boolean;
  readonly copy: Cell<CopyStatus>;
  readonly onIssue: () => void;
  readonly onRefresh: () => void;
}): JSX.Element {
  const active = () => (props.instructions.state === "active" ? props.instructions : null);
  const writeClipboard = async (
    field: "code" | "bot" | "subject",
    status: Exclude<CopyStatus, "failed" | null>,
  ) => {
    const current = active();
    if (current === null) return;
    const text = field === "code" ? current.body : field === "bot" ? current.bot : current.subject;
    try {
      await navigator.clipboard.writeText(text);
      props.copy.set(status);
    } catch {
      props.copy.set("failed");
    }
  };

  return (
    <Switch>
      <Match when={props.instructions.state === "none"}>
        <h2>{t("consignment-deposit-none")}</h2>
        <p>{t("consignment-deposit-not-sent")}</p>
        <Show when={props.canIssue}>
          <button
            class="ui-button ui-button--primary"
            type="button"
            disabled={props.disabled}
            onClick={props.onIssue}
          >
            {t("consignment-deposit-issue")}
          </button>
        </Show>
      </Match>
      <Match when={active()}>
        {(current) => (
          <ActiveInstructions
            instructions={current()}
            canIssue={props.canIssue}
            disabled={props.disabled}
            copyDisabled={props.copyDisabled}
            copy={props.copy}
            onCopyCode={() => void writeClipboard("code", "copied")}
            onCopyBot={() => void writeClipboard("bot", "copied-bot")}
            onCopySubject={() => void writeClipboard("subject", "copied-subject")}
            onIssue={props.onIssue}
            onRefresh={props.onRefresh}
          />
        )}
      </Match>
    </Switch>
  );
}

function ActiveInstructions(props: {
  readonly instructions: Extract<DepositInstructions, { state: "active" }>;
  readonly canIssue: boolean;
  readonly disabled: boolean;
  readonly copyDisabled: boolean;
  readonly copy: Cell<CopyStatus>;
  readonly onCopyCode: () => void;
  readonly onCopyBot: () => void;
  readonly onCopySubject: () => void;
  readonly onIssue: () => void;
  readonly onRefresh: () => void;
}): JSX.Element {
  const expiresAt = () => Date.parse(props.instructions.expires_at);
  const expired = createCell(!Number.isFinite(expiresAt()) || expiresAt() <= estimatedNow());
  const tick = useConditionalSecondTick(() => !expired());
  createEffect(
    () => {
      tick();
      const deadline = expiresAt();
      return !Number.isFinite(deadline) || deadline <= estimatedNow();
    },
    (isExpired) => {
      if (expired.peek() !== isExpired) {
        expired.set(isExpired);
      }
    },
  );
  return (
    <>
      <h2>{t("consignment-deposit-active-title")}</h2>
      <Show
        when={!expired()}
        fallback={
          <>
            <Notice tone="danger">{t("consignment-deposit-expired")}</Notice>
            <button class="ui-button" type="button" onClick={props.onRefresh}>
              {t("consignment-deposit-refresh")}
            </button>
          </>
        }
      >
        <dl class="ui-kv">
          <KvRow term={t("consignment-deposit-world")}>
            {consignmentWorldLabel(props.instructions.world)}
          </KvRow>
          <KvRow term={t("consignment-deposit-bot")}>{props.instructions.bot}</KvRow>
          <KvRow term={t("consignment-deposit-subject")}>
            <code>{props.instructions.subject}</code>
          </KvRow>
          <KvRow term={t("consignment-deposit-body")}>
            <code class="public-consignment-account__code">{props.instructions.body}</code>
          </KvRow>
          <KvRow term={t("consignment-deposit-expires")}>
            <Time value={props.instructions.expires_at} />
          </KvRow>
        </dl>
        <p>{t("consignment-deposit-body-hint")}</p>
        <p>{t("consignment-deposit-not-sent")}</p>
        <div class="public-consignment-account__actions">
          <button
            class="ui-button"
            type="button"
            disabled={props.copyDisabled}
            onClick={props.onCopyCode}
          >
            {t("consignment-deposit-copy")}
          </button>
          <button
            class="ui-button"
            type="button"
            disabled={props.copyDisabled}
            onClick={props.onCopyBot}
          >
            {t("consignment-deposit-copy-bot")}
          </button>
          <button
            class="ui-button"
            type="button"
            disabled={props.copyDisabled}
            onClick={props.onCopySubject}
          >
            {t("consignment-deposit-copy-subject")}
          </button>
          <Show when={props.canIssue}>
            <button
              class="ui-button ui-button--primary"
              type="button"
              disabled={props.disabled}
              onClick={props.onIssue}
            >
              {t("consignment-deposit-reissue")}
            </button>
          </Show>
          <button class="ui-button" type="button" onClick={props.onRefresh}>
            {t("consignment-deposit-refresh")}
          </button>
        </div>
        <Show when={props.copy()}>
          {(status) => (
            <Notice tone={status() === "failed" ? "danger" : "success"}>
              {status() === "copied"
                ? t("consignment-deposit-copied")
                : status() === "copied-bot"
                  ? t("consignment-deposit-copied-bot")
                  : status() === "copied-subject"
                    ? t("consignment-deposit-copied-subject")
                    : t("consignment-deposit-copy-failed")}
            </Notice>
          )}
        </Show>
      </Show>
    </>
  );
}

function depositErrorMessage(error: ConsignmentPrivateError): string {
  switch (error.code) {
    case "invalid_request":
      return t("consignment-deposit-invalid-request");
    case "mail_unavailable":
      return t("consignment-deposit-mail-unavailable");
    case "participant_ineligible":
      return t("consignment-deposit-participant-ineligible");
    case "bot_party":
      return t("consignment-deposit-bot-party");
    case "season_closed":
      return t("consignment-deposit-season-closed");
    case "action_not_allowed":
      return t("consignment-deposit-action-not-allowed");
    case "consignment_disabled":
      return t("consignment-disabled");
    default:
      return consignmentErrorMessage(error);
  }
}
