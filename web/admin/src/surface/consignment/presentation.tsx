// 运营挂单共用的解析进度、快照选取与安全错误文案。

import type { EquipmentView, LookupProgress } from "@auction/contracts/dto/public/consignment";
import type { ListingViewV2 } from "@auction/contracts/dto/public/consignment/listing-v2";
import { Link } from "@auction/web-shared/router";
import { Time } from "@auction/web-shared/ui/components/time";
import { t } from "@auction/web-shared/ui/i18n";
import type { JSX } from "@solidjs/web";
import { For, Show } from "solid-js";

import { adminApiErrorMessage } from "../presentation";
import { listingLookupReasonKey, listingWriteErrorKey } from "./labels";

/** 只从服务端指定带快照的视图读取装备信息。 */
export function listingEquipment(view: ListingViewV2): EquipmentView | null {
  return "equipment" in view ? view.equipment : null;
}

/** 解析中的次数、下次尝试、暂停及最近的安全失败分类。 */
export function ListingProgress(props: { readonly progress: LookupProgress }): JSX.Element {
  return (
    <div class="admin-consignment-progress">
      <span>
        {t("consignment-attempts")} {props.progress.attempts}/{props.progress.max_attempts}
      </span>
      <Show when={props.progress.next_attempt_at}>
        {(next) => (
          <span>
            {t("consignment-next-attempt")} <Time value={next()} />
          </span>
        )}
      </Show>
      <Show when={props.progress.paused}>
        <span>{t("consignment-paused")}</span>
      </Show>
      <Show when={props.progress.last_reason}>
        {(reason) => <span>{t(listingLookupReasonKey(reason()))}</span>}
      </Show>
    </div>
  );
}

/** 寄售业务冲突用专用文案，其余错误用管理端的安全提示。 */
export function consignmentErrorMessage(code: string): string {
  const key = listingWriteErrorKey(code);
  if (key !== null) return t(key);
  if (code === "listing_not_found") return adminApiErrorMessage("not_found");
  if (code === "consignment_unavailable") return adminApiErrorMessage("storage_unavailable");
  return adminApiErrorMessage(code);
}

/** 运营挂单列表与订单列表共用的页面头部与视图切换导航。 */
export function ConsignmentListHeader(props: {
  readonly active: "listings" | "orders";
  readonly titleId: string;
}): JSX.Element {
  return (
    <header class="admin-consignment-list__header">
      <h1 id={props.titleId}>
        {t(props.active === "listings" ? "consignment-admin-title" : "consignment-orders-title")}
      </h1>
      <nav class="admin-consignment-list__nav" aria-label={t("consignment-admin-title")}>
        <Link
          class={[
            "admin-consignment-list__nav-link",
            { "admin-consignment-list__nav-link--active": props.active === "listings" },
          ]}
          href="/consignment"
          aria-current={props.active === "listings" ? "page" : undefined}
        >
          {t("consignment-admin-title")}
        </Link>
        <Link
          class={[
            "admin-consignment-list__nav-link",
            { "admin-consignment-list__nav-link--active": props.active === "orders" },
          ]}
          href="/consignment/orders"
          aria-current={props.active === "orders" ? "page" : undefined}
        >
          {t("consignment-orders-title")}
        </Link>
      </nav>
    </header>
  );
}

/** 寄售列表页共用的带标签下拉筛选器。 */
export function ConsignmentSelectFilter<Choice extends string>(props: {
  readonly label: string;
  readonly value: string;
  readonly options: readonly Choice[];
  readonly optionLabel: (choice: Choice) => string;
  readonly onChange: (value: string) => void;
}): JSX.Element {
  return (
    <label>
      <span>{props.label}</span>
      <select value={props.value} onChange={(event) => props.onChange(event.currentTarget.value)}>
        <option value="">{t("admin-audit-all")}</option>
        <For each={props.options} keyed={false}>
          {(choice) => <option value={choice()}>{props.optionLabel(choice())}</option>}
        </For>
      </select>
    </label>
  );
}
