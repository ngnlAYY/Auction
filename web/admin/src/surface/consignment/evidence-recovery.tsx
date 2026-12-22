// 订单证据的恢复段：Sale 封闭事实、Admin 处置记录与复核工作。
// 只展示 ID、动作与时刻；这里没有金额，也没有任何装备 key、预约码或原信正文（不变量 7）。

import type { OrderEvidenceItemV2 } from "@auction/contracts/dto/admin/consignment/order-v2";
import { Time } from "@auction/web-shared/ui/components/time";
import { t } from "@auction/web-shared/ui/i18n";
import type { JSX } from "@solidjs/web";
import { Match, Switch } from "solid-js";

import { evidenceKeys } from "./order-labels";

type RecoveryItem = Extract<OrderEvidenceItemV2, { kind: "closure" | "resolution" | "recheck" }>;

/** 本段证据的类别判定，供订单详情把条目分流到本组件。 */
export function isRecoveryEvidence(item: OrderEvidenceItemV2): item is RecoveryItem {
  return item.kind === "closure" || item.kind === "resolution" || item.kind === "recheck";
}

/** 证据条目里的一段“标签: 值”文字。 */
export function Field(props: {
  readonly label: string;
  readonly children: JSX.Element;
}): JSX.Element {
  return (
    <span>
      {props.label}: {props.children}
    </span>
  );
}

/** 恢复段条目的字段；ID 只作为核对线索显示。 */
export function RecoveryEvidenceFields(props: { readonly item: RecoveryItem }): JSX.Element {
  return (
    <Switch>
      <Match when={props.item.kind === "closure" ? props.item : null}>
        {(closure) => (
          <>
            <Field label={t("consignment-evidence-field-closure")}>
              {t(evidenceKeys.closure(closure().closure_kind))}
            </Field>
            <Time value={closure().closed_at} />
          </>
        )}
      </Match>
      <Match when={props.item.kind === "resolution" ? props.item : null}>
        {(resolution) => (
          <>
            <Field label={t("consignment-evidence-field-action")}>
              {t(evidenceKeys.action(resolution().action))}
            </Field>
            <Field label={t("consignment-evidence-field-evidence-id")}>
              <code>{resolution().evidence_id}</code>
            </Field>
            <Time value={resolution().resolved_at} />
          </>
        )}
      </Match>
      <Match when={props.item.kind === "recheck" ? props.item : null}>
        {(recheck) => (
          <>
            <Field label={t("consignment-evidence-field-work-id")}>
              <code>{recheck().work_id}</code>
            </Field>
            <Time value={recheck().requested_at} />
          </>
        )}
      </Match>
    </Switch>
  );
}
