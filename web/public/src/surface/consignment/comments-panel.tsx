// 寄售挂单的公开问答与卖家回复只追加留言面板；按问答线程分组，支持未登录访客查看与留言。

import type { ListingCommentDto } from "@auction/contracts/dto/public/consignment";
import { createUuidV4 } from "@auction/web-shared/platform/uuid";
import { createCell } from "@auction/web-shared/reactive/cell";
import { createValueMemo } from "@auction/web-shared/reactive/memo";
import { createTaskResource } from "@auction/web-shared/reactive/resource";
import { createTaskScope } from "@auction/web-shared/reactive/tasks";
import { AsyncState } from "@auction/web-shared/ui/components/async-state";
import { badgeClass } from "@auction/web-shared/ui/components/badge";
import { Notice } from "@auction/web-shared/ui/components/notice";
import { Time } from "@auction/web-shared/ui/components/time";
import { t } from "@auction/web-shared/ui/i18n";
import type { JSX } from "@solidjs/web";
import { For, Match, Show, Switch } from "solid-js";

import {
  createListingComment,
  fetchListingComments,
  interactionWriteRejected,
} from "../../api/consignment-interaction";
import {
  CONSIGNMENT_NOTE_MAX_BYTES,
  normalizeCommentGuestName,
  normalizeSafeNote,
} from "../../api/consignment-note";
import type { ConsignmentPrivateError } from "../../api/consignment-private";
import { consignmentErrorMessage, PrivateReadError } from "./private-page";
import { NoteField } from "./registration-controls";

interface CommentThread {
  readonly threadId: string;
  readonly buyerUserId: string | null;
  readonly buyerName: string | null;
  readonly buyerVerified: boolean;
  readonly items: readonly ListingCommentDto[];
}

interface PendingComment {
  readonly commandId: string;
  readonly targetThreadId: string | null;
  readonly body: string;
  readonly guestName: string | null | undefined;
}

function groupThreads(comments: readonly ListingCommentDto[]): readonly CommentThread[] {
  const byThread = new Map<
    string,
    {
      buyerUserId: string | null;
      buyerName: string | null;
      buyerVerified: boolean;
      items: ListingCommentDto[];
    }
  >();
  for (const entry of comments) {
    const bucket = byThread.get(entry.thread_id);
    if (bucket === undefined) {
      byThread.set(entry.thread_id, {
        buyerUserId: entry.buyer_user_id,
        buyerName: entry.buyer_name,
        buyerVerified: entry.buyer_verified,
        items: [entry],
      });
    } else {
      bucket.items.push(entry);
    }
  }
  return Array.from(byThread.entries(), ([threadId, value]) => ({
    threadId,
    buyerUserId: value.buyerUserId,
    buyerName: value.buyerName,
    buyerVerified: value.buyerVerified,
    items: value.items,
  }));
}

/** 挂单公开问答与卖家回复面板；匿名直售挂单不挂载本组件。 */
export function ListingCommentsPanel(props: {
  readonly userId: string | null;
  readonly listingId: string;
  readonly canPost: boolean;
  readonly isSeller?: boolean;
  readonly canUse: () => boolean;
}): JSX.Element {
  const version = createCell(0);
  const comments = createTaskResource(
    () => (props.canUse() ? ([props.listingId, props.userId, version()] as const) : null),
    async (requested, context) =>
      requested === null ? null : fetchListingComments(requested[1], requested[0], context.signal),
  );
  const tasks = createTaskScope();
  const busy = createCell(false);
  const feedback = createCell<ConsignmentPrivateError | null>(null);
  const pending = createCell<PendingComment | null>(null);
  const drafts = createCell<Readonly<Record<string, string>>>({});
  const guestNameDraft = createCell("");

  const list = () => {
    const res = comments();
    return res?.ok ? res.value.comments : null;
  };
  const readError = () => {
    const res = comments();
    return res?.ok === false ? res.error : null;
  };
  const threads = createValueMemo(() => {
    const rows = list();
    return rows === null ? [] : groupThreads(rows);
  });
  const inferredSeller = () => {
    if (props.isSeller !== undefined) return props.isSeller;
    if (props.userId === null) return false;
    return (
      list()?.some(
        (item) => item.author_role === "seller" && item.author_user_id === props.userId,
      ) ?? false
    );
  };

  const draftFor = (key: string): string => drafts()[key] ?? "";
  const setDraft = (key: string, value: string) => {
    drafts.set({ ...drafts(), [key]: value });
  };

  const send = (targetThreadId: string | null, draftKey: string) => {
    if (!props.canUse() || busy.peek() || !tasks.alive()) return;
    let frozen = pending.peek();
    if (frozen === null) {
      const normalized = normalizeSafeNote(draftFor(draftKey), CONSIGNMENT_NOTE_MAX_BYTES);
      if (!normalized.ok || normalized.value === null) return;
      let normalizedGuest: string | null | undefined;
      if (props.userId === null) {
        const guestRes = normalizeCommentGuestName(guestNameDraft.peek());
        if (!guestRes.ok) return;
        normalizedGuest = guestRes.value;
      }
      frozen = {
        commandId: createUuidV4(),
        targetThreadId,
        body: normalized.value,
        guestName: normalizedGuest,
      };
      pending.set(frozen);
    }
    const active = frozen;
    busy.set(true);
    feedback.set(null);
    tasks.spawn(async (context) => {
      const res = await createListingComment(
        props.userId,
        props.listingId,
        {
          command_id: active.commandId,
          body: active.body,
          ...(active.targetThreadId !== null ? { target_thread_id: active.targetThreadId } : {}),
          ...(props.userId === null && active.guestName !== null && active.guestName !== undefined
            ? { guest_name: active.guestName }
            : {}),
        },
        context.signal,
      );
      if (!context.alive()) return;
      busy.set(false);
      if (res.ok) {
        pending.set(null);
        setDraft(draftKey, "");
        version.set(version.peek() + 1);
      } else {
        feedback.set(res.error);
        if (interactionWriteRejected(res.error)) pending.set(null);
      }
    });
  };

  const authorBadgeKey = (entry: ListingCommentDto): string => {
    if (entry.author_role === "seller") return "consignment-role-seller";
    return entry.author_verified ? "consignment-role-buyer" : "consignment-comment-unverified";
  };

  return (
    <section
      class="ui-panel ui-panel--raised public-consignment-comments"
      aria-label={t("consignment-comments-section")}
    >
      <h3>{t("consignment-comments-section")}</h3>
      <Show when={feedback()}>
        {(error) => <Notice tone="danger">{consignmentErrorMessage(error())}</Notice>}
      </Show>
      <Show when={pending()}>
        {(frozen) => (
          <div
            class="ui-panel ui-panel--status-warn public-consignment-account__pending"
            role="status"
          >
            <p>{t("consignment-pending")}</p>
            <button
              class="ui-button"
              type="button"
              disabled={busy()}
              onClick={() => send(frozen().targetThreadId, frozen().targetThreadId ?? "buyer")}
            >
              {t("data-retry")}
            </button>
          </div>
        )}
      </Show>
      <Switch fallback={<AsyncState kind="loading" title={t("data-loading")} detail="" />}>
        <Match when={readError()}>
          {(error) => (
            <PrivateReadError error={error()} retry={() => version.set(version.peek() + 1)} />
          )}
        </Match>
        <Match when={list() !== null}>
          <Show
            when={threads().length > 0}
            fallback={
              <AsyncState kind="empty" variant="embedded" title={t("consignment-comments-empty")} />
            }
          >
            <For each={threads()} keyed={(thread) => thread.threadId}>
              {(thread) => {
                const replyValue = () => draftFor(thread().threadId);
                const replyInvalid = () => {
                  const res = normalizeSafeNote(replyValue(), CONSIGNMENT_NOTE_MAX_BYTES);
                  return !res.ok || res.value === null;
                };
                const threadActorName = () =>
                  thread().buyerName ?? t("consignment-comment-guest-anonymous");
                return (
                  <article class="ui-panel ui-panel--raised public-consignment-comments__thread">
                    <div class="public-consignment-comments__author-row">
                      <h4>{t("consignment-comment-thread-title", { buyer: threadActorName() })}</h4>
                      <Show when={!thread().buyerVerified}>
                        <span class={badgeClass("neutral")}>
                          {t("consignment-comment-unverified")}
                        </span>
                      </Show>
                    </div>
                    {/* biome-ignore lint/a11y/noRedundantRoles: list-style:none 保持列表语义 */}
                    <ul class="public-consignment-comments__messages" role="list">
                      <For each={thread().items} keyed={(entry) => entry.comment_id}>
                        {(entry) => (
                          <li class="ui-panel ui-panel--raised public-consignment-comments__message">
                            <div class="public-consignment-comments__author-row">
                              <strong>
                                {entry().author_name ?? t("consignment-comment-guest-anonymous")}
                              </strong>
                              <span class={badgeClass("neutral")}>
                                {t(authorBadgeKey(entry()))}
                              </span>
                              <Time value={entry().created_at} />
                            </div>
                            <p class="public-consignment-note__body">{entry().body}</p>
                          </li>
                        )}
                      </For>
                    </ul>
                    <Show when={inferredSeller() && props.canPost && pending() === null}>
                      <form
                        class="public-consignment-account__form public-consignment-comments__form"
                        onSubmit={(event) => {
                          event.preventDefault();
                          send(thread().threadId, thread().threadId);
                        }}
                      >
                        <NoteField
                          id={`comment-reply-${props.listingId}-${thread().threadId}`}
                          label={t("consignment-comment-reply-label")}
                          value={replyValue()}
                          onInput={(value) => setDraft(thread().threadId, value)}
                        />
                        <button
                          class="ui-button ui-button--primary"
                          type="submit"
                          disabled={busy() || !props.canUse() || replyInvalid()}
                        >
                          {t("consignment-comment-reply-submit")}
                        </button>
                      </form>
                    </Show>
                  </article>
                );
              }}
            </For>
          </Show>
          <Show when={!inferredSeller() && props.canPost && pending() === null}>
            <BuyerCommentForm
              listingId={props.listingId}
              isAnonymous={props.userId === null}
              guestName={guestNameDraft()}
              draft={draftFor("buyer")}
              busy={busy()}
              canUse={props.canUse()}
              onGuestNameInput={(value) => guestNameDraft.set(value)}
              onInput={(value) => setDraft("buyer", value)}
              onSubmit={() => send(null, "buyer")}
            />
          </Show>
        </Match>
      </Switch>
    </section>
  );
}

function BuyerCommentForm(props: {
  readonly listingId: string;
  readonly isAnonymous: boolean;
  readonly guestName: string;
  readonly draft: string;
  readonly busy: boolean;
  readonly canUse: boolean;
  readonly onGuestNameInput: (value: string) => void;
  readonly onInput: (value: string) => void;
  readonly onSubmit: () => void;
}): JSX.Element {
  const guestErrorId = () => `comment-guest-${props.listingId}-error`;
  const guestInvalid = () => props.isAnonymous && !normalizeCommentGuestName(props.guestName).ok;
  const invalid = () => {
    const res = normalizeSafeNote(props.draft, CONSIGNMENT_NOTE_MAX_BYTES);
    return !res.ok || res.value === null || guestInvalid();
  };
  return (
    <form
      class="public-consignment-account__form public-consignment-comments__form"
      onSubmit={(event) => {
        event.preventDefault();
        props.onSubmit();
      }}
    >
      <Show when={props.isAnonymous}>
        <div class="public-consignment-comments__guest-field">
          <label class="public-consignment-note__label" for={`comment-guest-${props.listingId}`}>
            {t("consignment-comment-guest-name-label")}
          </label>
          <input
            id={`comment-guest-${props.listingId}`}
            type="text"
            class="ui-input public-consignment-comments__guest-input"
            aria-invalid={guestInvalid() ? "true" : "false"}
            aria-describedby={guestInvalid() ? guestErrorId() : undefined}
            value={props.guestName}
            placeholder={t("consignment-comment-guest-name-placeholder")}
            onInput={(event) => props.onGuestNameInput(event.currentTarget.value)}
          />
          <Show when={guestInvalid()}>
            <p id={guestErrorId()} class="ui-field__error" role="alert">
              {t("consignment-invalid-note")}
            </p>
          </Show>
        </div>
      </Show>
      <NoteField
        id={`comment-new-${props.listingId}`}
        label={t("consignment-comment-body-label")}
        value={props.draft}
        onInput={props.onInput}
      />
      <button
        class="ui-button ui-button--primary"
        type="submit"
        disabled={props.busy || !props.canUse || invalid()}
      >
        {t("consignment-comment-submit")}
      </button>
    </form>
  );
}
