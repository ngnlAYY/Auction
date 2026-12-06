// 寄售挂单的买卖双方只追加私密留言面板；按买家线程分组，卖家可见全部线程。

import type { ListingCommentDto } from "@auction/contracts/dto/public/consignment";
import { createUuidV4 } from "@auction/web-shared/platform/uuid";
import { createCell } from "@auction/web-shared/reactive/cell";
import { createValueMemo } from "@auction/web-shared/reactive/memo";
import { createTaskResource } from "@auction/web-shared/reactive/resource";
import { createTaskScope } from "@auction/web-shared/reactive/tasks";
import { AsyncState } from "@auction/web-shared/ui/components/async-state";
import { Time } from "@auction/web-shared/ui/components/time";
import { t } from "@auction/web-shared/ui/i18n";
import type { JSX } from "@solidjs/web";
import { For, Match, Show, Switch } from "solid-js";

import {
  createListingComment,
  fetchListingComments,
  interactionWriteRejected,
} from "../../api/consignment-interaction";
import { CONSIGNMENT_NOTE_MAX_BYTES, normalizeSafeNote } from "../../api/consignment-note";
import type { ConsignmentPrivateError } from "../../api/consignment-private";
import { consignmentErrorMessage, PrivateReadError } from "./private-page";
import { NoteField } from "./registration-controls";

interface CommentThread {
  readonly buyerUserId: string;
  readonly buyerName: string;
  readonly items: readonly ListingCommentDto[];
}

interface PendingComment {
  readonly commandId: string;
  readonly targetBuyerUserId: string | null;
  readonly body: string;
}

function groupThreads(comments: readonly ListingCommentDto[]): readonly CommentThread[] {
  const byBuyer = new Map<string, { buyerName: string; items: ListingCommentDto[] }>();
  for (const entry of comments) {
    const bucket = byBuyer.get(entry.buyer_user_id);
    if (bucket === undefined) {
      byBuyer.set(entry.buyer_user_id, { buyerName: entry.buyer_name, items: [entry] });
    } else {
      bucket.items.push(entry);
    }
  }
  return Array.from(byBuyer.entries(), ([buyerUserId, value]) => ({
    buyerUserId,
    buyerName: value.buyerName,
    items: value.items,
  }));
}

/** 买卖双方按线程私密交流的留言区；匿名非寄售挂单不挂载本组件。 */
export function ListingCommentsPanel(props: {
  readonly userId: string;
  readonly listingId: string;
  readonly canPost: boolean;
  readonly isSeller?: boolean;
  readonly canUse: () => boolean;
}): JSX.Element {
  const version = createCell(0);
  const comments = createTaskResource(
    () => (props.canUse() ? ([props.listingId, version()] as const) : null),
    async (requested, context) =>
      requested === null ? null : fetchListingComments(props.userId, requested[0], context.signal),
  );
  const tasks = createTaskScope();
  const busy = createCell(false);
  const feedback = createCell<ConsignmentPrivateError | null>(null);
  const pending = createCell<PendingComment | null>(null);
  const drafts = createCell<Readonly<Record<string, string>>>({});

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
    return (
      list()?.some(
        (item) =>
          (item.author_role === "seller" && item.author_user_id === props.userId) ||
          item.buyer_user_id !== props.userId,
      ) ?? false
    );
  };

  const draftFor = (key: string): string => drafts()[key] ?? "";
  const setDraft = (key: string, value: string) => {
    drafts.set({ ...drafts(), [key]: value });
  };

  const send = (targetBuyerUserId: string | null, draftKey: string) => {
    if (!props.canUse() || busy.peek() || !tasks.alive()) return;
    let frozen = pending.peek();
    if (frozen === null) {
      const normalized = normalizeSafeNote(draftFor(draftKey), CONSIGNMENT_NOTE_MAX_BYTES);
      if (!normalized.ok || normalized.value === null) return;
      frozen = { commandId: createUuidV4(), targetBuyerUserId, body: normalized.value };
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
          ...(active.targetBuyerUserId !== null
            ? { target_buyer_user_id: active.targetBuyerUserId }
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

  return (
    <section class="public-consignment-comments" aria-label={t("consignment-comments-section")}>
      <h3>{t("consignment-comments-section")}</h3>
      <Show when={feedback()}>
        {(error) => (
          <p class="public-consignment-register__error" role="alert">
            {consignmentErrorMessage(error())}
          </p>
        )}
      </Show>
      <Show when={pending()}>
        {(frozen) => (
          <div class="public-consignment-account__pending" role="status">
            <p>{t("consignment-pending")}</p>
            <button
              type="button"
              disabled={busy()}
              onClick={() =>
                send(frozen().targetBuyerUserId, frozen().targetBuyerUserId ?? "buyer")
              }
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
              <p class="public-consignment-comments__empty">{t("consignment-comments-empty")}</p>
            }
          >
            <For each={threads()} keyed={(thread) => thread.buyerUserId}>
              {(thread) => {
                const replyValue = () => draftFor(thread().buyerUserId);
                const replyInvalid = () => {
                  const res = normalizeSafeNote(replyValue(), CONSIGNMENT_NOTE_MAX_BYTES);
                  return !res.ok || res.value === null;
                };
                return (
                  <article class="public-consignment-comments__thread">
                    <Show when={inferredSeller()}>
                      <h4>
                        {t("consignment-comment-thread-title", { buyer: thread().buyerName })}
                      </h4>
                    </Show>
                    {/* biome-ignore lint/a11y/noRedundantRoles: list-style:none 保持列表语义 */}
                    <ul class="public-consignment-comments__messages" role="list">
                      <For each={thread().items} keyed={(entry) => entry.comment_id}>
                        {(entry) => (
                          <li class="public-consignment-comments__message">
                            <div class="public-consignment-comments__author-row">
                              <strong>{entry().author_name}</strong>
                              <span class="public-consignment-badge">
                                {t(
                                  entry().author_role === "seller"
                                    ? "consignment-role-seller"
                                    : "consignment-role-buyer",
                                )}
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
                          send(thread().buyerUserId, thread().buyerUserId);
                        }}
                      >
                        <NoteField
                          id={`comment-reply-${props.listingId}-${thread().buyerUserId}`}
                          value={replyValue()}
                          onInput={(value) => setDraft(thread().buyerUserId, value)}
                        />
                        <button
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
              draft={draftFor("buyer")}
              busy={busy()}
              canUse={props.canUse()}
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
  readonly draft: string;
  readonly busy: boolean;
  readonly canUse: boolean;
  readonly onInput: (value: string) => void;
  readonly onSubmit: () => void;
}): JSX.Element {
  const invalid = () => {
    const res = normalizeSafeNote(props.draft, CONSIGNMENT_NOTE_MAX_BYTES);
    return !res.ok || res.value === null;
  };
  return (
    <form
      class="public-consignment-account__form public-consignment-comments__form"
      onSubmit={(event) => {
        event.preventDefault();
        props.onSubmit();
      }}
    >
      <NoteField
        id={`comment-new-${props.listingId}`}
        value={props.draft}
        onInput={props.onInput}
      />
      <button type="submit" disabled={props.busy || !props.canUse || invalid()}>
        {t("consignment-comment-submit")}
      </button>
    </form>
  );
}
