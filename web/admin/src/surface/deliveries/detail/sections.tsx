// 投递详情的只读分区：摘要、冻结尝试、Sent 证据、托管、处置与来源义务。

import type {
  AdminDeliveryAttemptResponse as DeliveryAttempt,
  AdminDeliveryCustodyResponse as DeliveryCustody,
  AdminDeliveryDetailResponse as DeliveryDetail,
  AdminDeliveryDispositionResponse as DeliveryDisposition,
  AdminDeliveryEvidenceResponse as DeliveryEvidence,
  AdminDeliveryObligationResponse as DeliveryObligation,
  AdminDeliveryRecoveryResponse as DeliveryRecovery,
} from "@auction/contracts/dto/admin/delivery";
import { Link } from "@auction/web-shared/router";
import { KvRow } from "@auction/web-shared/ui/components/kv";
import { TruncatedText } from "@auction/web-shared/ui/components/truncated-text";
import { t } from "@auction/web-shared/ui/i18n";
import type { JSX } from "@solidjs/web";
import { Show } from "solid-js";

import { type Column, DataTable } from "../../data-table";
import { adminWorldLabel, formatAdminTime } from "../../presentation";
import { settlementReturnCase } from "../../returns/labels";
import { deliveryDisplayType, deliveryStatusBadgeClass, deliveryStatusLabel } from "../labels";
import { evidenceKindLabel } from "../sent-proof/render";
import {
  attemptAmounts,
  attemptMailId,
  dispositionActor,
  dispositionKindLabel,
  dispositionStatus,
  evidenceCustody,
  optionalInteger,
  optionalText,
} from "./sections-format";

export interface DeliverySummaryProps {
  readonly detail: DeliveryDetail;
}

/** 投递摘要；所有可选字段缺失时显示统一的空值占位。 */
export function DeliverySummary(props: DeliverySummaryProps): JSX.Element {
  const delivery = () => props.detail.delivery;
  return (
    <section class="ui-panel" aria-labelledby="delivery-detail-summary-title">
      <h2 id="delivery-detail-summary-title" class="ui-panel__title">
        {t("delivery-detail-summary")}
      </h2>
      <dl class="ui-kv">
        <KvRow term={t("delivery-id")} valueClass="admin-delivery-detail__id">
          {delivery().id}
        </KvRow>
        <KvRow term={t("delivery-type")}>{deliveryDisplayType(delivery().origin_kind)}</KvRow>
        <KvRow term={t("delivery-origin-id")}>
          <TruncatedText value={delivery().origin_id} portal />
        </KvRow>
        {/* 结算退件 Take 由退件案件推进；投递台不提供人工动作，处理入口在案件页。 */}
        <Show when={settlementReturnCase(delivery().origin_kind, delivery().origin_id)}>
          {(caseId) => (
            <>
              <KvRow term={t("delivery-detail-settlement-return")}>
                <Link href={`/settlement-returns/${caseId()}`}>
                  {t("delivery-detail-settlement-return-open")}
                </Link>
              </KvRow>
            </>
          )}
        </Show>
        <KvRow term={t("delivery-to")}>{delivery().recipient}</KvRow>
        <KvRow term={t("delivery-cod")}>{optionalInteger(delivery().cod)}</KvRow>
        <KvRow term={t("delivery-status")}>
          <span class={deliveryStatusBadgeClass(delivery().status)}>
            {deliveryStatusLabel(delivery().status)}
          </span>
        </KvRow>
        <KvRow term={t("delivery-detail-fencing")}>{delivery().fencing_version}</KvRow>
        <KvRow term={t("delivery-attempts")}>{delivery().attempt_count}</KvRow>
        <KvRow term={t("delivery-detail-created")}>{formatAdminTime(delivery().created_at)}</KvRow>
        <KvRow term={t("delivery-detail-updated")}>{formatAdminTime(delivery().updated_at)}</KvRow>
        <KvRow term={t("delivery-detail-claimed")}>
          {formatAdminTime(optionalText(delivery().claimed_at))}
        </KvRow>
        <KvRow term={t("delivery-detail-sending")}>
          {formatAdminTime(optionalText(delivery().sending_at))}
        </KvRow>
        <KvRow term={t("delivery-detail-completed")}>
          {formatAdminTime(optionalText(delivery().completed_at))}
        </KvRow>
        <KvRow term={t("delivery-external-reference")}>
          <TruncatedText value={optionalText(delivery().external_reference)} portal />
        </KvRow>
        <KvRow term={t("delivery-failure-code")}>{optionalText(delivery().failure_code)}</KvRow>
        <KvRow term={t("delivery-detail-reason-code")}>
          {optionalText(delivery().reason_code)}
        </KvRow>
        <KvRow term={t("delivery-detail-returned-mid")}>
          {optionalText(delivery().returned_mail_id)}
        </KvRow>
        <KvRow term={t("delivery-detail-take-required")}>
          {delivery().take_required ? t("delivery-detail-yes") : t("delivery-detail-no")}
        </KvRow>
      </dl>
    </section>
  );
}

export interface AttemptSectionProps {
  readonly attempts: readonly DeliveryAttempt[];
}

/** 冻结的 Send/Take 尝试历史；没有尝试时只显示说明。 */
export function AttemptSection(props: AttemptSectionProps): JSX.Element {
  return (
    <section class="ui-panel" aria-labelledby="delivery-detail-attempts-title">
      <h2 id="delivery-detail-attempts-title" class="ui-panel__title">
        {t("delivery-detail-attempts")}
      </h2>
      <Show
        when={props.attempts.length === 0}
        fallback={
          <DataTable
            label={t("delivery-detail-attempts")}
            layout="admin-delivery-attempts"
            widths={[9, 12, 9, 8, 12, 16, 12, 10, 12]}
            columns={ATTEMPT_COLUMNS}
            rows={props.attempts}
            rowKey={(attempt) => `${attempt.fencing_version}-${attempt.operation}`}
          />
        }
      >
        <p class="ui-panel__note">{t("delivery-detail-attempts-empty")}</p>
      </Show>
    </section>
  );
}

const ATTEMPT_COLUMNS: readonly Column<DeliveryAttempt>[] = [
  {
    label: () => t("delivery-detail-attempt-operation"),
    cell: (attempt) => (
      <>
        {attempt().operation === "send"
          ? t("delivery-detail-attempt-send")
          : t("delivery-detail-attempt-take")}
      </>
    ),
  },
  {
    label: () => t("delivery-detail-attempt-time"),
    cell: (attempt) => <>{formatAdminTime(attempt().sending_at)}</>,
  },
  {
    label: () => t("delivery-detail-attempt-fence"),
    cell: (attempt) => <>{attempt().fencing_version}</>,
  },
  {
    label: () => t("delivery-detail-attempt-world"),
    cell: (attempt) => <>{adminWorldLabel(attempt().world_id)}</>,
  },
  {
    label: () => t("delivery-detail-attempt-recipient"),
    cell: (attempt) => <TruncatedText value={optionalText(attempt().recipient)} portal />,
  },
  {
    label: () => t("delivery-detail-attempt-subject"),
    cell: (attempt) => <TruncatedText value={optionalText(attempt().subject)} portal />,
  },
  {
    label: () => t("delivery-detail-attempt-digest"),
    cell: (attempt) => <TruncatedText value={optionalText(attempt().body_digest)} portal />,
  },
  {
    label: () => t("delivery-detail-attempt-amounts"),
    cell: (attempt) => <>{attemptAmounts(attempt())}</>,
  },
  {
    label: () => t("delivery-detail-attempt-mid"),
    cell: (attempt) => <TruncatedText value={attemptMailId(attempt())} portal />,
  },
];

export interface EvidenceSectionProps {
  readonly evidence: readonly DeliveryEvidence[];
}

/** 维护流程写入的可引用 Sent 证据；观测时间与发送时间同时展示。 */
export function EvidenceSection(props: EvidenceSectionProps): JSX.Element {
  return (
    <section class="ui-panel" aria-labelledby="delivery-detail-evidence-title">
      <h2 id="delivery-detail-evidence-title" class="ui-panel__title">
        {t("delivery-detail-evidence")}
      </h2>
      <Show
        when={props.evidence.length === 0}
        fallback={
          <DataTable
            label={t("delivery-detail-evidence")}
            layout="admin-delivery-evidence"
            widths={[10, 14, 12, 20, 14, 14, 16]}
            columns={EVIDENCE_COLUMNS}
            rows={props.evidence}
            rowKey={(item) => item.reference}
          />
        }
      >
        <p class="ui-panel__note">{t("delivery-detail-evidence-empty")}</p>
      </Show>
    </section>
  );
}

const EVIDENCE_COLUMNS: readonly Column<DeliveryEvidence>[] = [
  {
    label: () => t("delivery-detail-evidence-kind"),
    cell: (item) => <>{evidenceKindLabel(item().kind)}</>,
  },
  {
    label: () => t("delivery-detail-evidence-reference"),
    cell: (item) => <TruncatedText value={item().reference} portal />,
  },
  {
    label: () => t("delivery-detail-evidence-observed"),
    cell: (item) => (
      <>
        {formatAdminTime(item().observed_at ?? "")}
        <Show when={item().sent_at !== null}>
          <div class="admin-delivery-detail__sub">{formatAdminTime(item().sent_at ?? "")}</div>
        </Show>
      </>
    ),
  },
  {
    label: () => t("delivery-detail-evidence-subject"),
    cell: (item) => <TruncatedText value={optionalText(item().subject)} portal />,
  },
  {
    label: () => t("delivery-detail-evidence-digest"),
    cell: (item) => <TruncatedText value={optionalText(item().body_digest)} portal />,
  },
  {
    label: () => t("delivery-detail-evidence-custody"),
    cell: (item) => <>{evidenceCustody(item())}</>,
  },
  {
    label: () => t("delivery-detail-evidence-receipt"),
    cell: (item) => <TruncatedText value={optionalText(item().receipt)} portal />,
  },
];

export interface CustodySectionProps {
  readonly custody: DeliveryCustody;
}

/** 当前领取托管状态；观测时间缺失时明确显示未观测。 */
export function CustodySection(props: CustodySectionProps): JSX.Element {
  const custody = () => props.custody;
  const observed = (): string =>
    custody().observed_at === null
      ? t("delivery-detail-custody-unobserved")
      : formatAdminTime(custody().observed_at ?? "");
  const collected = (): string => {
    if (custody().collected === true) {
      return t("delivery-detail-yes");
    }
    if (custody().collected === false) {
      return t("delivery-detail-no");
    }
    return t("delivery-detail-custody-unobserved");
  };
  return (
    <section class="ui-panel" aria-labelledby="delivery-detail-custody-title">
      <h2 id="delivery-detail-custody-title" class="ui-panel__title">
        {t("delivery-detail-custody")}
      </h2>
      <dl class="ui-kv">
        <KvRow term={t("delivery-detail-custody-collected")}>{collected()}</KvRow>
        <KvRow term={t("delivery-detail-custody-cod-pending")}>
          {optionalInteger(custody().cod_pending)}
        </KvRow>
        <KvRow term={t("delivery-detail-custody-remaining-credits")}>
          {optionalInteger(custody().remaining_credits)}
        </KvRow>
        <KvRow term={t("delivery-detail-custody-observed")}>{observed()}</KvRow>
        <KvRow term={t("delivery-detail-custody-confirmed")}>
          {custody().operator_confirmed_collected
            ? t("delivery-detail-yes")
            : t("delivery-detail-no")}
        </KvRow>
        <KvRow term={t("delivery-detail-custody-receipt")}>
          <Show when={custody().receipt !== null} fallback={t("value-empty")}>
            <pre class="admin-delivery-detail__receipt">{custody().receipt}</pre>
          </Show>
        </KvRow>
      </dl>
    </section>
  );
}

export interface DispositionSectionProps {
  readonly dispositions: readonly DeliveryDisposition[];
}

/** 追加式处置事实；未知种类原样显示，不推测状态。 */
export function DispositionSection(props: DispositionSectionProps): JSX.Element {
  return (
    <section class="ui-panel" aria-labelledby="delivery-detail-dispositions-title">
      <h2 id="delivery-detail-dispositions-title" class="ui-panel__title">
        {t("delivery-detail-dispositions")}
      </h2>
      <Show
        when={props.dispositions.length === 0}
        fallback={
          <DataTable
            label={t("delivery-detail-dispositions")}
            layout="admin-delivery-dispositions"
            widths={[16, 16, 22, 14, 16, 16]}
            columns={DISPOSITION_COLUMNS}
            rows={props.dispositions}
            rowKey={(item) => item.command_id}
          />
        }
      >
        <p class="ui-panel__note">{t("delivery-detail-dispositions-empty")}</p>
      </Show>
    </section>
  );
}

const DISPOSITION_COLUMNS: readonly Column<DeliveryDisposition>[] = [
  {
    label: () => t("delivery-detail-disposition-kind"),
    cell: (item) => <>{dispositionKindLabel(item().kind)}</>,
  },
  {
    label: () => t("delivery-detail-disposition-time"),
    cell: (item) => <>{formatAdminTime(item().occurred_at)}</>,
  },
  {
    label: () => t("delivery-detail-disposition-command"),
    cell: (item) => <TruncatedText value={item().command_id} portal />,
  },
  {
    label: () => t("delivery-detail-disposition-status"),
    cell: (item) => <>{dispositionStatus(item())}</>,
  },
  {
    label: () => t("delivery-detail-disposition-failure"),
    cell: (item) => (
      <TruncatedText
        value={item().failure_code ?? item().external_reference ?? t("value-empty")}
        portal
      />
    ),
  },
  {
    label: () => t("delivery-detail-disposition-actor"),
    cell: (item) => <TruncatedText value={dispositionActor(item())} portal />,
  },
];

export interface ObligationSectionProps {
  readonly obligation: DeliveryObligation | null;
  readonly recovery: DeliveryRecovery | null;
}

/** 投递来源的结算义务与恢复记录；两者各自缺失时显示各自的说明。 */
export function ObligationSection(props: ObligationSectionProps): JSX.Element {
  return (
    <>
      <section class="ui-panel" aria-labelledby="delivery-detail-obligation-title">
        <h2 id="delivery-detail-obligation-title" class="ui-panel__title">
          {t("delivery-detail-obligation")}
        </h2>
        <Show
          when={props.obligation}
          fallback={<p class="ui-panel__note">{t("delivery-detail-obligation-none")}</p>}
        >
          {(obligation) => (
            <dl class="ui-kv">
              <KvRow term={t("delivery-detail-obligation-id")}>
                <TruncatedText value={obligation().obligation_id} portal />
              </KvRow>
              <KvRow term={t("delivery-detail-obligation-auction")}>
                <TruncatedText value={obligation().auction_id} portal />
              </KvRow>
              <KvRow term={t("delivery-detail-obligation-lot")}>
                <TruncatedText value={obligation().lot_id} portal />
              </KvRow>
              <KvRow term={t("delivery-detail-obligation-world")}>
                {adminWorldLabel(obligation().world_id)}
              </KvRow>
              <KvRow term={t("delivery-detail-obligation-kind")}>
                {obligation().obligation_kind}
              </KvRow>
              <KvRow term={t("delivery-detail-obligation-state")}>
                {obligation().business_state}
              </KvRow>
              <KvRow term={t("delivery-detail-obligation-amount")}>{obligation().amount}</KvRow>
              <KvRow term={t("delivery-detail-obligation-fulfillment")}>
                {optionalText(obligation().fulfillment_state)}
              </KvRow>
              <KvRow term={t("delivery-detail-obligation-fulfillment-error")}>
                {optionalText(obligation().fulfillment_error_code)}
              </KvRow>
            </dl>
          )}
        </Show>
      </section>
      <section class="ui-panel" aria-labelledby="delivery-detail-recovery-title">
        <h2 id="delivery-detail-recovery-title" class="ui-panel__title">
          {t("delivery-detail-recovery")}
        </h2>
        <Show
          when={props.recovery}
          fallback={<p class="ui-panel__note">{t("delivery-detail-recovery-none")}</p>}
        >
          {(recovery) => (
            <dl class="ui-kv">
              <KvRow term={t("delivery-detail-recovery-id")}>
                <TruncatedText value={recovery().recovery_id} portal />
              </KvRow>
              <KvRow term={t("delivery-detail-recovery-stage")}>{recovery().stage}</KvRow>
              <KvRow term={t("delivery-detail-recovery-resolution")}>
                {optionalText(recovery().resolution)}
              </KvRow>
              <KvRow term={t("delivery-detail-recovery-deadline")}>
                {formatAdminTime(recovery().payment_deadline_at)}
              </KvRow>
              <KvRow term={t("delivery-detail-recovery-payment-obligation")}>
                <TruncatedText value={recovery().payment_obligation_id} portal />
              </KvRow>
              <KvRow term={t("delivery-detail-recovery-blocking")}>
                {optionalText(recovery().blocking_code)}
              </KvRow>
              <KvRow term={t("delivery-detail-recovery-manual-delivery")}>
                {optionalText(recovery().manual_reconcile_delivery_id)}
              </KvRow>
            </dl>
          )}
        </Show>
      </section>
    </>
  );
}
