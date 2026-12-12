// 运营订单详情：买卖双方与完整金额、各阶段，以及分页的订单证据。

import type {
  AdminOrderV2,
  OrderEvidenceItemV2,
} from "@auction/contracts/dto/admin/consignment/order-v2";
import { createCell } from "@auction/web-shared/reactive/cell";
import { createValueMemo } from "@auction/web-shared/reactive/memo";
import { createTaskResource } from "@auction/web-shared/reactive/resource";
import { unreachable } from "@auction/web-shared/result";
import type { RoutePageProps } from "@auction/web-shared/router";
import { AsyncState } from "@auction/web-shared/ui/components/async-state";
import { PageHeader } from "@auction/web-shared/ui/components/page-header";
import { Time } from "@auction/web-shared/ui/components/time";
import { formatCreditAmountFull } from "@auction/web-shared/ui/format";
import { t } from "@auction/web-shared/ui/i18n";
import type { JSX } from "@solidjs/web";
import { For, Match, Show, Switch, untrack } from "solid-js";

import { fetchAdminOrder, fetchAdminOrderEvidence } from "../../api/consignment/orders";
import { useAdminSessionHost } from "../auth/shell";
import { PendingCommandPanel } from "../pending/panel";
import { advanceCommandReload, createCommandReload, usePendingCommands } from "../pending/sources";
import { adminWorldLabel } from "../presentation";
import { RecordLoadFailure } from "../record-load-failure";
import { isRecoveryEvidence, RecoveryEvidenceFields } from "./evidence-recovery";
import {
  evidenceKeys,
  evidenceKindKey,
  orderKindKey,
  orderStateKey,
  stageKey,
} from "./order-labels";
import { consignmentErrorMessage } from "./presentation";
import { OrderResolvePanel, type ResolveFeedback, ResolveFeedbackPanel } from "./resolve";

const EVIDENCE_PAGE_SIZE = 20;

/** 路由页内切换订单时卸载旧私有视图与证据页码。 */
export function detailPage(props: RoutePageProps): JSX.Element {
  return (
    <For each={[props.params.contract_id ?? ""]} keyed={(contractId) => contractId}>
      {(contractId) => <Detail contractId={untrack(contractId)} />}
    </For>
  );
}

function Detail(props: { readonly contractId: string }): JSX.Element {
  const host = useAdminSessionHost();
  const contractId = untrack(() => props.contractId);
  const refresh = createCommandReload();
  const entity = `order:${contractId}`;
  // 宿主、反馈与未决面板留在外层常驻 Detail，避免刷新重读期间 <Match when={order()}> 卸载销毁回执与拒绝原因。
  const commands = usePendingCommands(refresh, (candidate) => candidate === entity);
  const feedback = createCell<ResolveFeedback | null>(null);
  const read = createTaskResource(
    () => refresh(),
    async (generation, context) => ({
      generation,
      result: await fetchAdminOrder(host, contractId, context.signal),
    }),
  );
  const loaded = createValueMemo(() => {
    const current = read();
    return current?.generation === refresh() ? current.result : null;
  });
  const order = createValueMemo(() => {
    const result = loaded();
    return result?.ok ? result.value : null;
  });
  const loadError = createValueMemo(() => {
    const result = loaded();
    return result !== null && !result.ok ? result.error : null;
  });

  return (
    <section class="ui-page" aria-labelledby="consignment-order-title">
      <PageHeader
        title={t("consignment-order-detail-title")}
        headingId="consignment-order-title"
        focusable={true}
        back={{ label: t("consignment-orders-title"), href: "/consignment/orders" }}
        actions={
          <Show when={order()}>
            <button type="button" class="ui-button" onClick={() => advanceCommandReload(refresh)}>
              {t("admin-record-refresh")}
            </button>
          </Show>
        }
      />
      <Show when={feedback()}>{(notice) => <ResolveFeedbackPanel feedback={notice()} />}</Show>
      <PendingCommandPanel owner={commands} />
      <Switch fallback={<AsyncState kind="loading" title={t("consignment-loading")} />}>
        <Match when={loadError()}>
          {(error) => (
            <RecordLoadFailure
              code={error()}
              message={consignmentErrorMessage(error())}
              back={{ label: t("consignment-orders-title"), href: "/consignment/orders" }}
              onRetry={() => advanceCommandReload(refresh)}
            />
          )}
        </Match>
        <Match when={order()}>
          {(current) => (
            <>
              <OrderFacts order={current()} />
              <OrderResolvePanel
                contractId={contractId}
                version={current().version}
                sale={current().kind === "sale"}
                refresh={refresh}
                commands={commands}
                feedback={feedback}
              />
              <Evidence contractId={contractId} generation={refresh} />
            </>
          )}
        </Match>
      </Switch>
    </section>
  );
}

function OrderFacts(props: { readonly order: AdminOrderV2 }): JSX.Element {
  return (
    <dl class="ui-kv">
      <div class="ui-kv__row">
        <dt class="ui-kv__term">{t("consignment-order-state")}</dt>
        <dd class="ui-kv__value">{t(orderStateKey(props.order.order_state))}</dd>
      </div>
      <div class="ui-kv__row">
        <dt class="ui-kv__term">{t("consignment-order-kind")}</dt>
        <dd class="ui-kv__value">{t(orderKindKey(props.order.kind))}</dd>
      </div>
      <div class="ui-kv__row">
        <dt class="ui-kv__term">{t("consignment-world")}</dt>
        <dd class="ui-kv__value">{adminWorldLabel(props.order.world)}</dd>
      </div>
      <div class="ui-kv__row">
        <dt class="ui-kv__term">{t("consignment-seller")}</dt>
        <dd class="ui-kv__value">{props.order.seller_name}</dd>
      </div>
      <Show when={props.order.buyer_name}>
        {(name) => (
          <div class="ui-kv__row">
            <dt class="ui-kv__term">{t("consignment-buyer")}</dt>
            <dd class="ui-kv__value">{name()}</dd>
          </div>
        )}
      </Show>
      <Show when={props.order.price}>
        {(price) => (
          <div class="ui-kv__row">
            <dt class="ui-kv__term">{t("consignment-price")}</dt>
            <dd class="ui-kv__value">{formatCreditAmountFull(price())}</dd>
          </div>
        )}
      </Show>
      <Show when={props.order.fee !== null}>
        <div class="ui-kv__row">
          <dt class="ui-kv__term">{t("consignment-order-fee")}</dt>
          <dd class="ui-kv__value">{formatCreditAmountFull(props.order.fee ?? 0)}</dd>
        </div>
      </Show>
      <Show when={props.order.seller_amount}>
        {(amount) => (
          <div class="ui-kv__row">
            <dt class="ui-kv__term">{t("consignment-order-seller-amount")}</dt>
            <dd class="ui-kv__value">{formatCreditAmountFull(amount())}</dd>
          </div>
        )}
      </Show>
      <Show when={props.order.deadline_at}>
        {(deadline) => (
          <div class="ui-kv__row">
            <dt class="ui-kv__term">{t("consignment-order-deadline")}</dt>
            <dd class="ui-kv__value">
              <Time value={deadline()} />
            </dd>
          </div>
        )}
      </Show>
      <div class="ui-kv__row">
        <dt class="ui-kv__term">{t("consignment-order-stage-delivery")}</dt>
        <dd class="ui-kv__value">{t(stageKey(props.order.delivery_stage))}</dd>
      </div>
      <div class="ui-kv__row">
        <dt class="ui-kv__term">{t("consignment-order-stage-payment")}</dt>
        <dd class="ui-kv__value">{t(stageKey(props.order.payment_stage))}</dd>
      </div>
      <div class="ui-kv__row">
        <dt class="ui-kv__term">{t("consignment-order-stage-payout")}</dt>
        <dd class="ui-kv__value">{t(stageKey(props.order.payout_stage))}</dd>
      </div>
      <div class="ui-kv__row">
        <dt class="ui-kv__term">{t("consignment-order-stage-refund")}</dt>
        <dd class="ui-kv__value">{t(stageKey(props.order.refund_stage))}</dd>
      </div>
      <div class="ui-kv__row">
        <dt class="ui-kv__term">{t("delivery-detail-updated")}</dt>
        <dd class="ui-kv__value">
          <Time value={props.order.updated_at} />
        </dd>
      </div>
    </dl>
  );
}

function Evidence(props: {
  readonly contractId: string;
  readonly generation: () => number;
}): JSX.Element {
  const host = useAdminSessionHost();
  const page = createCell(1);
  const read = createTaskResource(
    () => ({ page: page(), generation: props.generation() }),
    async (request, context) => ({
      request,
      result: await fetchAdminOrderEvidence(
        host,
        props.contractId,
        request.page,
        EVIDENCE_PAGE_SIZE,
        context.signal,
      ),
    }),
  );
  const current = createValueMemo(() => {
    const loaded = read();
    return loaded?.request.page === page() && loaded.request.generation === props.generation()
      ? loaded.result
      : null;
  });
  const evidence = createValueMemo(() => {
    const result = current();
    return result?.ok ? result.value : null;
  });
  const failure = createValueMemo(() => {
    const result = current();
    return result !== null && !result.ok ? result.error : null;
  });

  return (
    <section class="admin-consignment-detail__evidence">
      <h2>{t("consignment-order-evidence")}</h2>
      <Switch
        fallback={<AsyncState kind="loading" variant="embedded" title={t("consignment-loading")} />}
      >
        <Match when={failure()}>
          {(error) => (
            <AsyncState kind="error" variant="embedded" title={consignmentErrorMessage(error())} />
          )}
        </Match>
        <Match when={evidence()}>
          {(ready) => (
            <>
              <Show
                when={ready().items.length > 0}
                fallback={
                  <AsyncState
                    kind="empty"
                    variant="embedded"
                    title={t("consignment-order-evidence-empty")}
                  />
                }
              >
                <ul class="admin-consignment-detail__evidence-list">
                  <For each={keyedEvidenceItems(ready().items)} keyed={(entry) => entry.key}>
                    {(entry) => <EvidenceItem item={entry().item} />}
                  </For>
                </ul>
              </Show>
              <div class="admin-consignment-detail__evidence-pager">
                <button
                  class="ui-button"
                  type="button"
                  disabled={page() <= 1}
                  onClick={() => page.set(page.peek() - 1)}
                >
                  {t("admin-pagination-previous")}
                </button>
                <span>{t("admin-pagination-total", { count: String(ready().total) })}</span>
                <button
                  class="ui-button"
                  type="button"
                  disabled={ready().page * ready().page_size >= ready().total}
                  onClick={() => page.set(page.peek() + 1)}
                >
                  {t("admin-pagination-next")}
                </button>
              </div>
            </>
          )}
        </Match>
      </Switch>
    </section>
  );
}

function Field(props: { readonly label: string; readonly children: JSX.Element }): JSX.Element {
  return (
    <span>
      {props.label}: {props.children}
    </span>
  );
}

/** 证据条目只展示 ID、阶段、金额、摘要与时刻；摘要截到前 12 位便于核对。 */
function EvidenceItem(props: { readonly item: OrderEvidenceItemV2 }): JSX.Element {
  const item = () => props.item;
  return (
    <li class="admin-consignment-detail__evidence-item">
      <strong>{t(evidenceKindKey(item().kind))}</strong>
      <EvidenceFields item={item()} />
    </li>
  );
}

/** 为本页证据条目分配无碰撞稳定键；重复的基础键按出现序号区分。 */
function keyedEvidenceItems(
  items: readonly OrderEvidenceItemV2[],
): readonly { readonly key: string; readonly item: OrderEvidenceItemV2 }[] {
  const seen = new Map<string, number>();
  return items.map((item) => {
    const base = evidenceItemKey(item);
    const count = seen.get(base) ?? 0;
    seen.set(base, count + 1);
    return { key: count === 0 ? base : `${base}#${count}`, item };
  });
}

/** 证据行的基础稳定键；同类重复条目没有独立 ID，按种类与判别字段区分。 */
function evidenceItemKey(item: OrderEvidenceItemV2): string {
  switch (item.kind) {
    case "round":
      return `round:${item.round_id}`;
    case "attempt":
      return `attempt:${item.attempt_id}`;
    case "return_take":
      return `return_take:${item.intake_id}:${item.work_id}`;
    case "observation":
      return `observation:${item.observation_id}:${item.category}:${item.observed_at}`;
    case "cash_use":
      return `cash_use:${item.purpose}:${item.state}:${item.amount}`;
    case "blocker":
      return `blocker:${item.blocker}:${item.since}`;
    case "closure":
      return `closure:${item.closure_kind}:${item.closed_at}`;
    case "resolution":
      return `resolution:${item.resolution_id}`;
    case "recheck":
      return `recheck:${item.work_id}`;
    default:
      return unreachable(item);
  }
}

function EvidenceFields(props: { readonly item: OrderEvidenceItemV2 }): JSX.Element {
  return (
    <Switch>
      <Match when={isRecoveryEvidence(props.item) ? props.item : null}>
        {(recovery) => <RecoveryEvidenceFields item={recovery()} />}
      </Match>
      <Match when={props.item.kind === "round" ? props.item : null}>
        {(round) => (
          <>
            <Field label={t("consignment-evidence-field-round")}>{round().round_number}</Field>
            <Field label={t("consignment-evidence-field-leg")}>
              {t(evidenceKeys.leg(round().leg))}
            </Field>
            <Field label={t("consignment-order-stage-delivery")}>
              {t(stageKey(round().delivery_stage))}
            </Field>
            <Time value={round().created_at} />
          </>
        )}
      </Match>
      <Match when={props.item.kind === "attempt" ? props.item : null}>
        {(attempt) => (
          <>
            <Field label={t("consignment-evidence-field-fence")}>{attempt().fence}</Field>
            <Field label={t("consignment-evidence-field-write-started")}>
              {attempt().write_started
                ? t("consignment-evidence-yes")
                : t("consignment-evidence-no")}
            </Field>
            <Field label={t("consignment-order-stage-delivery")}>
              {t(stageKey(attempt().delivery_stage))}
            </Field>
          </>
        )}
      </Match>
      <Match when={props.item.kind === "return_take" ? props.item : null}>
        {(returnTake) => (
          <>
            <Field label={t("consignment-evidence-field-take-state")}>
              {t(evidenceKeys.take(returnTake().state))}
            </Field>
            <Show when={returnTake().fence}>
              {(fence) => <Field label={t("consignment-evidence-field-fence")}>{fence()}</Field>}
            </Show>
          </>
        )}
      </Match>
      <Match when={props.item.kind === "observation" ? props.item : null}>
        {(observation) => (
          <>
            <Field label={t("consignment-evidence-field-category")}>
              {t(evidenceKeys.category(observation().category))}
            </Field>
            <Field label={t("consignment-evidence-field-conclusion")}>
              {t(evidenceKeys.conclusion(observation().conclusion))}
            </Field>
            <Field label={t("consignment-evidence-field-digest")}>
              {observation().digest.slice(0, 12)}
            </Field>
            <Time value={observation().observed_at} />
          </>
        )}
      </Match>
      <Match when={props.item.kind === "cash_use" ? props.item : null}>
        {(cashUse) => (
          <>
            <Field label={t("consignment-evidence-field-purpose")}>
              {t(evidenceKeys.purpose(cashUse().purpose))}
            </Field>
            <Field label={t("consignment-order-stage-payout")}>
              {t(stageKey(cashUse().state))}
            </Field>
            <Field label={t("consignment-evidence-field-amount")}>
              {formatCreditAmountFull(cashUse().amount)}
            </Field>
          </>
        )}
      </Match>
      <Match when={props.item.kind === "blocker" ? props.item : null}>
        {(blocker) => (
          <>
            <Field label={t("consignment-evidence-field-blocker")}>
              {t(evidenceKeys.blocker(blocker().blocker))}
            </Field>
            <Field label={t("consignment-evidence-field-resolved")}>
              {blocker().resolved ? t("consignment-evidence-yes") : t("consignment-evidence-no")}
            </Field>
            <Time value={blocker().since} />
          </>
        )}
      </Match>
    </Switch>
  );
}
