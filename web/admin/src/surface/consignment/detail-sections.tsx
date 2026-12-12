// 挂单详情的安全读模型：有效状态、解析快照、运营说明和拍卖碰撞。

import type { AdminListingDetailV2 } from "@auction/contracts/dto/admin/consignment/listing-v2";
import type { EquipmentLevel, EquipmentView } from "@auction/contracts/dto/public/consignment";
import { createValueMemo } from "@auction/web-shared/reactive/memo";
import { badgeClass } from "@auction/web-shared/ui/components/badge";
import { Time } from "@auction/web-shared/ui/components/time";
import { formatCreditAmountFull } from "@auction/web-shared/ui/format";
import { t } from "@auction/web-shared/ui/i18n";
import type { JSX } from "@solidjs/web";
import { For, Show } from "solid-js";

import { adminWorldLabel } from "../presentation";
import {
  listingLookupReasonKey,
  listingModeKey,
  listingReasonKey,
  listingStateKey,
  listingViewKey,
} from "./labels";
import { ListingProgress, listingEquipment } from "./presentation";

/** 安全详情按服务端的已记录状态与当前有效状态分别展示。 */
export function ListingDetailSections(props: {
  readonly detail: AdminListingDetailV2;
}): JSX.Element {
  const record = () => props.detail.record;
  const listing = () => record().listing;
  const view = () => listing().view;
  const equipment = createValueMemo(() => listingEquipment(view()));
  const progress = createValueMemo(() => {
    const current = view();
    return current.kind === "resolving" ? current.progress : null;
  });
  const lookupFailure = createValueMemo(() => {
    const current = view();
    return current.kind === "lookup_failed" ? current.last_lookup_reason : null;
  });

  return (
    <>
      <div class="ui-panel admin-consignment-detail__record">
        <dl class="ui-kv">
          <div class="ui-kv__row">
            <dt class="ui-kv__term">{t("consignment-seller")}</dt>
            <dd class="ui-kv__value">{record().seller_name}</dd>
          </div>
          <div class="ui-kv__row">
            <dt class="ui-kv__term">{t("consignment-seller-id")}</dt>
            {/* 免登录非寄售挂单没有站内账户，卖家名是登记人自填的游戏角色名。 */}
            <dd class="ui-kv__value">
              {record().seller_user_id ?? t("consignment-seller-unverified")}
            </dd>
          </div>
          <div class="ui-kv__row">
            <dt class="ui-kv__term">{t("consignment-world")}</dt>
            <dd class="ui-kv__value">{adminWorldLabel(listing().world_id)}</dd>
          </div>
          <div class="ui-kv__row">
            <dt class="ui-kv__term">{t("consignment-eid")}</dt>
            <dd class="ui-kv__value">{listing().external_equipment_id}</dd>
          </div>
          <div class="ui-kv__row">
            <dt class="ui-kv__term">{t("consignment-mode")}</dt>
            <dd class="ui-kv__value">{t(listingModeKey(listing().mode))}</dd>
          </div>
          <div class="ui-kv__row">
            <dt class="ui-kv__term">{t("consignment-price")}</dt>
            <dd class="ui-kv__value">{formatCreditAmountFull(listing().price)}</dd>
          </div>
          <div class="ui-kv__row">
            <dt class="ui-kv__term">{t("consignment-stored-state")}</dt>
            <dd class="ui-kv__value">{t(listingStateKey(listing().stored_state))}</dd>
          </div>
          <div class="ui-kv__row">
            <dt class="ui-kv__term">{t("consignment-effective-state")}</dt>
            <dd class="ui-kv__value">
              {t(listingStateKey(listing().effective_state))}
              <Show when={listing().effective_state === "rejected"}>
                <div>{t(listingViewKey(view().kind))}</div>
              </Show>
              <Show when={listing().effective_reason}>
                {(reason) => <div>{t(listingReasonKey(reason()))}</div>}
              </Show>
              <Show when={lookupFailure()}>
                {(reason) => <div>{t(listingLookupReasonKey(reason()))}</div>}
              </Show>
              <Show when={progress()}>{(ready) => <ListingProgress progress={ready()} />}</Show>
            </dd>
          </div>
          <div class="ui-kv__row">
            <dt class="ui-kv__term">{t("delivery-detail-updated")}</dt>
            <dd class="ui-kv__value">
              <Time value={listing().updated_at} />
            </dd>
          </div>
          <div class="ui-kv__row">
            <dt class="ui-kv__term">{t("consignment-expires")}</dt>
            <dd class="ui-kv__value">
              <Time value={listing().expires_at} />
            </dd>
          </div>
          <Show when={record().hold}>
            {(hold) => (
              <>
                <div
                  class={"admin-consignment-detail__field admin-consignment-detail__field--wide"}
                >
                  <div class="ui-kv__row">
                    <dt class="ui-kv__term">{t("consignment-hold-id")}</dt>
                    <dd class="ui-kv__value">{hold().hold_id}</dd>
                  </div>
                </div>
                <div class="ui-kv__row">
                  <dt class="ui-kv__term">{t("consignment-hold-since")}</dt>
                  <dd class="ui-kv__value">
                    <Time value={hold().set_at} />
                  </dd>
                </div>
              </>
            )}
          </Show>
          <Show when={record().admin_delist_reason}>
            {(reason) => (
              <>
                <div
                  class={"admin-consignment-detail__field admin-consignment-detail__field--wide"}
                >
                  <div class="ui-kv__row">
                    <dt class="ui-kv__term">{t("consignment-delist-reason")}</dt>
                    <dd class="ui-kv__value">{reason()}</dd>
                  </div>
                </div>
              </>
            )}
          </Show>
        </dl>
      </div>
      <Show when={equipment()}>{(snapshot) => <Equipment equipment={snapshot()} />}</Show>
      <section
        class="ui-panel admin-consignment-collisions"
        aria-labelledby="consignment-collisions-title"
      >
        <h2 id="consignment-collisions-title" class="ui-panel__title">
          {t("consignment-collisions")}
        </h2>
        <Show when={props.detail.conflicts_truncated}>
          <p class="ui-panel__note">{t("consignment-truncated")}</p>
        </Show>
        <Show when={props.detail.conflicts.length > 0} fallback={<p>{t("value-empty")}</p>}>
          <ul class="admin-consignment-collisions__list">
            <For each={props.detail.conflicts} keyed={false}>
              {(conflict) => (
                <li class="admin-consignment-collisions__item">
                  <code>{conflict().lot_id}</code>
                  <Time value={conflict().detected_at} />
                </li>
              )}
            </For>
          </ul>
        </Show>
      </section>
    </>
  );
}

function levelText(level: EquipmentLevel): string {
  if (level.kind === "assigned") return String(level.value);
  // Admin 暂无未分配与魂绑等级键；属性原文及上游未确认值不作为等级标签。
  return level.kind === "soulbound" ? t("consignment-not-tradeable") : t("value-empty");
}

function Equipment(props: { readonly equipment: EquipmentView }): JSX.Element {
  return (
    <section
      class="ui-panel admin-consignment-equipment"
      aria-labelledby="consignment-equipment-title"
    >
      <header class="ui-panel__header admin-consignment-equipment__header">
        <div class="admin-consignment-equipment__identity">
          <div class="admin-consignment-equipment__title-row">
            <h2 id="consignment-equipment-title" class="ui-panel__title">
              {props.equipment.name}
            </h2>
            <div class="admin-consignment-equipment__badges">
              <span
                class={badgeClass(props.equipment.level.kind === "soulbound" ? "warn" : "neutral")}
              >
                {props.equipment.category} · {levelText(props.equipment.level)}
              </span>
              <Show when={!props.equipment.tradeable && props.equipment.level.kind !== "soulbound"}>
                <span class={badgeClass("warn")}>{t("consignment-not-tradeable")}</span>
              </Show>
            </div>
          </div>
          <Show when={props.equipment.alt_name}>
            {(name) => <p class="ui-panel__note">{name()}</p>}
          </Show>
        </div>
        <div class="admin-consignment-equipment__observed">
          <span class="admin-consignment-equipment__observed-label">
            {t("consignment-quarantine-observed-at")}
          </span>
          <span class="admin-consignment-equipment__observed-time">
            <Time value={props.equipment.observed_at} />
          </span>
        </div>
      </header>
      <Show
        when={props.equipment.stat_groups.length > 0}
        fallback={<p class="ui-panel__note">{t("value-empty")}</p>}
      >
        <div class="admin-consignment-equipment__groups">
          <For each={props.equipment.stat_groups} keyed={false}>
            {(group) => (
              <section class="ui-panel ui-panel--raised">
                <h3 class="ui-panel__title admin-consignment-equipment__group-title">
                  {group().name}
                </h3>
                <Show
                  when={group().stats.length > 0}
                  fallback={<p class="ui-panel__note">{t("value-empty")}</p>}
                >
                  <dl class="ui-kv ui-kv--stat">
                    <For each={group().stats} keyed={false}>
                      {(stat) => (
                        <div class="ui-kv__row">
                          <dt class="ui-kv__term">{stat().name}</dt>
                          <dd class="ui-kv__value">
                            {stat().value}
                            <Show when={stat().base !== null}>
                              {" "}
                              <span class="admin-consignment-equipment__stat-base">
                                ({stat().base})
                              </span>
                            </Show>
                          </dd>
                        </div>
                      )}
                    </For>
                  </dl>
                </Show>
              </section>
            )}
          </For>
        </div>
      </Show>
    </section>
  );
}
