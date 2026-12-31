// 本人重新上架页：只在服务端 allowed_actions 含 relist 时给出提交，未决命令原样重放。
//
// 命令记录只含命令 ID、目标与版本（不含任何秘密），写入会话存储后才发送；结果未知时
// 只许原样重送同一记录，不生成新命令（不变量 1、6）。刷新后与重送前先查原命令回执，已有回执即结案，
// 查询 404 才允许原样重送。能否重列由服务端裁定，页面不重建状态机。

import { CommandUuidV4Schema } from "@auction/contracts/dto/public/consignment/command";
import type { OwnedListingV2 } from "@auction/contracts/dto/public/consignment/listing-v2";
import type { OwnedCommandReceiptV2 } from "@auction/contracts/dto/public/consignment/receipt-v2";
import {
  ConsignmentUuidSchema,
  ListingVersionSchema,
} from "@auction/contracts/dto/public/consignment/scalar";
import { decode, strictStruct } from "@auction/contracts/wire";
import { createUuidV4 } from "@auction/web-shared/platform/uuid";
import { createCell } from "@auction/web-shared/reactive/cell";
import { createTaskScope } from "@auction/web-shared/reactive/tasks";
import { Link, type RoutePageProps } from "@auction/web-shared/router";
import { AsyncState } from "@auction/web-shared/ui/components/async-state";
import { badgeClass } from "@auction/web-shared/ui/components/badge";
import { KvRow } from "@auction/web-shared/ui/components/kv";
import { Notice } from "@auction/web-shared/ui/components/notice";
import { formatCreditAmount } from "@auction/web-shared/ui/format";
import { t } from "@auction/web-shared/ui/i18n";
import type { JSX } from "@solidjs/web";
import { createEffect, Match, Show, Switch, untrack } from "solid-js";
import type * as v from "valibot";

import { commandErrorOutcomeUncertain } from "../../api/commands";
import { fetchOwnedConsignmentListingV2 } from "../../api/consignment-owned-v2";
import type { ConsignmentPrivateError } from "../../api/consignment-private";
import {
  commandReceiptMissing,
  fetchOwnedCommandReceiptV2,
} from "../../api/consignment-receipt-v2";
import {
  relistConsignmentListing,
  relistReceiptMatches,
  relistRejected,
} from "../../api/consignment-relist";
import { listingViewKey, relistConsignmentHref, relistErrorKey } from "./labels";
import { PendingSection } from "./pending-view";
import {
  consignmentErrorMessage,
  listingNotFoundTarget,
  listingSubpageBack,
  OwnedListingPage,
  ownedConsignmentHref,
  PrivateReadError,
} from "./private-page";
import { createResultResource } from "./result-resource";
import { INVALID_RECEIPT, STORAGE_FAILURE, sessionRecord } from "./session-record";

const STORAGE_KEY = "hv.consignment.relist.pending.";
const PENDING = strictStruct({
  command_id: CommandUuidV4Schema,
  expected_user_id: ConsignmentUuidSchema,
  listing_id: ConsignmentUuidSchema,
  expected_version: ListingVersionSchema,
});
type Pending = v.InferOutput<typeof PENDING>;

/** 路由 `/consignment/me/{listing_id}/relist`：本人重新上架。 */
export function RelistPage(props: RoutePageProps): JSX.Element {
  return (
    <OwnedListingPage
      params={props.params}
      title={t("consignment-relist")}
      back={listingSubpageBack}
    >
      {(userId, listingId, canUse) => (
        <Relist userId={userId} listingId={listingId} canUse={canUse} />
      )}
    </OwnedListingPage>
  );
}

function Relist(props: {
  readonly userId: string;
  readonly listingId: string;
  readonly canUse: () => boolean;
}): JSX.Element {
  const store = sessionRecord(
    STORAGE_KEY + props.userId,
    PENDING,
    512,
    (record) => record.expected_user_id === props.userId,
  );
  const restored = store.load();
  const stored = restored.ok ? restored.value : null;
  const read = createResultResource(props.canUse, async (authorized, signal) =>
    authorized ? fetchOwnedConsignmentListingV2(props.userId, props.listingId, signal) : null,
  );
  const pending = createCell<Pending | null>(
    stored?.listing_id === props.listingId ? stored : null,
  );
  const busy = createCell(false);
  const error = createCell<ConsignmentPrivateError | null>(restored.ok ? null : restored.error);
  const done = createCell(false);
  const tasks = createTaskScope();
  // 他处的未决记录或损坏记录同样占用本账号的提交入口。
  const elsewhere = stored !== null && stored.listing_id !== props.listingId ? stored : null;
  const blocked = () => !restored.ok || elsewhere !== null;

  const clear = (): boolean => {
    if (!store.clear()) {
      // 不变量 1：清除标记失败时保留恢复入口，避免刷新后把旧记录误作可继续的新命令。
      error.set(STORAGE_FAILURE);
      return false;
    }
    pending.set(null);
    return true;
  };

  function transmit(record: Pending, replay: boolean) {
    busy.set(true);
    error.set(null);
    tasks.spawn(async (context) => {
      const result = await relistConsignmentListing(
        record.expected_user_id,
        record.listing_id,
        { command_id: record.command_id, expected_version: record.expected_version },
        context.signal,
        replay ? undefined : () => void clear(),
      );
      if (!context.alive()) return;
      busy.set(false);
      if (result.ok) {
        if (clear()) done.set(true);
        read.reload();
      } else if (relistRejected(result.error, replay)) {
        if (clear()) error.set(result.error);
        read.reload();
      } else {
        // 结果未知：只保留原记录，等待同一命令的原样重送。
        error.set(result.error);
      }
    });
  }

  // 账本回执是首次决定：重列回执必须回答原记录，确定拒绝也要核对命令 ID；答非所问保留记录。
  function settleReceipt(record: Pending, receipt: OwnedCommandReceiptV2) {
    if (receipt.operation !== "relist") {
      error.set(INVALID_RECEIPT);
      return;
    }
    if (receipt.disposition === "rejected") {
      // 拒绝回执没有挂单 ID，但带命令 ID；别的命令的拒绝不能结案本记录。
      if (receipt.command_id !== record.command_id) {
        error.set(INVALID_RECEIPT);
        return;
      }
      if (clear()) error.set({ status: receipt.http_status, code: receipt.code });
    } else if (
      !relistReceiptMatches(receipt, record.listing_id, {
        command_id: record.command_id,
        expected_version: record.expected_version,
      })
    ) {
      error.set(INVALID_RECEIPT);
      return;
    } else if (clear()) {
      done.set(true);
    }
    read.reload();
  }

  /** 查原命令回执；`replay` 为真时查询 404 后才原样重送同一记录。 */
  function check(replay: boolean) {
    const record = pending.peek();
    if (record === null || busy.peek() || !tasks.alive() || !untrack(props.canUse)) return;
    busy.set(true);
    error.set(null);
    tasks.spawn(async (context) => {
      const result = await fetchOwnedCommandReceiptV2(
        record.expected_user_id,
        record.command_id,
        context.signal,
      );
      if (!context.alive()) return;
      busy.set(false);
      if (result.ok) settleReceipt(record, result.value);
      // 404 只代表当次未见：刷新后不自动重送，人工重试才原样重送。
      else if (!commandReceiptMissing(result.error)) error.set(result.error);
      else if (replay) transmit(record, true);
    });
  }

  createEffect(props.canUse, (ready) => {
    if (ready) check(false);
  });

  const submit = () => {
    const current = read.value();
    if (
      current === null ||
      busy.peek() ||
      pending.peek() !== null ||
      blocked() ||
      !current.allowed_actions.includes("relist") ||
      !untrack(props.canUse)
    ) {
      return;
    }
    const record = decode(PENDING, {
      command_id: createUuidV4(),
      expected_user_id: props.userId,
      listing_id: props.listingId,
      expected_version: current.version,
    });
    // 不变量 1：发送前写入严格白名单；无法记录时不发送不可恢复的写操作。
    if (!record.ok || !store.save(record.value)) {
      error.set(STORAGE_FAILURE);
      return;
    }
    pending.set(record.value);
    transmit(record.value, false);
  };
  const retry = () => check(true);

  return (
    <>
      <Show when={pending()}>
        <PendingSection>
          <button
            class="ui-button"
            type="button"
            disabled={busy() || !props.canUse()}
            onClick={retry}
          >
            {t("session-duration-retry")}
          </button>
        </PendingSection>
      </Show>
      {/* 他处记录只能在它自己的重列页核对或重送；那一页挂载时会先查回执。 */}
      <Show when={elsewhere}>
        {(record) => (
          <PendingSection>
            <Link class="ui-button" href={relistConsignmentHref(record().listing_id)}>
              {t("consignment-detail")}
            </Link>
          </PendingSection>
        )}
      </Show>
      <Show when={error()}>
        {(current) => <Notice tone="danger">{relistMessage(current())}</Notice>}
      </Show>
      <Show when={done()}>
        <Notice tone="success">{t("consignment-relist-done")}</Notice>
      </Show>
      <Switch fallback={<AsyncState kind="loading" title={t("data-loading")} detail="" />}>
        <Match when={read.error()}>
          {(current) => (
            <PrivateReadError
              error={current()}
              retry={read.restart}
              notFound={listingNotFoundTarget()}
            />
          )}
        </Match>
        <Match when={read.value()}>
          {(current) => (
            <RelistSummary
              listing={current()}
              disabled={busy() || pending() !== null || blocked() || !props.canUse()}
              onRelist={submit}
            />
          )}
        </Match>
      </Switch>
    </>
  );
}

function RelistSummary(props: {
  readonly listing: OwnedListingV2;
  readonly disabled: boolean;
  readonly onRelist: () => void;
}): JSX.Element {
  return (
    <section class="ui-panel public-consignment-account__detail">
      <dl class="ui-kv">
        <KvRow term={t("consignment-price")}>{formatCreditAmount(props.listing.price)}</KvRow>
      </dl>
      <Show
        when={props.listing.allowed_actions.includes("relist")}
        fallback={
          <>
            <p>
              <span class={badgeClass("neutral")}>
                {t(listingViewKey(props.listing.view.kind))}
              </span>
            </p>
            <Notice tone="info">{t("consignment-relist-unavailable")}</Notice>
            <Link class="ui-button" href={ownedConsignmentHref(props.listing.listing_id)}>
              {t("consignment-detail")}
            </Link>
          </>
        }
      >
        <p>{t("consignment-relist-explain")}</p>
        <button
          class="ui-button ui-button--primary"
          type="button"
          disabled={props.disabled}
          onClick={props.onRelist}
        >
          {t("consignment-relist")}
        </button>
      </Show>
    </section>
  );
}

function relistMessage(error: ConsignmentPrivateError): string {
  const key = relistErrorKey(error.code);
  if (key !== null) return t(key);
  // 本地存储失败时命令未发出或记录未能清除，不能按“结果未知”提示。
  if (error.code === STORAGE_FAILURE.code) return consignmentErrorMessage(error);
  // 结果未知的错误统一提示重送原请求，避免暗示命令已失败。
  if (commandErrorOutcomeUncertain(error)) return t("consignment-pending");
  return consignmentErrorMessage(error);
}
