// 公开寄售页面共用的读取反馈、装备等级和两种挂单说明。

import "../../../assets/consignment.css";

import type { EquipmentLevel } from "@auction/contracts/dto/public/consignment/catalog";
import type {
  ListingSummaryV2,
  PublicListingStateV2,
} from "@auction/contracts/dto/public/consignment/listing-v2";
import { unreachable } from "@auction/web-shared/result";
import { AsyncState, type AsyncStateAction } from "@auction/web-shared/ui/components/async-state";
import { KvRow } from "@auction/web-shared/ui/components/kv";
import { Notice } from "@auction/web-shared/ui/components/notice";
import { Time } from "@auction/web-shared/ui/components/time";
import { formatCreditAmount, formatCreditAmountFull } from "@auction/web-shared/ui/format";
import { t } from "@auction/web-shared/ui/i18n";
import type { JSX } from "@solidjs/web";
import { Match, Show, Switch } from "solid-js";

import type { ConsignmentReadError } from "../../api/consignment-status";
import { type ConsignmentCapability, consignmentEnabled } from "./capability";
import { consignmentWorldLabel } from "./filters";
import { listingModeKey, listingStateKey } from "./labels";

/** 只使用本地译文，未知响应永远不把正文或错误码带进页面。 */
export function ConsignmentReadNotice(props: {
  readonly error: ConsignmentReadError;
  readonly onRetry: () => void;
  /** 抽屉等容器内使用无边框形态，且不提供离开当前容器的返回动作。 */
  readonly variant?: "card" | "embedded";
}): JSX.Element {
  const title = () => {
    const error = props.error;
    switch (error.kind) {
      case "disabled":
        return t("consignment-disabled");
      case "not-found":
        return t("consignment-not-found");
      case "invalid-query":
        // 合同未给通用筛选错误分配专用键，从已有文案提供可执行的清除入口。
        return t("history-filter-settings");
      case "unavailable":
      case "invalid-response":
        return t("consignment-unavailable");
      case "transport":
        return error.error.kind === "timeout" ? t("error-request-timeout") : t("error-network");
      default:
        return unreachable(error);
    }
  };
  const canRetry = () => props.error.kind !== "disabled" && props.error.kind !== "not-found";
  return (
    <Switch
      fallback={
        <ConsignmentEmpty
          kind={props.error.kind === "not-found" ? "not-found" : "unavailable"}
          title={title()}
          variant={props.variant ?? "card"}
          action={
            props.error.kind === "not-found" && props.variant !== "embedded"
              ? { label: t("consignment-back-catalog"), href: "/consignment" }
              : undefined
          }
        />
      }
    >
      <Match when={canRetry()}>
        <AsyncState
          kind="error"
          title={title()}
          detail={props.error.kind === "invalid-query" ? t("history-empty-hint") : ""}
          variant={props.variant ?? "card"}
          retry={{
            label: props.error.kind === "invalid-query" ? t("filter-clear") : t("data-retry"),
            onRetry: props.onRetry,
          }}
        />
      </Match>
    </Switch>
  );
}

/** 寄售页的空态、不可用与不存在状态块；筛选无结果时由调用方带“清除筛选”动作。 */
export function ConsignmentEmpty(props: {
  readonly title: string;
  readonly kind?: "empty" | "unavailable" | "not-found";
  readonly variant?: "card" | "embedded";
  readonly action?: AsyncStateAction | undefined;
}): JSX.Element {
  return (
    <Show
      when={props.action}
      fallback={
        <AsyncState
          kind={props.kind ?? "empty"}
          title={props.title}
          variant={props.variant ?? "card"}
        />
      }
    >
      {(action) => (
        <AsyncState
          kind={props.kind ?? "empty"}
          title={props.title}
          variant={props.variant ?? "card"}
          action={action()}
        />
      )}
    </Show>
  );
}

/** 未确认开启前只显示能力状态，不渲染公开读取的内容。 */
export function ConsignmentCapabilityGate(props: {
  readonly capability: ConsignmentCapability | undefined;
  readonly onRetry: () => void;
  readonly children: JSX.Element;
}): JSX.Element {
  return (
    <Switch fallback={<AsyncState kind="loading" title={t("data-loading")} detail="" />}>
      <Match when={consignmentEnabled(props.capability)}>{props.children}</Match>
      <Match when={props.capability?.kind === "disabled"}>
        <ConsignmentEmpty kind="unavailable" title={t("consignment-disabled")} />
      </Match>
      <Match when={props.capability?.kind === "failed"}>
        <AsyncState
          kind="error"
          title={t("consignment-unavailable")}
          detail=""
          retry={{ label: t("data-retry"), onRetry: props.onRetry }}
        />
      </Match>
    </Switch>
  );
}

/**
 * 列表无结果：没有生效筛选时只说“暂无…”；有生效筛选时说明是筛选所致，并给出“清除筛选”动作。
 * `onClearFilters` 必须是该页已有的清除筛选路径（与筛选条里的“清除”按钮同一条）。
 */
export function ConsignmentListEmpty(props: {
  readonly noneTitle: string;
  readonly filteredTitle: string;
  readonly onClearFilters: (() => void) | null;
}): JSX.Element {
  return (
    <Show when={props.onClearFilters} fallback={<ConsignmentEmpty title={props.noneTitle} />}>
      {(clear) => (
        <ConsignmentEmpty
          title={props.filteredTitle}
          action={{ label: t("filter-clear"), onClick: clear() }}
        />
      )}
    </Show>
  );
}

/** 等级使用已解码的判别联合。未分配沿用目录占位，魂绑在公开契约中会被拒绝。 */
export function consignmentLevelLabel(level: EquipmentLevel): string {
  switch (level.kind) {
    case "assigned":
      return String(level.value);
    case "unassigned":
      return "—";
    case "soulbound":
      // 现有五语译文没有魂绑等级标签，以已有的不可交易文案安全展示。
      return t("consignment-not-tradeable");
    default:
      return unreachable(level);
  }
}

/** 卖家名一栏；公开详情与购买确认共用同一标注。 */
export function SellerName(props: {
  readonly listing: Pick<ListingSummaryV2, "seller_name" | "seller_verified">;
}): JSX.Element {
  return (
    <dd class="ui-kv__value">
      <span>{props.listing.seller_name}</span>
      {/* 免登录挂单的卖家名是登记人自填，未与站内账户核对。 */}
      <Show when={!props.listing.seller_verified}>
        <span class="public-consignment-listing__unverified">
          {" · "}
          {t("consignment-seller-unverified")}
        </span>
      </Show>
    </dd>
  );
}

/** 金额显示：缩写形式与完整千分位不同时补全完整金额，已带完整千分位时不重复同一数字。 */
export function CreditAmountDisplay(props: { readonly amount: number }): JSX.Element {
  const short = () => formatCreditAmount(props.amount);
  const full = () => formatCreditAmountFull(props.amount);
  const showFull = () => {
    const shortText = short();
    const fullText = full();
    return fullText !== shortText && `${fullText}c` !== shortText;
  };
  return (
    <span class="public-consignment-listing__price">
      <span class="public-consignment-listing__price-short">{short()}</span>
      <Show when={showFull()}>
        <span class="public-consignment-listing__price-full">{` (${full()})`}</span>
      </Show>
    </span>
  );
}

/** 公开详情共用的挂单事实，仅接受公开投影。 */
export function ListingFacts(props: {
  readonly listing: Pick<
    ListingSummaryV2,
    "price" | "seller_name" | "seller_verified" | "world_id" | "mode"
  >;
}): JSX.Element {
  return (
    <dl class="ui-kv public-consignment-listing__facts">
      <KvRow term={t("consignment-price")} class="public-consignment-listing__fact--price">
        <CreditAmountDisplay amount={props.listing.price} />
      </KvRow>
      <div class="ui-kv__row">
        <dt class="ui-kv__term">{t("consignment-seller")}</dt>
        <SellerName listing={props.listing} />
      </div>
      <KvRow term={t("consignment-world")}>{consignmentWorldLabel(props.listing.world_id)}</KvRow>
      <KvRow term={t("consignment-mode")}>{t(listingModeKey(props.listing.mode))}</KvRow>
    </dl>
  );
}

/** 公开详情与预览抽屉的装备编号和到期时间。 */
export function ListingMeta(props: {
  readonly listing: Pick<ListingSummaryV2, "external_equipment_id" | "expires_at">;
}): JSX.Element {
  return (
    <dl class="ui-kv public-consignment-listing__facts public-consignment-detail__meta-facts">
      <KvRow term={t("consignment-eid")}>{props.listing.external_equipment_id}</KvRow>
      <KvRow term={t("consignment-expires")}>
        <Time value={props.listing.expires_at} />
      </KvRow>
    </dl>
  );
}

/** 卖家公开备注区块；没有备注时不渲染。 */
export function ListingNote(props: { readonly note: string | null | undefined }): JSX.Element {
  return (
    <Show when={props.note}>
      {(note) => (
        <section
          class="ui-panel ui-panel--raised public-consignment-note"
          aria-label={t("consignment-note-label")}
        >
          <h3>{t("consignment-note-label")}</h3>
          <p class="public-consignment-note__body">{note()}</p>
        </section>
      )}
    </Show>
  );
}

/** 待寄只展示尚未代管的提示，游戏内联系说明只用于非寄售。 */
export function ModeNotice(props: {
  readonly listing: Pick<ListingSummaryV2, "mode" | "state">;
}): JSX.Element {
  // 已代管在售的寄售件不再是“等待寄来”，不显示待寄提示。
  return (
    <Show when={props.listing.mode === "direct" || props.listing.state === "awaiting_deposit"}>
      <Notice tone="info">
        {props.listing.mode === "direct"
          ? t("consignment-direct-notice")
          : t("consignment-deposit-notice")}
      </Notice>
    </Show>
  );
}

/** 公开状态显示使用寄售闭集映射。 */
export function publicListingStateLabel(state: PublicListingStateV2): string {
  const key = listingStateKey(state);
  return key === null ? "" : t(key);
}
