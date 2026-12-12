// 独立的公开挂单详情与安全装备快照。

import type {
  EquipmentStat,
  EquipmentView,
} from "@auction/contracts/dto/public/consignment/catalog";
import { createValueMemo } from "@auction/web-shared/reactive/memo";
import { createTaskResource } from "@auction/web-shared/reactive/resource";
import { Link, type RoutePageProps } from "@auction/web-shared/router";
import { AsyncState } from "@auction/web-shared/ui/components/async-state";
import { Time } from "@auction/web-shared/ui/components/time";
import { t } from "@auction/web-shared/ui/i18n";
import type { JSX } from "@solidjs/web";
import { For, Match, Show, Switch, useContext } from "solid-js";

import { fetchConsignmentDetailV2 } from "../../api/consignment-orders";
import { statValueLabel } from "../catalog/detail/stat-format";
import { catalogCategoryKey, catalogCategoryLabel } from "../catalog/presentation";
import { PublicCommandOwnerContext, PublicSessionResourceContext } from "../index";
import { currentSessionConfirmation } from "../shell/session-authority";
import { consignmentEnabled, useConsignmentCapability } from "./capability";
import { ListingCommentsPanel } from "./comments-panel";
import { ListingOffersPanel } from "./offer-panel";
import { purchaseHref } from "./order-labels";
import { BackLink, LoginPrompt } from "./private-page";
import {
  ConsignmentCapabilityGate,
  ConsignmentReadNotice,
  consignmentLevelLabel,
  ListingFacts,
  ModeNotice,
  publicListingStateLabel,
} from "./read-view";
import { useConsignmentRefresh } from "./refresh";

/** 寄售属性只有来源值和可空 base；不合成拍卖 roll。 */
export function consignmentStatLabel(stat: EquipmentStat): string {
  return statValueLabel(String(stat.value), stat.base, null);
}

/** 安全装备投影，供公开详情、列表预览抽屉、本人详情与购买确认复用。 */
export function EquipmentPanel(props: {
  readonly equipment: EquipmentView;
  readonly hideTitle?: boolean;
}): JSX.Element {
  const categoryLabel = () => catalogCategoryLabel(catalogCategoryKey(props.equipment.category));

  return (
    <section class="public-consignment-listing__equipment">
      <header class="public-consignment-equipment__header">
        <div class="public-consignment-equipment__badges">
          <span class="public-consignment-badge public-consignment-equipment__category-badge">
            {categoryLabel()}
          </span>
          <Show when={!props.equipment.tradeable}>
            <span class="public-consignment-badge public-consignment-badge--untradeable">
              {t("consignment-not-tradeable")}
            </span>
          </Show>
        </div>
        <Show when={!props.hideTitle}>
          <h2 class="public-consignment-equipment__title">{props.equipment.name}</h2>
        </Show>
        <Show when={props.equipment.alt_name}>
          {(name) => <p class="public-consignment-equipment__alt-name">{name()}</p>}
        </Show>
      </header>
      <dl class="public-consignment-listing__facts public-consignment-equipment__meta">
        <div>
          <dt>{t("consignment-category")}</dt>
          <dd>{categoryLabel()}</dd>
        </div>
        <div>
          <dt>{t("equipment-level")}</dt>
          <dd>{consignmentLevelLabel(props.equipment.level)}</dd>
        </div>
        <div>
          <dt>{t("consignment-source-time")}</dt>
          <dd>
            <Time value={props.equipment.observed_at} />
          </dd>
        </div>
      </dl>
      <Show when={props.equipment.stat_groups.length > 0}>
        <section class="public-consignment-equipment__stats" aria-label={t("equipment-stats")}>
          <h3 class="public-consignment-equipment__section-title">{t("equipment-stats")}</h3>
          <div class="public-consignment-equipment__groups">
            <For each={props.equipment.stat_groups} keyed={false}>
              {(group) => (
                <section class="public-consignment-listing__stat-group">
                  <h4 class="public-consignment-equipment__group-title">{group().name}</h4>
                  <dl class="public-consignment-equipment__stat-list">
                    <For each={group().stats} keyed={false}>
                      {(stat) => (
                        <div class="public-consignment-equipment__stat-row">
                          <dt>{stat().name}</dt>
                          {/* 两个 span 间不插空格文本节点，保证 DOMText 不变量与旧测试口径一致；间距由 CSS gap 控制。 */}
                          <dd class="public-consignment-equipment__stat-dd">
                            <span class="public-consignment-equipment__stat-value">
                              {String(stat().value)}
                            </span>
                            <Show when={stat().base !== null}>
                              <span class="public-consignment-equipment__stat-base">
                                {statValueLabel("", stat().base, null)}
                              </span>
                            </Show>
                          </dd>
                        </div>
                      )}
                    </For>
                  </dl>
                </section>
              )}
            </For>
          </div>
        </section>
      </Show>
    </section>
  );
}

function optionalSession() {
  try {
    return useContext(PublicSessionResourceContext);
  } catch {
    return undefined;
  }
}

function optionalOwner() {
  try {
    return useContext(PublicCommandOwnerContext);
  } catch {
    return undefined;
  }
}

/** 公开详情；路由目标改变后旧请求与旧挂单内容立即失去展示资格。 */
export function PublicDetail(props: RoutePageProps): JSX.Element {
  const capability = useConsignmentCapability();
  const enabled = createValueMemo(() => consignmentEnabled(capability()));
  const request = createValueMemo(() =>
    enabled() ? { listingId: props.params.listing_id ?? "" } : null,
  );
  const read = createTaskResource(request, async (requested, context) =>
    requested === null
      ? null
      : { requested, result: await fetchConsignmentDetailV2(requested.listingId, context.signal) },
  );
  const refresh = () => {
    capability.refresh();
    if (enabled()) read.restart();
  };
  useConsignmentRefresh(enabled, refresh);

  const session = optionalSession();
  const owner = optionalOwner();
  const signedInUserId = () => {
    const snapshot = session?.();
    const value = snapshot?.ok === true ? snapshot.value : null;
    return session !== undefined &&
      value?.authenticated === true &&
      owner?.() === value.user_id &&
      currentSessionConfirmation(session) !== null
      ? value.user_id
      : null;
  };
  const showAnonymousHint = () => {
    const snapshot = session?.();
    return snapshot?.ok === true && (snapshot.value === null || !snapshot.value.authenticated);
  };

  const currentResult = () => {
    const loaded = read();
    return loaded?.requested === request() ? loaded.result : null;
  };

  return (
    <section class="public-consignment-detail" aria-label={t("consignment-detail")}>
      <header class="public-consignment-detail__header">
        <BackLink href="/consignment">{t("consignment-back-catalog")}</BackLink>
      </header>
      <ConsignmentCapabilityGate capability={capability()} onRetry={() => capability.refresh()}>
        <Switch fallback={<AsyncState kind="loading" title={t("data-loading")} detail="" />}>
          <Match when={currentResult()}>
            {(loaded) => {
              const detail = () => {
                const result = loaded();
                return result.ok ? result.value : null;
              };
              const failure = () => {
                const result = loaded();
                return result.ok ? null : result.error;
              };
              return (
                <>
                  <Show when={failure()}>
                    {(error) => <ConsignmentReadNotice error={error()} onRetry={refresh} />}
                  </Show>
                  <Show when={detail()}>
                    {(value) => (
                      <article class="public-consignment-listing">
                        <header class="public-consignment-listing__header">
                          <div class="public-consignment-catalog__status-badges">
                            <span
                              class={
                                value().summary.state === "available"
                                  ? "public-consignment-badge public-consignment-badge--live"
                                  : "public-consignment-badge"
                              }
                            >
                              {publicListingStateLabel(value().summary.state)}
                            </span>
                            <Show when={value().summary.allow_offers}>
                              <span class="public-consignment-badge public-consignment-badge--offers">
                                {t("consignment-offers-enabled-badge")}
                              </span>
                            </Show>
                          </div>
                        </header>
                        <EquipmentPanel equipment={value().equipment} />
                        <section
                          class="public-consignment-detail__listing-panel"
                          aria-label={t("consignment-detail")}
                        >
                          <ListingFacts listing={value().summary} />
                          <dl class="public-consignment-listing__facts public-consignment-detail__meta-facts">
                            <div>
                              <dt>{t("consignment-eid")}</dt>
                              <dd>{value().summary.external_equipment_id}</dd>
                            </div>
                            <div>
                              <dt>{t("consignment-expires")}</dt>
                              <dd>
                                <Time value={value().summary.expires_at} />
                              </dd>
                            </div>
                          </dl>
                        </section>
                        <Show when={value().summary.note}>
                          {(note) => (
                            <section
                              class="public-consignment-note"
                              aria-label={t("consignment-note-label")}
                            >
                              <h3>{t("consignment-note-label")}</h3>
                              <p class="public-consignment-note__body">{note()}</p>
                            </section>
                          )}
                        </Show>
                        <ModeNotice listing={value().summary} />
                        <Show when={value().summary.purchasable}>
                          <Link
                            class="public-consignment-detail__cta"
                            href={purchaseHref(value().summary.listing_id)}
                          >
                            {t("consignment-purchase-action")}
                          </Link>
                        </Show>
                        <Show when={!value().summary.seller_verified}>
                          <p class="public-consignment-listing__notice">
                            {t("consignment-anonymous-unsupported")}
                          </p>
                        </Show>
                        <Show
                          when={
                            value().summary.seller_verified &&
                            (value().summary.state === "available" ||
                              value().summary.state === "displayed" ||
                              value().summary.state === "awaiting_deposit") &&
                            (signedInUserId() !== null || showAnonymousHint())
                          }
                        >
                          <div class="public-consignment-detail__interactions">
                            <Show
                              when={signedInUserId()}
                              keyed
                              fallback={
                                <>
                                  <Show when={value().summary.allow_offers}>
                                    <LoginPrompt
                                      message={t("consignment-interaction-login-required")}
                                    />
                                  </Show>
                                  <ListingCommentsPanel
                                    userId={null}
                                    listingId={value().summary.listing_id}
                                    canPost={true}
                                    canUse={showAnonymousHint}
                                  />
                                </>
                              }
                            >
                              {(userId) => (
                                <>
                                  <Show when={value().summary.allow_offers}>
                                    <ListingOffersPanel
                                      userId={userId}
                                      listingId={value().summary.listing_id}
                                      listingPrice={value().summary.price}
                                      allowOffers={value().summary.allow_offers}
                                      canCreateOffer={true}
                                      canUse={() => signedInUserId() === userId}
                                      onMutated={refresh}
                                    />
                                  </Show>
                                  <ListingCommentsPanel
                                    userId={userId}
                                    listingId={value().summary.listing_id}
                                    canPost={true}
                                    canUse={() => signedInUserId() === userId}
                                  />
                                </>
                              )}
                            </Show>
                          </div>
                        </Show>
                      </article>
                    )}
                  </Show>
                </>
              );
            }}
          </Match>
        </Switch>
      </ConsignmentCapabilityGate>
    </section>
  );
}
