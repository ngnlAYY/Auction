// 公开寄售页面共用的读取反馈、装备等级和两种挂单说明。

import "../../../assets/consignment.css";

import type { EquipmentLevel } from "@auction/contracts/dto/public/consignment/catalog";
import type {
  ListingSummaryV2,
  PublicListingStateV2,
} from "@auction/contracts/dto/public/consignment/listing-v2";
import { unreachable } from "@auction/web-shared/result";
import { AsyncState } from "@auction/web-shared/ui/components/async-state";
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
    <Switch fallback={<ConsignmentEmpty title={title()} />}>
      <Match when={canRetry()}>
        <AsyncState
          kind="error"
          title={title()}
          detail={props.error.kind === "invalid-query" ? t("history-empty-hint") : ""}
          retryLabel={
            props.error.kind === "invalid-query" ? t("history-filter-clear") : t("data-retry")
          }
          onRetry={props.onRetry}
        />
      </Match>
    </Switch>
  );
}

/** 寄售页的空状态；与往期拍卖等页面共用 public-auction-empty 的居中虚线面板。 */
export function ConsignmentEmpty(props: { readonly title: string }): JSX.Element {
  return (
    <div class="public-auction-empty" role="status">
      <p class="public-auction-empty__title">{props.title}</p>
    </div>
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
        <ConsignmentEmpty title={t("consignment-disabled")} />
      </Match>
      <Match when={props.capability?.kind === "failed"}>
        <AsyncState
          kind="error"
          title={t("consignment-unavailable")}
          detail=""
          retryLabel={t("data-retry")}
          onRetry={props.onRetry}
        />
      </Match>
    </Switch>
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
    <dd>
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
    <dl class="public-consignment-listing__facts">
      <div class="public-consignment-listing__fact--price">
        <dt>{t("consignment-price")}</dt>
        <dd>
          <CreditAmountDisplay amount={props.listing.price} />
        </dd>
      </div>
      <div>
        <dt>{t("consignment-seller")}</dt>
        <SellerName listing={props.listing} />
      </div>
      <div>
        <dt>{t("consignment-world")}</dt>
        <dd>{consignmentWorldLabel(props.listing.world_id)}</dd>
      </div>
      <div>
        <dt>{t("consignment-mode")}</dt>
        <dd>{t(listingModeKey(props.listing.mode))}</dd>
      </div>
    </dl>
  );
}

/** 待寄只展示尚未代管的提示，游戏内联系说明只用于非寄售。 */
export function ModeNotice(props: {
  readonly listing: Pick<ListingSummaryV2, "mode" | "state">;
}): JSX.Element {
  // 已代管在售的寄售件不再是“等待寄来”，不显示待寄提示。
  return (
    <Show when={props.listing.mode === "direct" || props.listing.state === "awaiting_deposit"}>
      <p class="public-consignment-listing__notice">
        {props.listing.mode === "direct"
          ? t("consignment-direct-notice")
          : t("consignment-deposit-notice")}
      </p>
    </Show>
  );
}

/** 公开状态显示使用寄售闭集映射。 */
export function publicListingStateLabel(state: PublicListingStateV2): string {
  const key = listingStateKey(state);
  return key === null ? "" : t(key);
}
