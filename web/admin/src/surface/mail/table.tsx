// Admin 邮件入站摘要表格和行展示。

import { createRefMemo, createValueMemo } from "@auction/web-shared/reactive/memo";
import { compareText } from "@auction/web-shared/text";
import { Time } from "@auction/web-shared/ui/components/time";
import { TruncatedText } from "@auction/web-shared/ui/components/truncated-text";
import { t } from "@auction/web-shared/ui/i18n";
import type { JSX } from "@solidjs/web";
import { Show } from "solid-js";

import type { AdminMailIntake, AdminMailIntakePage } from "../../api/mail";
import { type Column, DataTable, sortByColumn } from "../data-table";
import { FilterEmptyState } from "../filter-empty";
import { AdminPager, type AdminPagination } from "../pagination";
import { adminWorldLabel } from "../presentation";
import { MobileSortControl, type SortDirection } from "../sort";
import { mailKindLabel, mailStatusClass, mailStatusLabel } from "./labels";
import { processingCodeMessage } from "./messages";

/** 当前页入站摘要、分页 owner、排序状态与选择回调。 */
export interface MailIntakeTableProps {
  readonly page: AdminMailIntakePage;
  readonly pagination: AdminPagination;
  /** 当前排序列（空串 = 服务端原始顺序）与方向；变更经 `onSortChange` 由页面写回 URL。 */
  readonly sort: string;
  readonly direction: SortDirection;
  /** 翻页回调：由页面把新页码 push 到地址栏并更新查询状态。 */
  readonly onPageChange: (page: number) => void;
  readonly onSortChange: (value: readonly [string, SortDirection]) => void;
  readonly onSelect: (intakeId: string) => void;
  /** 世界、类型或状态筛选是否生效；空页据此区分“没有数据”与“筛选后无结果”。 */
  readonly filtered: boolean;
  readonly onClearFilters: () => void;
}

/** 入站邮件摘要表：当前页排序、详情入口、空态与分页。 */
export function MailIntakeTable(props: MailIntakeTableProps): JSX.Element {
  const isEmpty = createValueMemo(() => props.page.intakes.length === 0);
  const columns = intakeColumns((intakeId) => props.onSelect(intakeId));
  // 服务端不接收排序参数；排序只作用于当前页副本，等值行保持原有相对顺序。
  const intakes = createRefMemo(() => {
    const rows = [...props.page.intakes];
    sortByColumn(rows, columns, props.sort, props.direction);
    return rows;
  });
  const sortColumns = createValueMemo<readonly (readonly [string, string])[]>(() =>
    columns.flatMap((column): (readonly [string, string])[] =>
      column.sort === undefined ? [] : [[column.sort.key, column.label()]],
    ),
  );
  return (
    <>
      <MobileSortControl
        columns={sortColumns()}
        sort={props.sort}
        direction={props.direction}
        defaultOrderLabel={t("admin-sort-default-order")}
        onSortChange={props.onSortChange}
      />
      {/* 列序：邮件 ID、世界、发件人、标题、类型、状态、错误、原始信息、时间；比例总和为 100%。 */}
      <DataTable
        class="admin-card-compact"
        label={t("admin-mail-intake-title")}
        layout="admin-mails"
        widths={[11, 7, 11, 13, 8, 9, 12, 9, 20]}
        columns={columns}
        rows={intakes()}
        rowKey={(intake) => intake.id}
        rowClass="admin-mail__row"
        sort={{ column: props.sort, direction: props.direction, onChange: props.onSortChange }}
      />
      <Show when={isEmpty()}>
        <FilterEmptyState
          filtered={props.filtered}
          title={t("admin-mail-empty")}
          filteredTitle={t("admin-filter-no-match")}
          onClear={props.onClearFilters}
          focusId="mail-world"
        />
      </Show>
      <AdminPager
        pagination={props.pagination}
        page={props.page.pagination.page}
        pageSize={props.page.pagination.page_size}
        total={props.page.pagination.total}
        label={t("page-mails-title")}
        onPageChange={props.onPageChange}
      />
    </>
  );
}

/** 处理结果码的说明；已接收的邮件留空。 */
function decisionText(intake: AdminMailIntake): string {
  return intake.status === "accepted" ? "" : processingCodeMessage(intake.decision_code);
}

/** 一行入站邮件安全摘要的列定义；原文缺失时显示「未保留」占位。 */
function intakeColumns(onSelect: (intakeId: string) => void): readonly Column<AdminMailIntake>[] {
  const notRetained = (): string => t("admin-mail-original-not-retained");
  return [
    {
      label: () => t("admin-mail-external-id"),
      cellClass: "ui-card-table__full",
      cell: (intake) => <DetailTrigger intake={intake()} onSelect={onSelect} />,
    },
    {
      label: () => t("common-world"),
      sort: { key: "world", compare: (left, right) => compareText(left.world_id, right.world_id) },
      cell: (intake) => <TruncatedText value={adminWorldLabel(intake().world_id)} size="compact" />,
    },
    {
      label: () => t("admin-mail-intake-from"),
      cell: (intake) => <TruncatedText value={intake().sender ?? notRetained()} size="compact" />,
    },
    {
      label: () => t("common-subject"),
      cellClass: "ui-card-table__full",
      cell: (intake) => <TruncatedText value={intake().subject ?? notRetained()} size="wide" />,
    },
    {
      label: () => t("admin-mail-intake-kind"),
      sort: { key: "kind", compare: (left, right) => compareText(left.kind, right.kind) },
      cell: (intake) => <TruncatedText value={mailKindLabel(intake().kind)} />,
    },
    {
      label: () => t("common-status"),
      sort: { key: "status", compare: (left, right) => compareText(left.status, right.status) },
      cell: (intake) => (
        <span class={mailStatusClass(intake().status)}>{mailStatusLabel(intake().status)}</span>
      ),
    },
    {
      label: () => t("admin-mail-intake-error"),
      cellClass: "ui-card-table__full",
      empty: (intake) => decisionText(intake) === "",
      cell: (intake) => <TruncatedText value={decisionText(intake())} size="wide" />,
    },
    {
      label: () => t("admin-mail-original"),
      cell: (intake) => (
        <TruncatedText
          value={intake().has_message_display ? t("admin-mail-original-available") : notRetained()}
          size="compact"
        />
      ),
    },
    {
      label: () => t("admin-mail-intake-received"),
      sort: {
        key: "received",
        compare: (left, right) => compareText(left.received_at, right.received_at),
      },
      cell: (intake) => <Time value={intake().received_at} />,
    },
  ];
}

function DetailTrigger(props: {
  readonly intake: AdminMailIntake;
  readonly onSelect: (intakeId: string) => void;
}): JSX.Element {
  const detailLabel = createValueMemo(
    () => `${t("admin-mail-open-detail")}: ${props.intake.external_mail_id}`,
  );
  return (
    <button
      class="admin-mail__detail-trigger"
      type="button"
      title={detailLabel()}
      aria-label={detailLabel()}
      onClick={() => props.onSelect(props.intake.id)}
    >
      <span class="ui-code ui-code--muted">{props.intake.external_mail_id}</span>
    </button>
  );
}
