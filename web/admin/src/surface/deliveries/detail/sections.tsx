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
import { TableColumns } from "@auction/web-shared/ui/components/table-columns";
import { TruncatedText } from "@auction/web-shared/ui/components/truncated-text";
import { t } from "@auction/web-shared/ui/i18n";
import type { JSX } from "@solidjs/web";
import { For, Show } from "solid-js";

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
        <div class="ui-kv__row">
          <dt class="ui-kv__term">{t("delivery-id")}</dt>
          <dd class="ui-kv__value admin-delivery-detail__id">{delivery().id}</dd>
        </div>
        <div class="ui-kv__row">
          <dt class="ui-kv__term">{t("delivery-type")}</dt>
          <dd class="ui-kv__value">{deliveryDisplayType(delivery().origin_kind)}</dd>
        </div>
        <div class="ui-kv__row">
          <dt class="ui-kv__term">{t("delivery-origin-id")}</dt>
          <dd class="ui-kv__value">
            <TruncatedText value={delivery().origin_id} portal />
          </dd>
        </div>
        {/* 结算退件 Take 由退件案件推进；投递台不提供人工动作，处理入口在案件页。 */}
        <Show when={settlementReturnCase(delivery().origin_kind, delivery().origin_id)}>
          {(caseId) => (
            <>
              <div class="ui-kv__row">
                <dt class="ui-kv__term">{t("delivery-detail-settlement-return")}</dt>
                <dd class="ui-kv__value">
                  <Link href={`/settlement-returns/${caseId()}`}>
                    {t("delivery-detail-settlement-return-open")}
                  </Link>
                </dd>
              </div>
            </>
          )}
        </Show>
        <div class="ui-kv__row">
          <dt class="ui-kv__term">{t("delivery-to")}</dt>
          <dd class="ui-kv__value">{delivery().recipient}</dd>
        </div>
        <div class="ui-kv__row">
          <dt class="ui-kv__term">{t("delivery-cod")}</dt>
          <dd class="ui-kv__value">{optionalInteger(delivery().cod)}</dd>
        </div>
        <div class="ui-kv__row">
          <dt class="ui-kv__term">{t("delivery-status")}</dt>
          <dd class="ui-kv__value">
            <span class={deliveryStatusBadgeClass(delivery().status)}>
              {deliveryStatusLabel(delivery().status)}
            </span>
          </dd>
        </div>
        <div class="ui-kv__row">
          <dt class="ui-kv__term">{t("delivery-detail-fencing")}</dt>
          <dd class="ui-kv__value">{delivery().fencing_version}</dd>
        </div>
        <div class="ui-kv__row">
          <dt class="ui-kv__term">{t("delivery-attempts")}</dt>
          <dd class="ui-kv__value">{delivery().attempt_count}</dd>
        </div>
        <div class="ui-kv__row">
          <dt class="ui-kv__term">{t("delivery-detail-created")}</dt>
          <dd class="ui-kv__value">{formatAdminTime(delivery().created_at)}</dd>
        </div>
        <div class="ui-kv__row">
          <dt class="ui-kv__term">{t("delivery-detail-updated")}</dt>
          <dd class="ui-kv__value">{formatAdminTime(delivery().updated_at)}</dd>
        </div>
        <div class="ui-kv__row">
          <dt class="ui-kv__term">{t("delivery-detail-claimed")}</dt>
          <dd class="ui-kv__value">{formatAdminTime(optionalText(delivery().claimed_at))}</dd>
        </div>
        <div class="ui-kv__row">
          <dt class="ui-kv__term">{t("delivery-detail-sending")}</dt>
          <dd class="ui-kv__value">{formatAdminTime(optionalText(delivery().sending_at))}</dd>
        </div>
        <div class="ui-kv__row">
          <dt class="ui-kv__term">{t("delivery-detail-completed")}</dt>
          <dd class="ui-kv__value">{formatAdminTime(optionalText(delivery().completed_at))}</dd>
        </div>
        <div class="ui-kv__row">
          <dt class="ui-kv__term">{t("delivery-external-reference")}</dt>
          <dd class="ui-kv__value">
            <TruncatedText value={optionalText(delivery().external_reference)} portal />
          </dd>
        </div>
        <div class="ui-kv__row">
          <dt class="ui-kv__term">{t("delivery-failure-code")}</dt>
          <dd class="ui-kv__value">{optionalText(delivery().failure_code)}</dd>
        </div>
        <div class="ui-kv__row">
          <dt class="ui-kv__term">{t("delivery-detail-reason-code")}</dt>
          <dd class="ui-kv__value">{optionalText(delivery().reason_code)}</dd>
        </div>
        <div class="ui-kv__row">
          <dt class="ui-kv__term">{t("delivery-detail-returned-mid")}</dt>
          <dd class="ui-kv__value">{optionalText(delivery().returned_mail_id)}</dd>
        </div>
        <div class="ui-kv__row">
          <dt class="ui-kv__term">{t("delivery-detail-take-required")}</dt>
          <dd class="ui-kv__value">
            {delivery().take_required ? t("delivery-detail-yes") : t("delivery-detail-no")}
          </dd>
        </div>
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
          <div class="ui-table-wrap">
            <table class="ui-table ui-card-table" aria-label={t("delivery-detail-attempts")}>
              <TableColumns
                layout="admin-delivery-attempts"
                widths={[9, 12, 9, 8, 12, 16, 12, 10, 12]}
              />
              <thead>
                <tr>
                  <th scope="col">{t("delivery-detail-attempt-operation")}</th>
                  <th scope="col">{t("delivery-detail-attempt-time")}</th>
                  <th scope="col">{t("delivery-detail-attempt-fence")}</th>
                  <th scope="col">{t("delivery-detail-attempt-world")}</th>
                  <th scope="col">{t("delivery-detail-attempt-recipient")}</th>
                  <th scope="col">{t("delivery-detail-attempt-subject")}</th>
                  <th scope="col">{t("delivery-detail-attempt-digest")}</th>
                  <th scope="col">{t("delivery-detail-attempt-amounts")}</th>
                  <th scope="col">{t("delivery-detail-attempt-mid")}</th>
                </tr>
              </thead>
              <tbody>
                <For
                  each={props.attempts}
                  keyed={(attempt) => `${attempt.fencing_version}-${attempt.operation}`}
                >
                  {(attempt) => (
                    <tr>
                      <td data-label={t("delivery-detail-attempt-operation")}>
                        {attempt().operation === "send"
                          ? t("delivery-detail-attempt-send")
                          : t("delivery-detail-attempt-take")}
                      </td>
                      <td data-label={t("delivery-detail-attempt-time")}>
                        {formatAdminTime(attempt().sending_at)}
                      </td>
                      <td data-label={t("delivery-detail-attempt-fence")}>
                        {attempt().fencing_version}
                      </td>
                      <td data-label={t("delivery-detail-attempt-world")}>
                        {adminWorldLabel(attempt().world_id)}
                      </td>
                      <td data-label={t("delivery-detail-attempt-recipient")}>
                        <TruncatedText value={optionalText(attempt().recipient)} portal />
                      </td>
                      <td data-label={t("delivery-detail-attempt-subject")}>
                        <TruncatedText value={optionalText(attempt().subject)} portal />
                      </td>
                      <td data-label={t("delivery-detail-attempt-digest")}>
                        <TruncatedText value={optionalText(attempt().body_digest)} portal />
                      </td>
                      <td data-label={t("delivery-detail-attempt-amounts")}>
                        {attemptAmounts(attempt())}
                      </td>
                      <td data-label={t("delivery-detail-attempt-mid")}>
                        <TruncatedText value={attemptMailId(attempt())} portal />
                      </td>
                    </tr>
                  )}
                </For>
              </tbody>
            </table>
          </div>
        }
      >
        <p class="ui-panel__note">{t("delivery-detail-attempts-empty")}</p>
      </Show>
    </section>
  );
}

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
          <div class="ui-table-wrap">
            <table class="ui-table ui-card-table" aria-label={t("delivery-detail-evidence")}>
              <TableColumns
                layout="admin-delivery-evidence"
                widths={[10, 14, 12, 20, 14, 14, 16]}
              />
              <thead>
                <tr>
                  <th scope="col">{t("delivery-detail-evidence-kind")}</th>
                  <th scope="col">{t("delivery-detail-evidence-reference")}</th>
                  <th scope="col">{t("delivery-detail-evidence-observed")}</th>
                  <th scope="col">{t("delivery-detail-evidence-subject")}</th>
                  <th scope="col">{t("delivery-detail-evidence-digest")}</th>
                  <th scope="col">{t("delivery-detail-evidence-custody")}</th>
                  <th scope="col">{t("delivery-detail-evidence-receipt")}</th>
                </tr>
              </thead>
              <tbody>
                <For each={props.evidence} keyed={(item) => item.reference}>
                  {(item) => (
                    <tr>
                      <td data-label={t("delivery-detail-evidence-kind")}>
                        {evidenceKindLabel(item().kind)}
                      </td>
                      <td data-label={t("delivery-detail-evidence-reference")}>
                        <TruncatedText value={item().reference} portal />
                      </td>
                      <td data-label={t("delivery-detail-evidence-observed")}>
                        {formatAdminTime(item().observed_at ?? "")}
                        <Show when={item().sent_at !== null}>
                          <div class="admin-delivery-detail__sub">
                            {formatAdminTime(item().sent_at ?? "")}
                          </div>
                        </Show>
                      </td>
                      <td data-label={t("delivery-detail-evidence-subject")}>
                        <TruncatedText value={optionalText(item().subject)} portal />
                      </td>
                      <td data-label={t("delivery-detail-evidence-digest")}>
                        <TruncatedText value={optionalText(item().body_digest)} portal />
                      </td>
                      <td data-label={t("delivery-detail-evidence-custody")}>
                        {evidenceCustody(item())}
                      </td>
                      <td data-label={t("delivery-detail-evidence-receipt")}>
                        <TruncatedText value={optionalText(item().receipt)} portal />
                      </td>
                    </tr>
                  )}
                </For>
              </tbody>
            </table>
          </div>
        }
      >
        <p class="ui-panel__note">{t("delivery-detail-evidence-empty")}</p>
      </Show>
    </section>
  );
}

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
        <div class="ui-kv__row">
          <dt class="ui-kv__term">{t("delivery-detail-custody-collected")}</dt>
          <dd class="ui-kv__value">{collected()}</dd>
        </div>
        <div class="ui-kv__row">
          <dt class="ui-kv__term">{t("delivery-detail-custody-cod-pending")}</dt>
          <dd class="ui-kv__value">{optionalInteger(custody().cod_pending)}</dd>
        </div>
        <div class="ui-kv__row">
          <dt class="ui-kv__term">{t("delivery-detail-custody-remaining-credits")}</dt>
          <dd class="ui-kv__value">{optionalInteger(custody().remaining_credits)}</dd>
        </div>
        <div class="ui-kv__row">
          <dt class="ui-kv__term">{t("delivery-detail-custody-observed")}</dt>
          <dd class="ui-kv__value">{observed()}</dd>
        </div>
        <div class="ui-kv__row">
          <dt class="ui-kv__term">{t("delivery-detail-custody-confirmed")}</dt>
          <dd class="ui-kv__value">
            {custody().operator_confirmed_collected
              ? t("delivery-detail-yes")
              : t("delivery-detail-no")}
          </dd>
        </div>
        <div class="ui-kv__row">
          <dt class="ui-kv__term">{t("delivery-detail-custody-receipt")}</dt>
          <dd class="ui-kv__value">
            <Show when={custody().receipt !== null} fallback={t("value-empty")}>
              <pre class="admin-delivery-detail__receipt">{custody().receipt}</pre>
            </Show>
          </dd>
        </div>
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
          <div class="ui-table-wrap">
            <table class="ui-table ui-card-table" aria-label={t("delivery-detail-dispositions")}>
              <TableColumns
                layout="admin-delivery-dispositions"
                widths={[16, 16, 22, 14, 16, 16]}
              />
              <thead>
                <tr>
                  <th scope="col">{t("delivery-detail-disposition-kind")}</th>
                  <th scope="col">{t("delivery-detail-disposition-time")}</th>
                  <th scope="col">{t("delivery-detail-disposition-command")}</th>
                  <th scope="col">{t("delivery-detail-disposition-status")}</th>
                  <th scope="col">{t("delivery-detail-disposition-failure")}</th>
                  <th scope="col">{t("delivery-detail-disposition-actor")}</th>
                </tr>
              </thead>
              <tbody>
                <For each={props.dispositions} keyed={(item) => item.command_id}>
                  {(item) => (
                    <tr>
                      <td data-label={t("delivery-detail-disposition-kind")}>
                        {dispositionKindLabel(item().kind)}
                      </td>
                      <td data-label={t("delivery-detail-disposition-time")}>
                        {formatAdminTime(item().occurred_at)}
                      </td>
                      <td data-label={t("delivery-detail-disposition-command")}>
                        <TruncatedText value={item().command_id} portal />
                      </td>
                      <td data-label={t("delivery-detail-disposition-status")}>
                        {dispositionStatus(item())}
                      </td>
                      <td data-label={t("delivery-detail-disposition-failure")}>
                        <TruncatedText
                          value={
                            item().failure_code ?? item().external_reference ?? t("value-empty")
                          }
                          portal
                        />
                      </td>
                      <td data-label={t("delivery-detail-disposition-actor")}>
                        <TruncatedText value={dispositionActor(item())} portal />
                      </td>
                    </tr>
                  )}
                </For>
              </tbody>
            </table>
          </div>
        }
      >
        <p class="ui-panel__note">{t("delivery-detail-dispositions-empty")}</p>
      </Show>
    </section>
  );
}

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
              <div class="ui-kv__row">
                <dt class="ui-kv__term">{t("delivery-detail-obligation-id")}</dt>
                <dd class="ui-kv__value">
                  <TruncatedText value={obligation().obligation_id} portal />
                </dd>
              </div>
              <div class="ui-kv__row">
                <dt class="ui-kv__term">{t("delivery-detail-obligation-auction")}</dt>
                <dd class="ui-kv__value">
                  <TruncatedText value={obligation().auction_id} portal />
                </dd>
              </div>
              <div class="ui-kv__row">
                <dt class="ui-kv__term">{t("delivery-detail-obligation-lot")}</dt>
                <dd class="ui-kv__value">
                  <TruncatedText value={obligation().lot_id} portal />
                </dd>
              </div>
              <div class="ui-kv__row">
                <dt class="ui-kv__term">{t("delivery-detail-obligation-world")}</dt>
                <dd class="ui-kv__value">{adminWorldLabel(obligation().world_id)}</dd>
              </div>
              <div class="ui-kv__row">
                <dt class="ui-kv__term">{t("delivery-detail-obligation-kind")}</dt>
                <dd class="ui-kv__value">{obligation().obligation_kind}</dd>
              </div>
              <div class="ui-kv__row">
                <dt class="ui-kv__term">{t("delivery-detail-obligation-state")}</dt>
                <dd class="ui-kv__value">{obligation().business_state}</dd>
              </div>
              <div class="ui-kv__row">
                <dt class="ui-kv__term">{t("delivery-detail-obligation-amount")}</dt>
                <dd class="ui-kv__value">{obligation().amount}</dd>
              </div>
              <div class="ui-kv__row">
                <dt class="ui-kv__term">{t("delivery-detail-obligation-fulfillment")}</dt>
                <dd class="ui-kv__value">{optionalText(obligation().fulfillment_state)}</dd>
              </div>
              <div class="ui-kv__row">
                <dt class="ui-kv__term">{t("delivery-detail-obligation-fulfillment-error")}</dt>
                <dd class="ui-kv__value">{optionalText(obligation().fulfillment_error_code)}</dd>
              </div>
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
              <div class="ui-kv__row">
                <dt class="ui-kv__term">{t("delivery-detail-recovery-id")}</dt>
                <dd class="ui-kv__value">
                  <TruncatedText value={recovery().recovery_id} portal />
                </dd>
              </div>
              <div class="ui-kv__row">
                <dt class="ui-kv__term">{t("delivery-detail-recovery-stage")}</dt>
                <dd class="ui-kv__value">{recovery().stage}</dd>
              </div>
              <div class="ui-kv__row">
                <dt class="ui-kv__term">{t("delivery-detail-recovery-resolution")}</dt>
                <dd class="ui-kv__value">{optionalText(recovery().resolution)}</dd>
              </div>
              <div class="ui-kv__row">
                <dt class="ui-kv__term">{t("delivery-detail-recovery-deadline")}</dt>
                <dd class="ui-kv__value">{formatAdminTime(recovery().payment_deadline_at)}</dd>
              </div>
              <div class="ui-kv__row">
                <dt class="ui-kv__term">{t("delivery-detail-recovery-payment-obligation")}</dt>
                <dd class="ui-kv__value">
                  <TruncatedText value={recovery().payment_obligation_id} portal />
                </dd>
              </div>
              <div class="ui-kv__row">
                <dt class="ui-kv__term">{t("delivery-detail-recovery-blocking")}</dt>
                <dd class="ui-kv__value">{optionalText(recovery().blocking_code)}</dd>
              </div>
              <div class="ui-kv__row">
                <dt class="ui-kv__term">{t("delivery-detail-recovery-manual-delivery")}</dt>
                <dd class="ui-kv__value">
                  {optionalText(recovery().manual_reconcile_delivery_id)}
                </dd>
              </div>
            </dl>
          )}
        </Show>
      </section>
    </>
  );
}
