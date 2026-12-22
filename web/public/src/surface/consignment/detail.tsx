// 独立的公开挂单详情与安全装备快照。

import type {
  EquipmentStat,
  EquipmentView,
} from "@auction/contracts/dto/public/consignment/catalog";
import type { ListingSummaryV2 } from "@auction/contracts/dto/public/consignment/listing-v2";
import { createCell } from "@auction/web-shared/reactive/cell";
import { createRefMemo, createValueMemo } from "@auction/web-shared/reactive/memo";
import { Link, type RoutePageProps, useRouter } from "@auction/web-shared/router";
import { AsyncState } from "@auction/web-shared/ui/components/async-state";
import { badgeClass } from "@auction/web-shared/ui/components/badge";
import { KvRow } from "@auction/web-shared/ui/components/kv";
import { Notice } from "@auction/web-shared/ui/components/notice";
import { PageHeader } from "@auction/web-shared/ui/components/page-header";
import { Time } from "@auction/web-shared/ui/components/time";
import { t } from "@auction/web-shared/ui/i18n";
import type { JSX } from "@solidjs/web";
import { createEffect, For, Show, useContext } from "solid-js";

import { fetchConsignmentDetailV2 } from "../../api/consignment-orders";
import { fetchOwnedConsignmentListingV2 } from "../../api/consignment-owned-v2";
import { statValueLabel } from "../catalog/detail/stat-format";
import { catalogCategoryKey, catalogCategoryLabel } from "../catalog/presentation";
import { PublicCommandOwnerContext, PublicSessionResourceContext } from "../index";
import { currentSessionConfirmation } from "../shell/session-authority";
import {
  type ConsignmentCapability,
  consignmentEnabled,
  useConsignmentCapability,
} from "./capability";
import { OFFERS_BADGE_CLASS, stateBadgeClass, UNTRADEABLE_BADGE_CLASS } from "./catalog-model";
import { ListingCommentsPanel } from "./comments-panel";
import { createConfirmedIdentity } from "./confirmed-identity";
import { ListingOffersPanel } from "./offer-panel";
import { orderHref, purchaseHref } from "./order-labels";
import { LoginPrompt } from "./private-page";
import {
  ConsignmentCapabilityGate,
  ConsignmentReadNotice,
  consignmentLevelLabel,
  ListingFacts,
  ListingMeta,
  ListingNote,
  ModeNotice,
  publicListingStateLabel,
} from "./read-view";
import { useConsignmentRefresh } from "./refresh";
import { createResultResource, createRetainedValue } from "./result-resource";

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
    <section class="ui-panel ui-panel--raised public-consignment-listing__equipment">
      <header class="public-consignment-equipment__header">
        <div class="public-consignment-equipment__badges">
          <span class={badgeClass("neutral")}>{categoryLabel()}</span>
          <Show when={!props.equipment.tradeable}>
            <span class={UNTRADEABLE_BADGE_CLASS}>{t("consignment-not-tradeable")}</span>
          </Show>
        </div>
        <Show when={!props.hideTitle}>
          <h2 class="public-consignment-equipment__title">{props.equipment.name}</h2>
        </Show>
        <Show when={props.equipment.alt_name}>
          {(name) => <p class="public-consignment-equipment__alt-name">{name()}</p>}
        </Show>
      </header>
      <dl class="ui-kv public-consignment-listing__facts public-consignment-equipment__meta">
        <KvRow term={t("consignment-category")}>{categoryLabel()}</KvRow>
        <KvRow term={t("common-level")}>{consignmentLevelLabel(props.equipment.level)}</KvRow>
        <KvRow term={t("consignment-source-time")}>
          <Time value={props.equipment.observed_at} />
        </KvRow>
      </dl>
      <Show when={props.equipment.stat_groups.length > 0}>
        <section class="public-consignment-equipment__stats" aria-label={t("equipment-stats")}>
          <h3 class="public-consignment-equipment__section-title">{t("equipment-stats")}</h3>
          <div class="public-consignment-equipment__groups">
            <For each={props.equipment.stat_groups} keyed={false}>
              {(group) => (
                <section class="ui-panel public-consignment-listing__stat-group">
                  <h4 class="public-consignment-equipment__group-title">{group().name}</h4>
                  <dl class="ui-kv ui-kv--stat">
                    <For each={group().stats} keyed={false}>
                      {(stat) => (
                        // 两个 span 间不插空格文本节点，保证 DOMText 不变量与旧测试口径一致；间距由 CSS gap 控制。
                        <KvRow
                          term={stat().name}
                          valueClass="public-consignment-equipment__stat-dd"
                        >
                          <span class="public-consignment-equipment__stat-value">
                            {String(stat().value)}
                          </span>
                          <Show when={stat().base !== null}>
                            <span class="public-consignment-equipment__stat-base">
                              {statValueLabel("", stat().base, null)}
                            </span>
                          </Show>
                        </KvRow>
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
  // 能力暂时读不到时沿用最近一次开启的结论，面板不随之卸载；明确关闭仍立即撤下。
  let enabledCapability: ConsignmentCapability | undefined;
  const gate = createRefMemo(() => {
    const current = capability();
    if (current?.kind !== "failed") enabledCapability = current;
    return consignmentEnabled(enabledCapability) ? enabledCapability : current;
  });
  const enabled = createValueMemo(() => consignmentEnabled(gate()));
  const request = createValueMemo(() =>
    enabled() ? { listingId: props.params.listing_id ?? "" } : null,
  );
  const read = createResultResource(
    request,
    async (requested, signal) =>
      requested === null ? null : fetchConsignmentDetailV2(requested.listingId, signal),
    (requested) => requested === request(),
  );
  // 不变量 1：留言与砍价的未决命令只在内存中，后台重读失败时保留同一挂单的快照与面板；
  // 服务端确认不存在或服务关闭才撤下。接受报价可能已提交而回执丢失，挂单随之退出公开目录：
  // 报价决定未决期间 404 不撤面板，卖家仍能以原命令 ID 取回结果，结案后再撤下。
  const decisionPending = createCell(false);
  const retained = createRetainedValue(
    read,
    () => props.params.listing_id ?? "",
    (error) => (error.kind === "not-found" && !decisionPending()) || error.kind === "disabled",
  );
  const failure = () => {
    const status = capability();
    return read.error() ?? (status?.kind === "failed" ? status.error : null);
  };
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
  // 面板按最近确认的身份挂载；会话待复核时只由 `canUse` 停止发包。
  const identity = createConfirmedIdentity(
    () => session?.(),
    () => owner?.() ?? null,
  );

  return (
    <section class="ui-page public-consignment-detail" aria-label={t("consignment-detail")}>
      <PageHeader
        title={t("consignment-detail")}
        back={{ label: t("consignment-back-catalog"), href: "/consignment" }}
      />
      <ConsignmentCapabilityGate capability={gate()} onRetry={() => capability.refresh()}>
        <Show when={failure()}>
          {(error) => <ConsignmentReadNotice error={error()} onRetry={refresh} />}
        </Show>
        <Show
          when={retained()}
          fallback={
            <Show when={failure() === null}>
              <AsyncState kind="loading" title={t("data-loading")} detail="" />
            </Show>
          }
        >
          {(value) => (
            <article class="ui-panel public-consignment-listing">
              <header class="public-consignment-listing__header">
                <div class="public-consignment-catalog__status-badges">
                  <span class={stateBadgeClass(value().summary.state)}>
                    {publicListingStateLabel(value().summary.state)}
                  </span>
                  <Show when={value().summary.allow_offers}>
                    <span class={OFFERS_BADGE_CLASS}>{t("consignment-offers-enabled-badge")}</span>
                  </Show>
                </div>
              </header>
              <EquipmentPanel equipment={value().equipment} />
              <section
                class="ui-panel ui-panel--raised public-consignment-detail__listing-panel"
                aria-label={t("consignment-detail")}
              >
                <ListingFacts listing={value().summary} />
                <ListingMeta listing={value().summary} />
              </section>
              <ListingNote note={value().summary.note} />
              <ModeNotice listing={value().summary} />
              <Show when={value().summary.purchasable}>
                <Link
                  class="ui-button ui-button--primary public-consignment-detail__cta"
                  href={purchaseHref(value().summary.listing_id)}
                >
                  {t("consignment-purchase-action")}
                </Link>
              </Show>
              <Show when={!value().summary.seller_verified}>
                <Notice tone="warning">{t("consignment-anonymous-unsupported")}</Notice>
              </Show>
              <Show
                when={
                  value().summary.seller_verified &&
                  (value().summary.state === "available" ||
                    value().summary.state === "displayed" ||
                    value().summary.state === "awaiting_deposit") &&
                  identity() !== undefined
                }
              >
                <div class="public-consignment-detail__interactions">
                  <Show
                    when={identity()}
                    keyed
                    fallback={
                      <>
                        <Show when={offersOpen(value().summary)}>
                          <LoginPrompt message={t("consignment-interaction-login-required")} />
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
                      <SignedInInteractions
                        userId={userId}
                        listing={value().summary}
                        canUse={() => signedInUserId() === userId}
                        onMutated={refresh}
                        onDecisionPending={decisionPending.set}
                      />
                    )}
                  </Show>
                </div>
              </Show>
            </article>
          )}
        </Show>
      </ConsignmentCapabilityGate>
    </section>
  );
}

/** 待寄挂单公开可见但不接受砍价；服务端只对在售寄售与已展示的非寄售受理。 */
function offersOpen(listing: ListingSummaryV2): boolean {
  return listing.allow_offers && (listing.state === "available" || listing.state === "displayed");
}

/**
 * 已登录用户的砍价与问答。公开投影不含卖家 ID，借本人挂单读取判定：200 即本人挂单，404 即他人挂单。
 * 判定前不给出买家表单；其他读取失败时按买家显示，由服务端裁定。
 */
function SignedInInteractions(props: {
  readonly userId: string;
  readonly listing: ListingSummaryV2;
  readonly canUse: () => boolean;
  readonly onMutated: () => void;
  readonly onDecisionPending: (pending: boolean) => void;
}): JSX.Element {
  const router = useRouter();
  const ownership = createCell<"seller" | "other" | null>(null);
  const read = createResultResource(
    () => ownership() === null && props.canUse(),
    async (needed, signal) =>
      needed
        ? fetchOwnedConsignmentListingV2(props.userId, props.listing.listing_id, signal)
        : null,
  );
  // 挂单的卖家不变，结论在本面板内只判定一次。
  createEffect(
    () => (read.value() !== null ? "seller" : read.error()?.status === 404 ? "other" : null),
    (settled) => {
      if (settled !== null) ownership.set(settled);
    },
  );
  const settled = () => ownership() !== null || read.error() !== null;
  // 未判定为本人时留给面板按返回记录推断。
  const isSeller = () => (ownership() === "seller" ? true : undefined);
  return (
    <>
      <Show when={offersOpen(props.listing)}>
        <ListingOffersPanel
          userId={props.userId}
          listingId={props.listing.listing_id}
          listingPrice={props.listing.price}
          allowOffers={props.listing.allow_offers}
          canCreateOffer={settled()}
          isSeller={isSeller()}
          canUse={props.canUse}
          onMutated={props.onMutated}
          // 寄售成交后挂单退出公开目录，本页重读必为 404；直接转到订单页。
          onAccepted={(contractId) => router.push(orderHref(contractId))}
          onDecisionPending={props.onDecisionPending}
        />
      </Show>
      <ListingCommentsPanel
        userId={props.userId}
        listingId={props.listing.listing_id}
        canPost={settled()}
        isSeller={isSeller()}
        canUse={props.canUse}
      />
    </>
  );
}
