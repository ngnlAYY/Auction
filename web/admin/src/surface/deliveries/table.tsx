// Delivery 列表、行动作和分页组件。

import type { Cell } from "@auction/web-shared/reactive/cell";
import { createRefMemo, createValueMemo } from "@auction/web-shared/reactive/memo";
import { createKeySelector } from "@auction/web-shared/reactive/selector";
import { Link } from "@auction/web-shared/router";
import { compareText } from "@auction/web-shared/text";
import { TruncatedText } from "@auction/web-shared/ui/components/truncated-text";
import { formatCreditAmount } from "@auction/web-shared/ui/format";
import { t } from "@auction/web-shared/ui/i18n";
import type { JSX } from "@solidjs/web";
import { Show } from "solid-js";

import type { Delivery, DeliveryPage } from "../../api/delivery/decode";
import { type Column, DataRow, DataTable, sortByColumn } from "../data-table";
import { FilterEmptyState } from "../filter-empty";
import { requirePendingCommands } from "../pending";
import { compareNumber, MobileSortControl, type SortDirection } from "../sort";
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
  const columns = deliveryColumns((value) => props.onOpen(value));
  const sortColumns = createValueMemo<readonly (readonly [string, string])[]>(() =>
    columns.flatMap((column): (readonly [string, string])[] =>
      column.sort === undefined ? [] : [[column.sort.key, column.label()]],
    ),
  );
  const isEmpty = createValueMemo(() => props.page.deliveries.length === 0);
  // 排序结果与弹窗状态解耦：开合单行对话框不触发整页重新排序与全行通知。
  const sortedDeliveries = createRefMemo<readonly Delivery[]>(() => {
    const deliveries = [...props.page.deliveries];
    sortByColumn(deliveries, columns, props.sort, props.direction);
    return deliveries;
  });
  const isDialogTarget = createKeySelector(() => props.pendingDialog?.delivery.id ?? null);
  return (
    <>
      <MobileSortControl
        columns={sortColumns()}
        sort={props.sort}
        direction={props.direction}
        defaultOrderLabel={t("admin-sort-default-order")}
        onSortChange={props.onSortChange}
      />
      <DataTable
        label={t("page-deliveries-title")}
        layout="admin-deliveries"
        widths={[7, 9, 11, 10, 10, 7, 10, 9, 17, 10]}
        columns={columns}
        rows={sortedDeliveries()}
        rowKey={(delivery) => delivery.id}
        sort={{ column: props.sort, direction: props.direction, onChange: props.onSortChange }}
      >
        {(delivery) => (
          // 按业务 ID 固定 key，避免刷新/重排后行内本地状态错位绑定到另一行。
          <DeliveryRow
            columns={columns}
            delivery={delivery()}
            pendingDialog={isDialogTarget(delivery().id) ? props.pendingDialog : null}
            draft={props.draft}
            onDraftChange={props.onDraftChange}
            onConfirm={props.onConfirm}
            onCancel={props.onCancel}
          />
        )}
      </DataTable>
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

/** 一行投递，行内对话框打开时在其后附加一行。 */
function DeliveryRow(props: {
  readonly columns: readonly Column<Delivery>[];
  readonly delivery: Delivery;
  readonly pendingDialog: DeliveryDialogState | null;
  readonly draft: Cell<DeliveryReconcileDraft | null>;
  readonly onDraftChange: (draft: DeliveryReconcileDraft) => void;
  readonly onConfirm: (request: DeliveryActionRequest) => void;
  readonly onCancel: () => void;
}): JSX.Element {
  const commands = requirePendingCommands();
  const busy = createValueMemo(() => commands.anyBusy());
  return (
    <>
      <DataRow columns={props.columns} row={props.delivery} />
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

/** 按屏幕上的短编号排序；补零让数字后缀按数值比较。 */
function compareDisplayId(left: Delivery, right: Delivery): number {
  return compareText(
    deliveryDisplayId(left).padStart(20, "0"),
    deliveryDisplayId(right).padStart(20, "0"),
  );
}

/** 投递表的列定义；可排序列同时驱动表头、窄屏排序控件与当前页排序。 */
function deliveryColumns(
  onOpen: (value: readonly [Delivery, DeliveryDialogKind]) => void,
): readonly Column<Delivery>[] {
  return [
    {
      label: () => t("delivery-id"),
      sort: { key: "id", compare: compareDisplayId },
      cell: (delivery) => (
        <TruncatedText
          value={delivery().origin_id === "" ? delivery().id : delivery().origin_id}
          display={deliveryDisplayId(delivery())}
          size="compact"
          portal={true}
        />
      ),
    },
    {
      label: () => t("delivery-type"),
      cell: (delivery) => (
        <TruncatedText value={deliveryDisplayType(delivery().origin_kind)} portal={true} />
      ),
    },
    {
      label: () => t("delivery-to"),
      cell: (delivery) => <TruncatedText value={delivery().recipient} portal={true} />,
    },
    {
      label: () => t("delivery-template"),
      sort: {
        key: "template",
        compare: (left, right) => compareOptionalText(left.template, right.template),
      },
      cell: (delivery) => (
        <TruncatedText value={delivery().template ?? t("value-empty")} portal={true} />
      ),
    },
    {
      label: () => t("delivery-category"),
      sort: {
        key: "category",
        compare: (left, right) => compareOptionalText(left.category, right.category),
      },
      cell: (delivery) => <CategoryText category={delivery().category} />,
    },
    {
      label: () => t("common-cod"),
      cellClass: "ui-table__num",
      sort: { key: "cod", compare: (left, right) => compareOptionalInteger(left.cod, right.cod) },
      cell: (delivery) => <CodText cod={delivery().cod} />,
    },
    {
      label: () => t("common-status"),
      sort: { key: "status", compare: (left, right) => compareText(left.status, right.status) },
      cell: (delivery) => (
        <span class={deliveryStatusBadgeClass(delivery().status)}>
          {deliveryStatusLabel(delivery().status)}
        </span>
      ),
    },
    {
      label: () => t("delivery-attempts"),
      cellClass: "ui-table__num",
      sort: {
        key: "attempts",
        compare: (left, right) => compareNumber(left.attempt_count, right.attempt_count),
      },
      cell: (delivery) => <>{delivery().attempt_count}</>,
    },
    {
      label: () => t("delivery-outcome"),
      cellClass: "ui-card-table__full",
      empty: (delivery) => deliveryOutcomeLabel(delivery) === "",
      cell: (delivery) => <TruncatedText value={deliveryOutcomeLabel(delivery())} portal={true} />,
    },
    {
      label: () => t("common-actions"),
      cellClass: "ui-table__actions ui-card-table__actions",
      cell: (delivery) => <DeliveryActions delivery={delivery()} onOpen={onOpen} />,
    },
  ];
}

function CategoryText(props: { readonly category: string | null }): JSX.Element {
  return (
    <TruncatedText
      value={props.category === null ? t("value-empty") : deliveryCategoryLabel(props.category)}
      portal={true}
    />
  );
}

function CodText(props: { readonly cod: Delivery["cod"] }): JSX.Element {
  return <>{props.cod === null ? t("value-empty") : formatCreditAmount(props.cod)}</>;
}

/** 列表打开处置预览，实际操作需读取当前 fence 的判定。 */
function DeliveryActions(props: {
  readonly delivery: Delivery;
  readonly onOpen: (value: readonly [Delivery, DeliveryDialogKind]) => void;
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
  const disabled = createValueMemo(
    () => commands.anyBusy() || commands.contains(deliveryCommandEntity(props.delivery.id)),
  );
  return (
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
  );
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
  return compareNumber(left, right);
}
