// Delivery 列表、行动作和分页组件。

import type { Cell } from "@auction/web-shared/reactive/cell";
import { createRefMemo, createValueMemo } from "@auction/web-shared/reactive/memo";
import { createKeySelector } from "@auction/web-shared/reactive/selector";
import { Link } from "@auction/web-shared/router";
import { compareText } from "@auction/web-shared/text";
import { TableColumns } from "@auction/web-shared/ui/components/table-columns";
import { TruncatedText } from "@auction/web-shared/ui/components/truncated-text";
import { formatCreditAmount } from "@auction/web-shared/ui/format";
import { t } from "@auction/web-shared/ui/i18n";
import type { JSX } from "@solidjs/web";
import { For, Show } from "solid-js";

import type { Delivery, DeliveryPage } from "../../api/delivery/decode";
import { FilterEmptyState } from "../filter-empty";
import { requirePendingCommands } from "../pending";
import { MobileSortControl, SortableTh, type SortDirection, sortRows } from "../sort";
import { deliveryCommandEntity } from ".";
import { DeliveryDialog } from "./dialog";
import {
  deliveryCategoryLabel,
  deliveryDisplayId,
  deliveryDisplayType,
  deliveryOutcomeLabel,
  deliveryStatusBadgeClass,
  deliveryStatusLabel,
} from "./labels";
import {
  type DeliveryActionRequest,
  type DeliveryDialogKind,
  type DeliveryDialogState,
  type DeliveryReconcileDraft,
  deliveryReconcileDraftForDelivery,
} from "./model";

/** Delivery 表格的当前页、排序状态、对话框状态与行内草稿。 */
export interface DeliveryTableProps {
  readonly page: DeliveryPage;
  /** 当前排序列（空串 = 服务端原始顺序）与方向；变更经 `onSortChange` 由页面写回 URL。 */
  readonly sort: string;
  readonly direction: SortDirection;
  readonly onSortChange: (value: readonly [string, SortDirection]) => void;
  readonly onOpen: (value: readonly [Delivery, DeliveryDialogKind]) => void;
  readonly pendingDialog: DeliveryDialogState | null;
  /** 行内对账草稿；表格只转交信号，由对话框所在行读取。 */
  readonly draft: Cell<DeliveryReconcileDraft | null>;
  readonly onDraftChange: (draft: DeliveryReconcileDraft) => void;
  readonly onConfirm: (request: DeliveryActionRequest) => void;
  readonly onCancel: () => void;
  /** 状态或检索条件是否生效；空页据此区分“没有投递”与“筛选后无结果”。 */
  readonly filtered: boolean;
  readonly onClearFilters: () => void;
}

/** 展示后端返回的 delivery 安全投影。 */
export function DeliveryTable(props: DeliveryTableProps): JSX.Element {
  const columns = createValueMemo<readonly (readonly [string, string])[]>(() => [
    ["id", t("delivery-id")],
    ["template", t("delivery-template")],
    ["category", t("delivery-category")],
    ["cod", t("delivery-cod")],
    ["status", t("delivery-status")],
    ["attempts", t("delivery-attempts")],
  ]);
  const isEmpty = createValueMemo(() => props.page.deliveries.length === 0);
  // 排序结果与弹窗状态解耦：开合单行对话框不触发整页重新排序与全行通知。
  const sortedDeliveries = createRefMemo<readonly Delivery[]>(() => {
    const deliveries = [...props.page.deliveries];
    sortDeliveries(deliveries, props.sort, props.direction);
    return deliveries;
  });
  const isDialogTarget = createKeySelector(() => props.pendingDialog?.delivery.id ?? null);
  return (
    <>
      <MobileSortControl
        columns={columns()}
        sort={props.sort}
        direction={props.direction}
        defaultOrderLabel={t("admin-sort-default-order")}
        onSortChange={props.onSortChange}
      />
      <div class="ui-table-wrap">
        <table class="ui-table ui-card-table" aria-label={t("page-deliveries-title")}>
          <TableColumns layout="admin-deliveries" widths={[7, 9, 11, 10, 10, 7, 10, 9, 17, 10]} />
          <thead>
            <tr>
              <SortableTh
                column="id"
                label={t("delivery-id")}
                active={props.sort}
                direction={props.direction}
                onSort={props.onSortChange}
              />
              <th scope="col">{t("delivery-type")}</th>
              <th scope="col">{t("delivery-to")}</th>
              <SortableTh
                column="template"
                label={t("delivery-template")}
                active={props.sort}
                direction={props.direction}
                onSort={props.onSortChange}
              />
              <SortableTh
                column="category"
                label={t("delivery-category")}
                active={props.sort}
                direction={props.direction}
                onSort={props.onSortChange}
              />
              <SortableTh
                column="cod"
                label={t("delivery-cod")}
                active={props.sort}
                direction={props.direction}
                onSort={props.onSortChange}
              />
              <SortableTh
                column="status"
                label={t("delivery-status")}
                active={props.sort}
                direction={props.direction}
                onSort={props.onSortChange}
              />
              <SortableTh
                column="attempts"
                label={t("delivery-attempts")}
                active={props.sort}
                direction={props.direction}
                onSort={props.onSortChange}
              />
              <th scope="col">{t("delivery-outcome")}</th>
              <th scope="col">{t("catalog-actions")}</th>
            </tr>
          </thead>
          <tbody>
            <For each={sortedDeliveries()} keyed={(delivery) => delivery.id}>
              {(delivery) => (
                // 按业务 ID 固定 key，避免刷新/重排后行内本地状态错位绑定到另一行。
                <DeliveryRow
                  delivery={delivery()}
                  onOpen={props.onOpen}
                  pendingDialog={isDialogTarget(delivery().id) ? props.pendingDialog : null}
                  draft={props.draft}
                  onDraftChange={props.onDraftChange}
                  onConfirm={props.onConfirm}
                  onCancel={props.onCancel}
                />
              )}
            </For>
          </tbody>
        </table>
      </div>
      <Show when={isEmpty()}>
        <FilterEmptyState
          filtered={props.filtered}
          title={t("delivery-empty-none")}
          filteredTitle={t("delivery-empty")}
          onClear={props.onClearFilters}
          focusId="delivery-status"
        />
      </Show>
    </>
  );
}

/** 列表打开处置预览，实际操作需读取当前 fence 的判定。 */
function DeliveryRow(props: {
  readonly delivery: Delivery;
  readonly onOpen: (value: readonly [Delivery, DeliveryDialogKind]) => void;
  readonly pendingDialog: DeliveryDialogState | null;
  readonly draft: Cell<DeliveryReconcileDraft | null>;
  readonly onDraftChange: (draft: DeliveryReconcileDraft) => void;
  readonly onConfirm: (request: DeliveryActionRequest) => void;
  readonly onCancel: () => void;
}): JSX.Element {
  const commands = requirePendingCommands();
  const kind = createValueMemo<DeliveryDialogKind | null>(() => {
    switch (props.delivery.status) {
      case "claimed":
        return "release";
      case "failed":
        return "retry";
      case "manual_reconcile":
        return "reconcile";
      default:
        return null;
    }
  });
  const status = createValueMemo(() => deliveryStatusLabel(props.delivery.status));
  const cod = createValueMemo(() =>
    props.delivery.cod === null ? t("value-empty") : formatCreditAmount(props.delivery.cod),
  );
  const template = createValueMemo(() => props.delivery.template ?? t("value-empty"));
  const category = createValueMemo(() =>
    props.delivery.category === null
      ? t("value-empty")
      : deliveryCategoryLabel(props.delivery.category),
  );
  const outcome = createValueMemo(() => deliveryOutcomeLabel(props.delivery));
  const recipient = createValueMemo(() => props.delivery.recipient);
  const fullIdentifier = createValueMemo(() =>
    props.delivery.origin_id === "" ? props.delivery.id : props.delivery.origin_id,
  );
  const displayIdentifier = createValueMemo(() => deliveryDisplayId(props.delivery));
  const displayType = createValueMemo(() => deliveryDisplayType(props.delivery.origin_kind));
  const entity = createValueMemo(() => deliveryCommandEntity(props.delivery.id));
  const busy = createValueMemo(() => commands.anyBusy());
  const disabled = createValueMemo(() => commands.anyBusy() || commands.contains(entity()));

  return (
    <>
      <tr>
        <td data-label={t("delivery-id")}>
          <TruncatedText
            value={fullIdentifier()}
            display={displayIdentifier()}
            size="compact"
            portal={true}
          />
        </td>
        <td data-label={t("delivery-type")}>
          <TruncatedText value={displayType()} portal={true} />
        </td>
        <td data-label={t("delivery-to")}>
          <TruncatedText value={recipient()} portal={true} />
        </td>
        <td data-label={t("delivery-template")}>
          <TruncatedText value={template()} portal={true} />
        </td>
        <td data-label={t("delivery-category")}>
          <TruncatedText value={category()} portal={true} />
        </td>
        <td class="ui-table__num" data-label={t("delivery-cod")}>
          {cod()}
        </td>
        <td data-label={t("delivery-status")}>
          <span class={deliveryStatusBadgeClass(props.delivery.status)}>{status()}</span>
        </td>
        <td class="ui-table__num" data-label={t("delivery-attempts")}>
          {props.delivery.attempt_count}
        </td>
        <td
          class="ui-card-table__full"
          data-label={t("delivery-outcome")}
          data-empty={outcome() === "" ? "true" : undefined}
        >
          <TruncatedText value={outcome()} portal={true} />
        </td>
        <td class="ui-table__actions ui-card-table__actions" data-label={t("catalog-actions")}>
          <div class="admin-delivery-actions">
            <Link class="ui-button ui-button--sm" href={`/deliveries/${props.delivery.id}`}>
              {t("delivery-detail-open")}
            </Link>
            <Show when={kind()}>
              {(dialogKind) => (
                <button
                  type="button"
                  class="ui-button ui-button--primary ui-button--sm"
                  disabled={disabled()}
                  onClick={() => props.onOpen([props.delivery, dialogKind()])}
                >
                  {t("delivery-review-actions")}
                </button>
              )}
            </Show>
          </div>
        </td>
      </tr>
      <Show when={props.pendingDialog}>
        {(dialog) => (
          <tr class="ui-card-table__dialog-row">
            <td colspan="10">
              <DeliveryDialog
                delivery={dialog().delivery}
                kind={dialog().kind}
                busy={busy()}
                // 只在对话框打开时读取草稿，订阅随之收窄到本行。
                draft={props.draft() ?? deliveryReconcileDraftForDelivery(props.delivery)}
                onDraftChange={props.onDraftChange}
                onConfirm={props.onConfirm}
                onCancel={props.onCancel}
              />
            </td>
          </tr>
        )}
      </Show>
    </>
  );
}

/**
 * 对当前页 delivery 行排序；`column` 为空或不在允许集合时保持服务端原始顺序。
 * 到付金额缺省（None）在升序时排在最前。
 */
function sortDeliveries(deliveries: Delivery[], column: string, direction: SortDirection): void {
  sortRows(deliveries, column, direction, (left, right, sortColumn) => {
    switch (sortColumn) {
      case "id":
        return compareText(left.id, right.id);
      case "template":
        return compareOptionalText(left.template, right.template);
      case "category":
        return compareOptionalText(left.category, right.category);
      case "cod":
        return compareOptionalInteger(left.cod, right.cod);
      case "status":
        return compareText(left.status, right.status);
      case "attempts":
        return compareInteger(left.attempt_count, right.attempt_count);
      default:
        return 0;
    }
  });
}

/** `Option<T>` 的排序与 Rust 一致：None 小于任何 Some。 */
function compareOptionalText(left: string | null, right: string | null): number {
  if (left === null) {
    return right === null ? 0 : -1;
  }
  if (right === null) {
    return 1;
  }
  return compareText(left, right);
}

/** `Option<i64>` 的排序与 Rust 一致：None 小于任何 Some。 */
function compareOptionalInteger(left: number | null, right: number | null): number {
  if (left === null) {
    return right === null ? 0 : -1;
  }
  if (right === null) {
    return 1;
  }
  return compareInteger(left, right);
}

function compareInteger(left: number, right: number): number {
  if (left < right) {
    return -1;
  }
  if (left > right) {
    return 1;
  }
  return 0;
}
