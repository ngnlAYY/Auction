// Public 反馈页：玩家提交问题或建议。
// 提交是带 command_id 的写命令：结果未知时锁定表单，只允许原样重试原命令或显式放弃后换新命令。

import type {
  PublicFeedbackCategory,
  PublicFeedbackPolicyResponse,
  PublicSubmitFeedbackRequest,
} from "@auction/contracts/dto/public/feedback";
import { createUuidV4 } from "@auction/web-shared/platform/uuid";
import { createCell } from "@auction/web-shared/reactive/cell";
import { createValueMemo } from "@auction/web-shared/reactive/memo";
import { createTaskResource } from "@auction/web-shared/reactive/resource";
import { createTaskScope } from "@auction/web-shared/reactive/tasks";
import { Link } from "@auction/web-shared/router";
import { AsyncState } from "@auction/web-shared/ui/components/async-state";
import { Notice } from "@auction/web-shared/ui/components/notice";
import { PageHeader } from "@auction/web-shared/ui/components/page-header";
import { t } from "@auction/web-shared/ui/i18n";
import type { JSX } from "@solidjs/web";
import { flush, Match, Show, Switch, useContext } from "solid-js";

import { fetchFeedbackPolicy, submitFeedback } from "../../api/feedback";
import { PublicSessionResourceContext } from "..";
import { useContentLoading } from "../loading";
import { loginHrefForCurrentLocation } from "../session";
import {
  codePointCount,
  feedbackBodyIssue,
  feedbackGuestNameIssue,
  normalizeFeedbackBody,
  normalizeGuestName,
} from "./input";
import {
  FEEDBACK_EDITING,
  type FeedbackFailure,
  type FeedbackSubmission,
  type PendingFeedback,
  settleFeedbackSubmission,
} from "./submission";

const BODY_ID = "feedback-body";
const GUEST_ID = "feedback-guest-name";
const STATUS_ID = "feedback-status";

/** 当前访问者：会话未就绪、读取失败、访客或已登录账号。 */
type Viewer =
  | { readonly kind: "pending" }
  | { readonly kind: "error" }
  | { readonly kind: "anonymous" }
  | { readonly kind: "user"; readonly userId: string };

/** 反馈页入口：先读受理说明与会话，再决定显示表单、需要登录或暂不可用。 */
export function page(): JSX.Element {
  const session = useContext(PublicSessionResourceContext);
  const generation = createCell(0);
  const policy = createTaskResource(
    () => generation(),
    async (_requested, context) => {
      const result = await fetchFeedbackPolicy(context.signal);
      return context.alive() ? result : { ok: false as const, error: "network_error" };
    },
  );
  const viewer = createValueMemo((): Viewer => {
    const snapshot = session();
    if (snapshot === undefined) {
      return { kind: "pending" };
    }
    if (!snapshot.ok) {
      return { kind: "error" };
    }
    const identity = snapshot.value;
    return identity?.authenticated === true
      ? { kind: "user", userId: identity.user_id }
      : { kind: "anonymous" };
  });
  useContentLoading(() => policy() === undefined || viewer().kind === "pending");
  const retry = (): void => {
    generation.set(Math.min(generation.peek() + 1, Number.MAX_SAFE_INTEGER));
    if (viewer().kind === "error") {
      session.restart();
    }
  };
  const userId = createValueMemo((): string | null => {
    const current = viewer();
    return current.kind === "user" ? current.userId : null;
  });
  const loaded = createValueMemo(() => {
    const result = policy();
    return result?.ok === true ? result.value : null;
  });

  return (
    <section class="ui-page ui-page--form" aria-label={t("page-feedback-title")}>
      <PageHeader title={t("page-feedback-title")} lede={t("feedback-lede")} />
      <Show when={policy() !== undefined && viewer().kind !== "pending"}>
        <Switch>
          <Match when={loaded() === null || viewer().kind === "error"}>
            <AsyncState
              kind="error"
              title={t("feedback-unavailable")}
              detail={t("feedback-unavailable-note")}
              retry={{ label: t("data-retry"), onRetry: retry }}
            />
          </Match>
          <Match when={viewer().kind === "anonymous" && loaded()?.anonymous_enabled === false}>
            <AsyncState kind="idle" title={t("feedback-login-required")}>
              <div class="ui-async-state__actions">
                <Link class="ui-button ui-button--primary" href={loginHrefForCurrentLocation()}>
                  {t("account-login-cta")}
                </Link>
              </div>
            </AsyncState>
          </Match>
          <Match when={loaded()}>
            {(policyValue) => <FeedbackForm policy={policyValue()} userId={userId()} />}
          </Match>
        </Switch>
      </Show>
    </section>
  );
}

/** 失败提示文案；只按分类选择，不展示服务端正文。 */
function failureMessage(failure: FeedbackFailure): string {
  switch (failure.kind) {
    case "unauthenticated":
      return t("feedback-error-login");
    case "invalid":
      return t("feedback-error-invalid");
    case "conflict":
      return t("feedback-error-conflict");
    case "rate_limited": {
      const seconds = failure.retryAfterSeconds;
      return seconds === null
        ? t("feedback-error-rate-limited")
        : t("feedback-error-rate-limited-wait", {
            minutes: String(Math.max(1, Math.ceil(seconds / 60))),
          });
    }
    case "rejected":
      return t("feedback-error-rejected");
  }
}

/** 反馈表单。`userId` 为 null 表示访客；访客才有称呼输入。 */
function FeedbackForm(props: {
  readonly policy: PublicFeedbackPolicyResponse;
  readonly userId: string | null;
}): JSX.Element {
  const tasks = createTaskScope();
  const category = createCell<PublicFeedbackCategory>("problem");
  const body = createCell("");
  const guestName = createCell("");
  const submission = createCell<FeedbackSubmission>(FEEDBACK_EDITING);
  let bodyInput: HTMLTextAreaElement | undefined;

  const normalizedBody = createValueMemo(() => normalizeFeedbackBody(body()));
  const characters = createValueMemo(() => codePointCount(normalizedBody()));
  const bodyIssue = createValueMemo(() =>
    feedbackBodyIssue(normalizedBody(), props.policy.max_body_chars),
  );
  const normalizedGuest = createValueMemo(() => normalizeGuestName(guestName()));
  const guestIssue = createValueMemo(() =>
    props.userId === null
      ? feedbackGuestNameIssue(normalizedGuest(), props.policy.max_guest_name_bytes)
      : null,
  );
  const state = () => submission();
  const editing = () => state().kind === "editing";
  const canSubmit = () => editing() && bodyIssue() === null && guestIssue() === null;
  const failure = () => {
    const current = state();
    return current.kind === "editing" ? current.failure : null;
  };

  // 发送一份已冻结的命令；重试传入的是原对象，不重新读取表单。
  const send = (pending: PendingFeedback): void => {
    submission.set({ kind: "sending", pending });
    tasks.spawn(async (context) => {
      const result = await submitFeedback(pending.userId, pending.request, context.signal);
      if (!context.alive()) {
        return;
      }
      submission.set(settleFeedbackSubmission(pending, result));
    });
  };
  const submit = (event: Event): void => {
    event.preventDefault();
    const current = submission.peek();
    if (current.kind === "unknown") {
      send(current.pending);
      return;
    }
    if (current.kind !== "editing" || !canSubmit()) {
      return;
    }
    const request: PublicSubmitFeedbackRequest = {
      command_id: createUuidV4(),
      category: category.peek(),
      body: normalizedBody(),
      ...(props.userId === null && normalizedGuest() !== ""
        ? { guest_name: normalizedGuest() }
        : {}),
    };
    send({ userId: props.userId, request });
  };
  // 放弃未知结果的命令：保留输入文本，之后的提交使用新的 command_id。
  const abandon = (): void => {
    submission.set(FEEDBACK_EDITING);
    flush();
    bodyInput?.focus();
  };
  const another = (): void => {
    body.set("");
    guestName.set("");
    submission.set(FEEDBACK_EDITING);
    flush();
    bodyInput?.focus();
  };

  return (
    <>
      <Show when={state().kind === "accepted"}>
        <Notice
          tone="success"
          title={t("feedback-received-title")}
          actions={
            <button class="ui-button" type="button" onClick={another}>
              {t("feedback-another")}
            </button>
          }
        >
          {t("feedback-received-note")}
        </Notice>
      </Show>
      {/* 受理后隐藏而不卸载表单，“再写一条”才能把焦点放回原输入框。 */}
      <div hidden={state().kind === "accepted"}>
        <form
          class="ui-page"
          aria-busy={state().kind === "sending" ? "true" : "false"}
          novalidate
          onSubmit={submit}
        >
          <fieldset class="ui-fieldset" disabled={!editing()}>
            <legend>{t("feedback-category-legend")}</legend>
            <label class="ui-check">
              <input
                type="radio"
                name="feedback-category"
                value="problem"
                checked={category() === "problem"}
                onChange={() => category.set("problem")}
              />
              {t("feedback-category-problem")}
            </label>
            <label class="ui-check">
              <input
                type="radio"
                name="feedback-category"
                value="suggestion"
                checked={category() === "suggestion"}
                onChange={() => category.set("suggestion")}
              />
              {t("feedback-category-suggestion")}
            </label>
          </fieldset>
          <div class="ui-field">
            <label class="ui-field__label" for={BODY_ID}>
              {t("feedback-body-label")}
              <span class="ui-field__required" aria-hidden="true">
                *
              </span>
            </label>
            <textarea
              id={BODY_ID}
              ref={(element) => {
                bodyInput = element;
              }}
              class="ui-input"
              rows={8}
              required
              aria-required="true"
              disabled={!editing()}
              aria-invalid={
                bodyIssue() === "too_long" || bodyIssue() === "invalid_chars" ? "true" : "false"
              }
              aria-describedby={`${BODY_ID}-hint ${BODY_ID}-counter${
                bodyIssue() === "too_long" || bodyIssue() === "invalid_chars"
                  ? ` ${BODY_ID}-error`
                  : ""
              }`}
              value={body()}
              onInput={(event) => body.set(event.currentTarget.value)}
            />
            <p id={`${BODY_ID}-hint`} class="ui-field__hint">
              {t("feedback-body-hint")}
            </p>
            <p id={`${BODY_ID}-counter`} class="ui-field__hint">
              {t("feedback-body-counter", {
                count: String(characters()),
                max: String(props.policy.max_body_chars),
              })}
            </p>
            <Show when={bodyIssue() === "too_long"}>
              <p id={`${BODY_ID}-error`} class="ui-field__error" role="alert">
                {t("feedback-body-error-too-long", { max: String(props.policy.max_body_chars) })}
              </p>
            </Show>
            <Show when={bodyIssue() === "invalid_chars"}>
              <p id={`${BODY_ID}-error`} class="ui-field__error" role="alert">
                {t("feedback-body-error-invalid")}
              </p>
            </Show>
          </div>
          <Show when={props.userId === null}>
            <div class="ui-field">
              <label class="ui-field__label" for={GUEST_ID}>
                {t("feedback-guest-label")}
              </label>
              <input
                id={GUEST_ID}
                class="ui-input"
                type="text"
                autocomplete="off"
                disabled={!editing()}
                aria-invalid={guestIssue() === null ? "false" : "true"}
                aria-describedby={`${GUEST_ID}-hint${guestIssue() === null ? "" : ` ${GUEST_ID}-error`}`}
                value={guestName()}
                onInput={(event) => guestName.set(event.currentTarget.value)}
              />
              <p id={`${GUEST_ID}-hint`} class="ui-field__hint">
                {t("feedback-guest-hint")}
              </p>
              <Show when={guestIssue() !== null}>
                <p id={`${GUEST_ID}-error`} class="ui-field__error" role="alert">
                  {t("feedback-guest-error-invalid", {
                    max: String(props.policy.max_guest_name_bytes),
                  })}
                </p>
              </Show>
            </div>
          </Show>
          <div id={STATUS_ID} aria-live="polite" aria-atomic="true">
            <Show when={state().kind === "sending"}>
              <p>{t("feedback-sending")}</p>
            </Show>
          </div>
          <Show when={failure()}>
            {(current) => (
              <Notice
                tone="danger"
                actions={
                  current().kind === "unauthenticated" ? (
                    <Link class="ui-button" href={loginHrefForCurrentLocation()}>
                      {t("account-login-cta")}
                    </Link>
                  ) : undefined
                }
              >
                {failureMessage(current())}
              </Notice>
            )}
          </Show>
          <Show when={state().kind === "unknown"}>
            <Notice tone="warning" title={t("feedback-unknown-title")}>
              {t("feedback-unknown-note")}
            </Notice>
          </Show>
          <div class="ui-async-state__actions">
            <Show
              when={state().kind === "unknown"}
              fallback={
                <button
                  class="ui-button ui-button--primary"
                  type="submit"
                  disabled={!canSubmit()}
                  aria-describedby={STATUS_ID}
                >
                  {state().kind === "sending" ? t("feedback-sending") : t("feedback-submit")}
                </button>
              }
            >
              <button class="ui-button ui-button--primary" type="submit">
                {t("feedback-retry-same")}
              </button>
              <button class="ui-button" type="button" onClick={abandon}>
                {t("feedback-abandon")}
              </button>
            </Show>
          </div>
        </form>
      </div>
    </>
  );
}
