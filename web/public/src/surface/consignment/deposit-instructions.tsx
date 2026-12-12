// 本人寄件指引页：none/active 两态、复制预约码、签发与过期刷新。

import type { DepositInstructions } from "@auction/contracts/dto/public/consignment/deposit";
import type { OwnedListingV2 } from "@auction/contracts/dto/public/consignment/listing-v2";
import { useConditionalSecondTick } from "@auction/web-shared/platform/clock";
import { type Cell, createCell } from "@auction/web-shared/reactive/cell";
import { createTaskResource } from "@auction/web-shared/reactive/resource";
import type { RoutePageProps } from "@auction/web-shared/router";
import { AsyncState } from "@auction/web-shared/ui/components/async-state";
import { Notice } from "@auction/web-shared/ui/components/notice";
import { Time } from "@auction/web-shared/ui/components/time";
import { t } from "@auction/web-shared/ui/i18n";
import type { JSX } from "@solidjs/web";
import { createEffect, Match, Show, Switch } from "solid-js";
import { estimatedNow } from "../../api/clock";
import { fetchDepositInstructions } from "../../api/consignment-deposit";
import { fetchOwnedConsignmentListingV2 } from "../../api/consignment-owned-v2";
import { type ConsignmentPrivateError, validConsignmentUuid } from "../../api/consignment-private";
import { consignmentWorldLabel } from "./filters";
import { type ConsignmentIntent, useConsignmentPending } from "./pending";
import { PendingCommand } from "./pending-view";
import {
  consignmentErrorMessage,
  PrivateConsignmentPage,
  PrivateNotFound,
  PrivateReadError,
} from "./private-page";
import { useConsignmentRefresh } from "./refresh";

type CopyStatus = "copied" | "copied-bot" | "copied-subject" | "failed" | null;

interface Loaded {
  readonly listing: OwnedListingV2;
  readonly instructions: DepositInstructions;
}

/** 地址中的挂单 ID 先经规范 UUID 校验；非法值不发起请求。 */
export function DepositInstructionsPage(props: RoutePageProps): JSX.Element {
  const listingId = () => {
    const value = props.params.listing_id ?? "";
    return validConsignmentUuid(value) ? value : null;
  };
  return (
    <PrivateConsignmentPage
      title={t("consignment-deposit-instructions")}
      heading
      back={{
        label: listingId() === null ? t("consignment-mine") : t("consignment-detail"),
        href: listingId() === null ? "/consignment/me" : `/consignment/me/${listingId()}`,
      }}
    >
      {(userId, canUse) => (
        <Show
          when={listingId()}
          keyed
          fallback={
            <PrivateNotFound
              title={t("consignment-not-found")}
              href="/consignment/me"
              label={t("consignment-mine")}
            />
          }
        >
          {(id) => <Instructions userId={userId} listingId={id} canUse={canUse} />}
        </Show>
      )}
    </PrivateConsignmentPage>
  );
}

function Instructions(props: {
  readonly userId: string;
  readonly listingId: string;
  readonly canUse: () => boolean;
}): JSX.Element {
  const read = createTaskResource(props.canUse, async (authorized, context) => {
    if (!authorized) return null;
    const listing = await fetchOwnedConsignmentListingV2(
      props.userId,
      props.listingId,
      context.signal,
    );
    if (!listing.ok) return { ok: false as const, error: listing.error };
    const instructions = await fetchDepositInstructions(
      props.userId,
      props.listingId,
      context.signal,
    );
    if (!instructions.ok) return { ok: false as const, error: instructions.error };
    return {
      ok: true as const,
      value: { listing: listing.value, instructions: instructions.value } satisfies Loaded,
    };
  });
  const feedback = createCell<ConsignmentPrivateError | null>(null);
  const copy = createCell<CopyStatus>(null);
  const pending = useConsignmentPending(props.canUse, (result, record) => {
    if (record.operation === "register" || record.listing_id !== props.listingId) return;
    if (result.ok) {
      feedback.set(null);
      copy.set(null);
      read.clear();
      read.restart();
      return;
    }
    feedback.set(result.error);
    if (result.error.code === "stale_version" || result.error.code === "listing_not_active") {
      read.clear();
      read.restart();
    }
  });
  const loaded = () => {
    const result = read();
    return result?.ok ? result.value : null;
  };
  const failure = () => {
    const result = read();
    return result?.ok === false ? result.error : null;
  };
  const relevantPending = () => {
    const record = pending.record();
    return (
      record !== null && record.operation !== "register" && record.listing_id === props.listingId
    );
  };
  useConsignmentRefresh(
    () => props.canUse() && (loaded() !== null || relevantPending()),
    () => {
      if (!props.canUse()) return;
      read.restart();
      if (relevantPending() && !pending.missing()) pending.check();
    },
  );
  const submitReservation = () => {
    const current = loaded();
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
        <Match when={failure()}>
          {(error) => (
            <PrivateReadError
              error={error()}
              retry={read.restart}
              notFound={{
                title: t("consignment-not-found"),
                href: "/consignment/me",
                label: t("consignment-mine"),
              }}
            />
          )}
        </Match>
        <Match when={loaded()}>
          {(current) => (
            <section class="ui-panel public-consignment-account__detail">
              <InstructionBody
                instructions={current().instructions}
                canIssue={current().listing.allowed_actions.includes("issue_reservation")}
                disabled={!props.canUse() || pending.blocked()}
                copy={copy}
                onIssue={submitReservation}
                onRefresh={() => {
                  read.clear();
                  read.restart();
                }}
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
          <div class="ui-kv__row">
            <dt class="ui-kv__term">{t("consignment-deposit-world")}</dt>
            <dd class="ui-kv__value">{consignmentWorldLabel(props.instructions.world)}</dd>
          </div>
          <div class="ui-kv__row">
            <dt class="ui-kv__term">{t("consignment-deposit-bot")}</dt>
            <dd class="ui-kv__value">{props.instructions.bot}</dd>
          </div>
          <div class="ui-kv__row">
            <dt class="ui-kv__term">{t("consignment-deposit-subject")}</dt>
            <dd class="ui-kv__value">
              <code>{props.instructions.subject}</code>
            </dd>
          </div>
          <div class="ui-kv__row">
            <dt class="ui-kv__term">{t("consignment-deposit-body")}</dt>
            <dd class="ui-kv__value">
              <code class="public-consignment-account__code">{props.instructions.body}</code>
            </dd>
          </div>
          <div class="ui-kv__row">
            <dt class="ui-kv__term">{t("consignment-deposit-expires")}</dt>
            <dd class="ui-kv__value">
              <Time value={props.instructions.expires_at} />
            </dd>
          </div>
        </dl>
        <p>{t("consignment-deposit-not-sent")}</p>
        <div class="public-consignment-account__actions">
          <button
            class="ui-button"
            type="button"
            disabled={props.disabled}
            onClick={props.onCopyCode}
          >
            {t("consignment-deposit-copy")}
          </button>
          <button
            class="ui-button"
            type="button"
            disabled={props.disabled}
            onClick={props.onCopyBot}
          >
            {t("consignment-deposit-copy-bot")}
          </button>
          <button
            class="ui-button"
            type="button"
            disabled={props.disabled}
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
