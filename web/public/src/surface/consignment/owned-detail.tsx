// 本人详情的解析进度、七种安全投影和卖家动作。

import type { LookupProgress } from "@auction/contracts/dto/public/consignment";
import type {
  ListingActionV2,
  OwnedListingV2,
} from "@auction/contracts/dto/public/consignment/listing-v2";
import { createCell } from "@auction/web-shared/reactive/cell";
import { createValueMemo } from "@auction/web-shared/reactive/memo";
import { Link, type RoutePageProps, useRouter } from "@auction/web-shared/router";
import { AsyncState } from "@auction/web-shared/ui/components/async-state";
import { Dialog } from "@auction/web-shared/ui/components/dialog";
import { KvRow } from "@auction/web-shared/ui/components/kv";
import { Notice } from "@auction/web-shared/ui/components/notice";
import { Time } from "@auction/web-shared/ui/components/time";
import { formatCreditAmount, formatCreditAmountFull } from "@auction/web-shared/ui/format";
import { t } from "@auction/web-shared/ui/i18n";
import type { JSX } from "@solidjs/web";
import { createEffect, Show } from "solid-js";

import { fetchOwnedConsignmentListingV2 } from "../../api/consignment-owned-v2";
import type { ConsignmentPrivateError } from "../../api/consignment-private";
import { ListingCommentsPanel } from "./comments-panel";
import { EquipmentPanel } from "./detail";
import { DetailsEditorDialog } from "./details-editor";
import { consignmentWorldLabel } from "./filters";
import {
  listingLookupReasonKey,
  listingModeKey,
  listingReasonKey,
  listingViewKey,
  lossReceiptHref,
  relistConsignmentHref,
} from "./labels";
import { ListingOffersPanel } from "./offer-panel";
import { type ConsignmentIntent, useConsignmentPending } from "./pending";
import { PendingCommand } from "./pending-view";
import {
  consignmentErrorMessage,
  FeeQuote,
  listingNotFoundTarget,
  OwnedListingPage,
  ownedConsignmentHref,
  ownedEquipment,
  PrivateReadError,
} from "./private-page";
import { ListingNote } from "./read-view";
import { useConsignmentRefresh } from "./refresh";
import { listingPrice } from "./registration-input";
import { createResultResource, createRetainedValue } from "./result-resource";

/** 本人详情根据规范挂单 ID 重建读取及确认宿主，路由参数变化立即移除旧投影。 */
export function OwnedDetail(props: RoutePageProps): JSX.Element {
  return (
    <OwnedListingPage params={props.params} title={t("consignment-detail")}>
      {(userId, listingId, canUse) => (
        <Detail userId={userId} listingId={listingId} canUse={canUse} />
      )}
    </OwnedListingPage>
  );
}

function Detail(props: {
  readonly userId: string;
  readonly listingId: string;
  readonly canUse: () => boolean;
}): JSX.Element {
  const router = useRouter();
  const read = createResultResource(
    props.canUse,
    async (authorized, signal) =>
      authorized ? fetchOwnedConsignmentListingV2(props.userId, props.listingId, signal) : null,
    () => props.canUse(),
  );
  // 不变量 1：问答、砍价与资料弹窗的未决命令只在内存中，重读失败或会话待复核时不能随面板卸载；
  // 写入仍按 `canUse` 与本轮读取结果停用。
  const retained = createRetainedValue(
    read,
    () => props.listingId,
    (error) => error.status === 404,
  );
  // 状态已被命令改变或证明过期：撤下旧投影与动作，直到读回新快照。
  const revoked = createCell(false);
  const reload = () => {
    revoked.set(true);
    read.reload();
  };
  createEffect(read.value, (fresh) => {
    if (fresh !== null) revoked.set(false);
  });
  const projection = () => (revoked() ? null : retained());
  const feedback = createCell<ConsignmentPrivateError | null>(null);
  const showInteractions = createCell(false);
  // 已在库件的撤回由服务端直接建撤回代（202 withdrawal_accepted），挂单重读后只显示撤回处理中，
  // 这里另行说明装备将寄回；任何后续结果都会撤下该提示。
  const accepted = createCell(false);
  const pending = useConsignmentPending(props.canUse, (result, record) => {
    if (record.operation !== "register" && record.listing_id !== props.listingId) return;
    accepted.set(result.ok && result.value.disposition === "withdrawal_accepted");
    if (
      result.ok &&
      result.value.disposition === "registered" &&
      result.value.listing_id !== null
    ) {
      router.push(ownedConsignmentHref(result.value.listing_id));
      return;
    }
    feedback.set(result.ok ? null : result.error);
    // 不变量 6：版本或状态冲突后立即撤下旧动作，等新快照后重新确认。
    if (
      result.ok ||
      result.error.code === "stale_version" ||
      result.error.code === "listing_not_active"
    ) {
      reload();
    }
  });
  const relevantPending = () => {
    const record = pending.record();
    return (
      record !== null && (record.operation === "register" || record.listing_id === props.listingId)
    );
  };
  useConsignmentRefresh(
    () => props.canUse() && (retained()?.view.kind === "resolving" || relevantPending()),
    () => {
      if (!props.canUse()) return;
      read.restart();
      if (relevantPending() && !pending.missing()) pending.check();
    },
  );

  return (
    <>
      <PendingCommand pending={pending} canUse={props.canUse()} listingId={props.listingId} />
      <Show when={feedback()}>
        {(error) => <Notice tone="danger">{consignmentErrorMessage(error())}</Notice>}
      </Show>
      <Show when={accepted()}>
        <Notice tone="success">{t("consignment-withdrawal-accepted")}</Notice>
      </Show>
      <Show when={read.error()}>
        {(error) => (
          <PrivateReadError
            error={error()}
            retry={read.restart}
            notFound={listingNotFoundTarget()}
          />
        )}
      </Show>
      <Show when={projection()}>{(listing) => <ListingProjection listing={listing()} />}</Show>
      <Show when={projection() === null && read.error() === null}>
        <AsyncState kind="loading" title={t("data-loading")} detail="" />
      </Show>
      <Show when={retained()}>
        {(listing) => (
          <>
            <SellerActions
              userId={props.userId}
              canUse={props.canUse}
              listing={listing()}
              revoked={revoked()}
              disabled={
                !props.canUse() ||
                pending.blocked() ||
                read.state() !== "ready" ||
                read.value() === null
              }
              submit={(input) => {
                const submitted = pending.submit(input);
                if (submitted) {
                  feedback.set(null);
                  accepted.set(false);
                }
                return submitted;
              }}
              refresh={() => {
                feedback.set({ code: "stale_version", status: 409 });
                reload();
              }}
              onDetailsUpdated={reload}
            />
            <Show when={offersOpen(listing()) || depositPending(listing())}>
              <div class="public-consignment-account__interactions">
                <button
                  type="button"
                  class="public-consignment-account__disclosure"
                  aria-controls="consignment-owned-interactions"
                  aria-expanded={showInteractions() ? "true" : "false"}
                  onClick={() => showInteractions.set(!showInteractions.peek())}
                >
                  {t(
                    offersOpen(listing())
                      ? "consignment-interactions-toggle"
                      : "consignment-comments-section",
                  )}
                </button>
                <Show when={showInteractions()}>
                  <div
                    id="consignment-owned-interactions"
                    class="public-consignment-account__interactions-body"
                  >
                    <Show when={offersOpen(listing())}>
                      <ListingOffersPanel
                        userId={props.userId}
                        listingId={listing().listing_id}
                        listingPrice={listing().price}
                        allowOffers={listing().allow_offers}
                        canCreateOffer={false}
                        isSeller={true}
                        canUse={props.canUse}
                        onMutated={reload}
                      />
                    </Show>
                    <ListingCommentsPanel
                      userId={props.userId}
                      listingId={listing().listing_id}
                      canPost={listing().view.kind !== "sale_pending"}
                      isSeller={true}
                      canUse={props.canUse}
                    />
                  </div>
                </Show>
              </div>
            </Show>
          </>
        )}
      </Show>
    </>
  );
}

/** 砍价只存在于在售挂单；成交待履约时仍可查看已有砍价。 */
function offersOpen(listing: OwnedListingV2): boolean {
  const { kind } = listing.view;
  return kind === "available" || kind === "displayed" || kind === "sale_pending";
}

/** 尚未上架但公开问答已开放的寄售阶段：卖家只能在本页回复提问。 */
function depositPending(listing: OwnedListingV2): boolean {
  const { kind } = listing.view;
  return kind === "awaiting_deposit" || kind === "deposit_accepted";
}

function ListingProjection(props: { readonly listing: OwnedListingV2 }): JSX.Element {
  const equipment = () => ownedEquipment(props.listing.view);
  const progress = () => {
    const view = props.listing.view;
    return view.kind === "resolving" ? view.progress : null;
  };
  const lastFailure = () => {
    const view = props.listing.view;
    return view.kind === "lookup_failed" ? view.last_lookup_reason : null;
  };
  // 损失回执按 position 查询；只有服务端给出损失案件时才链接。
  const lossPosition = () =>
    props.listing.loss_case_id === null ? null : props.listing.position_id;
  // 停用寄售或卖家失去资格时仍在售的件显示为下架，但不能直接重新上架。
  const parked = () => {
    const { effective_reason: reason, view, allowed_actions: actions } = props.listing;
    return (
      view.kind === "held_off_market" &&
      (reason === "service_disabled" || reason === "seller_ineligible") &&
      !actions.includes("relist")
    );
  };
  return (
    <section class="ui-panel public-consignment-account__detail">
      <h2>{t(listingViewKey(props.listing.view.kind))}</h2>
      <dl class="ui-kv">
        <KvRow term={t("common-world")}>{consignmentWorldLabel(props.listing.world_id)}</KvRow>
        <KvRow term={t("consignment-eid")}>{props.listing.external_equipment_id}</KvRow>
        <KvRow term={t("consignment-mode")}>{t(listingModeKey(props.listing.mode))}</KvRow>
        <KvRow term={t("consignment-price")}>{formatCreditAmount(props.listing.price)}</KvRow>
        <KvRow term={t("consignment-expires")}>
          <Time value={props.listing.expires_at} />
        </KvRow>
        <KvRow term={t("consignment-allow-offers-label")}>
          {t(
            props.listing.allow_offers
              ? "consignment-allow-offers-yes"
              : "consignment-allow-offers-no",
          )}
        </KvRow>
      </dl>
      <ListingNote note={props.listing.note} />
      <FeeQuote fee={props.listing.estimated_fee} net={props.listing.estimated_seller_amount} />
      <Show when={progress()}>{(value) => <Progress progress={value()} />}</Show>
      <Show when={equipment()}>{(value) => <EquipmentPanel equipment={value()} />}</Show>
      <Show when={props.listing.effective_reason}>
        {(reason) => <p>{t(listingReasonKey(reason()))}</p>}
      </Show>
      <Show when={parked()}>
        <p>{t("consignment-parked-hint")}</p>
      </Show>
      <Show when={lastFailure()}>{(reason) => <p>{t(listingLookupReasonKey(reason()))}</p>}</Show>
      <Show
        when={props.listing.mode === "consigned" && props.listing.view.kind === "awaiting_deposit"}
      >
        <Link
          class="ui-button"
          href={`/consignment/me/${props.listing.listing_id}/deposit-instructions`}
        >
          {t("consignment-deposit-instructions")}
        </Link>
      </Show>
      <Show when={props.listing.view.kind === "closed" || props.listing.view.kind === "expired"}>
        <Link class="ui-button" href="/consignment/new">
          {t("consignment-register-again")}
        </Link>
      </Show>
      <Show when={lossPosition()}>
        {(position) => (
          <Link class="ui-button" href={lossReceiptHref(position())}>
            {t("consignment-loss-title")}
          </Link>
        )}
      </Show>
    </section>
  );
}

function Progress(props: { readonly progress: LookupProgress }): JSX.Element {
  return (
    <>
      <dl class="ui-kv">
        <KvRow term={t("consignment-attempts")}>
          {`${props.progress.attempts} / ${props.progress.max_attempts}`}
        </KvRow>
        <Show when={props.progress.next_attempt_at}>
          {(time) => (
            <KvRow term={t("consignment-next-attempt")}>
              <Time value={time()} />
            </KvRow>
          )}
        </Show>
      </dl>
      <Show when={props.progress.paused}>
        <p>{t("consignment-paused")}</p>
      </Show>
      <Show when={props.progress.last_reason}>
        {(reason) => <p>{t(listingLookupReasonKey(reason()))}</p>}
      </Show>
    </>
  );
}

interface ActionDraft {
  readonly action: ListingActionV2;
  readonly version: number;
}

function SellerActions(props: {
  readonly userId: string;
  readonly canUse: () => boolean;
  readonly listing: OwnedListingV2;
  /** 旧快照已作废，等待重读；不给出任何动作入口。 */
  readonly revoked: boolean;
  readonly disabled: boolean;
  readonly submit: (input: ConsignmentIntent) => boolean;
  readonly refresh: () => void;
  readonly onDetailsUpdated: () => void;
}): JSX.Element {
  const draft = createCell<ActionDraft | null>(null);
  const price = createCell("");
  const editingDetails = createCell(false);
  const allowed = (action: ListingActionV2) =>
    !props.revoked && props.listing.allowed_actions.includes(action);
  const begin = (action: ListingActionV2) => {
    if (props.disabled || !allowed(action)) return;
    price.set(String(props.listing.price));
    draft.set({ action, version: props.listing.version });
  };
  const submit = () => {
    const current = draft.peek();
    if (current === null || props.disabled) return;
    if (props.listing.version !== current.version || !allowed(current.action)) {
      draft.set(null);
      props.refresh();
      return;
    }
    const target = { listing_id: props.listing.listing_id, expected_version: current.version };
    if (current.action === "withdraw") {
      // 新撤回一律走 v2 路由：未代管件回 closed，代管件登记意愿回 withdrawal_requested，
      // 已在库件直接建撤回代回 202 withdrawal_accepted。
      if (props.submit({ ...target, operation: "withdraw_deposit" })) draft.set(null);
      return;
    }
    const amount = listingPrice(price.peek());
    if (amount === null) return;
    if (props.submit({ ...target, operation: "reprice", price: amount })) draft.set(null);
  };

  return (
    <>
      <div class="public-consignment-account__actions">
        <Show when={allowed("reprice")}>
          <button
            class="ui-button"
            type="button"
            disabled={props.disabled}
            onClick={() => begin("reprice")}
          >
            {t("consignment-reprice")}
          </button>
        </Show>
        <Show when={allowed("update_details")}>
          <button
            class="ui-button"
            type="button"
            disabled={props.disabled}
            onClick={() => editingDetails.set(true)}
          >
            {t("consignment-edit-details")}
          </button>
        </Show>
        <Show when={allowed("withdraw")}>
          <button
            class="ui-button"
            type="button"
            disabled={props.disabled}
            onClick={() => begin("withdraw")}
          >
            {t("consignment-withdraw")}
          </button>
        </Show>
        <Show when={allowed("relist")}>
          <Link class="ui-button" href={relistConsignmentHref(props.listing.listing_id)}>
            {t("consignment-relist")}
          </Link>
        </Show>
      </div>
      <Show when={editingDetails()}>
        <DetailsEditorDialog
          userId={props.userId}
          listing={props.listing}
          canUse={props.canUse}
          onClose={() => editingDetails.set(false)}
          onUpdated={() => {
            editingDetails.set(false);
            props.onDetailsUpdated();
          }}
        />
      </Show>
      <Show when={draft()}>
        {(current) => {
          const parsedPrice = createValueMemo(() => listingPrice(price()));
          return (
            <Dialog
              title={t(
                current().action === "withdraw"
                  ? "consignment-withdraw-confirm"
                  : "consignment-reprice",
              )}
              closeLabel={t("dialog-cancel")}
              onClose={() => draft.set(null)}
            >
              <form
                class="public-consignment-account__form"
                onSubmit={(event) => {
                  event.preventDefault();
                  submit();
                }}
              >
                <Show when={current().action === "reprice"}>
                  <label class="ui-field">
                    {t("consignment-price")}
                    <input
                      class="ui-input"
                      inputmode="numeric"
                      aria-invalid={parsedPrice() === null ? "true" : "false"}
                      aria-describedby={
                        parsedPrice() === null
                          ? "consignment-reprice-error"
                          : "consignment-reprice-hint"
                      }
                      value={price()}
                      onInput={(event) => price.set(event.currentTarget.value)}
                    />
                  </label>
                  <Show when={parsedPrice() === null}>
                    <p id="consignment-reprice-error" class="ui-field__error" role="alert">
                      {t("consignment-invalid-price")}
                    </p>
                  </Show>
                  <Show when={parsedPrice()}>
                    {(value) => (
                      <p
                        id="consignment-reprice-hint"
                        class="public-consignment-account__price-hint"
                        role="status"
                      >
                        {`= ${formatCreditAmount(value())} (${t("price-exact", { amount: formatCreditAmountFull(value()) })})`}
                      </p>
                    )}
                  </Show>
                </Show>
                <button
                  class="ui-button ui-button--primary"
                  type="submit"
                  disabled={
                    props.disabled || (current().action === "reprice" && parsedPrice() === null)
                  }
                >
                  {t(
                    current().action === "withdraw"
                      ? "consignment-withdraw"
                      : "consignment-reprice",
                  )}
                </button>
              </form>
            </Dialog>
          );
        }}
      </Show>
    </>
  );
}
