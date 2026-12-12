// 寄售目录行快速预览抽屉：仅在点击预览按钮时按需读取公开详情，支持本页上下件切换与关闭交互。

import type { ListingSummaryV2 } from "@auction/contracts/dto/public/consignment/listing-v2";
import { createValueMemo } from "@auction/web-shared/reactive/memo";
import { createTaskResource } from "@auction/web-shared/reactive/resource";
import { Link } from "@auction/web-shared/router";
import { AsyncState } from "@auction/web-shared/ui/components/async-state";
import { Drawer } from "@auction/web-shared/ui/components/drawer";
import { Time } from "@auction/web-shared/ui/components/time";
import { t } from "@auction/web-shared/ui/i18n";
import type { JSX } from "@solidjs/web";
import { createEffect, Match, onSettled, Show, Switch } from "solid-js";

import { fetchConsignmentDetailV2 } from "../../api/consignment-orders";
import { isActivationKey } from "../catalog/presentation";
import { OFFERS_BADGE_CLASS, stateBadgeClass } from "./catalog-model";
import { EquipmentPanel } from "./detail";
import { purchaseHref } from "./order-labels";
import {
  ConsignmentReadNotice,
  ListingFacts,
  ModeNotice,
  publicListingStateLabel,
} from "./read-view";
import { createTouchLayoutCell } from "./touch-layout";

const PREVIEW_TITLE_ID = "public-consignment-preview-title";

/** 列表行预览按钮使用的眼睛图标，与拍卖目录操作图标保持同一 1.5px 描边风格。 */
export function PreviewEyeIcon(): JSX.Element {
  return (
    <svg
      class="public-consignment-catalog__preview-icon"
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      stroke-width="1.5"
      stroke-linecap="round"
      stroke-linejoin="round"
      aria-hidden="true"
    >
      <path d="M1 12s4-7 11-7 11 7 11 7-4 7-11 7S1 12 1 12z" />
      <circle cx="12" cy="12" r="3" />
    </svg>
  );
}

function StepChevronIcon(props: { readonly direction: "prev" | "next" }): JSX.Element {
  return (
    <svg
      class="public-consignment-preview__step-icon"
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      stroke-width="1.75"
      stroke-linecap="round"
      stroke-linejoin="round"
      aria-hidden="true"
    >
      <path d={props.direction === "prev" ? "M15 18l-6-6 6-6" : "M9 18l6-6-6-6"} />
    </svg>
  );
}

/** 方向键切换上下件的按键判定；仅无修饰键的左右方向键有效，其余返回 null。 */
export function previewArrowDirection(event: {
  readonly key: string;
  readonly altKey: boolean;
  readonly ctrlKey: boolean;
  readonly metaKey: boolean;
  readonly shiftKey: boolean;
}): "prev" | "next" | null {
  if (event.altKey || event.ctrlKey || event.metaKey || event.shiftKey) return null;
  if (event.key === "ArrowLeft") return "prev";
  if (event.key === "ArrowRight") return "next";
  return null;
}

/**
 * 寄售列表行右侧滑出预览抽屉（共享 Drawer，宽 28rem，手机满屏）：
 * - 单实例常驻挂载时随 `props.summary.listing_id` 按需请求公开详情，切件不销毁抽屉与焦点。
 * - Drawer 已暴露 `[role="dialog"][aria-modal="true"]`、`aria-labelledby`、`tabindex="-1"` 与
 *   关闭键 `autofocus`，直接接入根壳层 `useDialogFocusTrap` 的焦点循环、背景滚动锁与焦点恢复。
 * - Escape 与遮罩关闭由 Drawer 处理；左右方向键与“按住确认键重复触发”的防误关由本组件在 document 上
 *   监听（抽屉是模态的，焦点可能停在头部关闭键上，监听器不能只挂在正文内）。
 */
export function ConsignmentPreviewDrawer(props: {
  readonly summary: ListingSummaryV2;
  readonly items?: readonly ListingSummaryV2[];
  readonly onSelect?: (listing: ListingSummaryV2) => void;
  readonly onClose: () => void;
}): JSX.Element {
  let bodyElement: HTMLDivElement | undefined;
  const read = createTaskResource(
    () => props.summary.listing_id,
    async (listingId, context) => ({
      requested: listingId,
      result: await fetchConsignmentDetailV2(listingId, context.signal),
    }),
  );

  // 切换预览条目时重置抽屉正文的滚动位置，避免沿用上一件的滚动偏移。
  createEffect(
    () => props.summary.listing_id,
    () => {
      const scroller =
        bodyElement !== undefined && typeof bodyElement.closest === "function"
          ? bodyElement.closest<HTMLElement>(".ui-drawer__body")
          : null;
      if (scroller !== null) scroller.scrollTop = 0;
    },
  );

  const currentResult = () => {
    const loaded = read();
    return loaded?.requested === props.summary.listing_id ? loaded.result : null;
  };
  const detail = () => {
    const result = currentResult();
    return result?.ok ? result.value : null;
  };
  const failure = () => {
    const result = currentResult();
    return result !== null && !result.ok ? result.error : null;
  };
  const activeSummary = () => detail()?.summary ?? props.summary;
  const detailsHref = () => `/consignment/listings/${props.summary.listing_id}`;
  const close = () => props.onClose();

  const items = createValueMemo(() => props.items ?? [props.summary]);
  const currentIndex = createValueMemo(() =>
    items().findIndex((item) => item.listing_id === props.summary.listing_id),
  );
  const showStepper = createValueMemo(() => items().length > 1 && currentIndex() >= 0);
  const canPrev = createValueMemo(
    () => showStepper() && currentIndex() > 0 && props.onSelect !== undefined,
  );
  const canNext = createValueMemo(
    () => showStepper() && currentIndex() < items().length - 1 && props.onSelect !== undefined,
  );
  const goPrev = () => {
    const index = currentIndex();
    const target = index > 0 ? items()[index - 1] : undefined;
    if (target !== undefined) props.onSelect?.(target);
  };
  const goNext = () => {
    const index = currentIndex();
    const target = index >= 0 && index < items().length - 1 ? items()[index + 1] : undefined;
    if (target !== undefined) props.onSelect?.(target);
  };
  const purchasable = () => detail()?.summary.purchasable === true;
  // 手机布局下步进器移到底部固定条；桌面抽屉保持顶部步进器。
  const touchLayout = createTouchLayoutCell();

  // 抽屉打开期间的键盘约定：方向键切换上下件；按住 Enter/Space 打开抽屉后，重复按键落到刚聚焦的关闭键上
  // 时不得立刻关闭抽屉（吞掉重复的激活键）。
  onSettled(() => {
    if (typeof document === "undefined" || typeof document.addEventListener !== "function") return;
    const onKeyDown = (event: KeyboardEvent): void => {
      const direction = previewArrowDirection(event);
      if (direction === "prev" && canPrev()) {
        event.preventDefault();
        goPrev();
      } else if (direction === "next" && canNext()) {
        event.preventDefault();
        goNext();
      } else if (event.repeat && isActivationKey(event.key)) {
        event.preventDefault();
      }
    };
    // 先取下引用：清理可能晚于测试替身或宿主文档的撤换。
    const host = document;
    host.addEventListener("keydown", onKeyDown);
    return () => host.removeEventListener("keydown", onKeyDown);
  });

  const positionText = () =>
    t("consignment-preview-position", {
      index: String(currentIndex() + 1),
      total: String(items().length),
    });
  const stepButton = (direction: "prev" | "next", withText: boolean): JSX.Element => {
    const label =
      direction === "prev" ? t("consignment-preview-prev") : t("consignment-preview-next");
    return (
      <button
        class="ui-button ui-button--sm public-consignment-preview__step"
        type="button"
        disabled={direction === "prev" ? !canPrev() : !canNext()}
        aria-label={label}
        title={label}
        onClick={(event) => {
          event.stopPropagation?.();
          if (direction === "prev") goPrev();
          else goNext();
        }}
      >
        <Show when={direction === "prev"}>
          <StepChevronIcon direction="prev" />
        </Show>
        <Show when={withText}>
          <span>{label}</span>
        </Show>
        <Show when={direction === "next"}>
          <StepChevronIcon direction="next" />
        </Show>
      </button>
    );
  };

  return (
    <Drawer
      title={detail()?.equipment.name ?? props.summary.name}
      closeLabel={t("catalog-close")}
      headingId={PREVIEW_TITLE_ID}
      inlineSize="28rem"
      onClose={close}
      footer={
        <>
          <Show when={showStepper() && touchLayout()}>
            <span class="public-consignment-preview__position public-consignment-preview__position--foot">
              {positionText()}
            </span>
          </Show>
          <div class="public-consignment-preview__foot-actions">
            <Show when={showStepper() && touchLayout()}>{stepButton("prev", false)}</Show>
            <Show when={purchasable()}>
              <Link
                class="ui-button ui-button--primary public-consignment-preview__action public-consignment-preview__action--primary"
                href={purchaseHref(props.summary.listing_id)}
              >
                {t("consignment-purchase-action")}
              </Link>
            </Show>
            <Show when={failure()?.kind !== "not-found"}>
              <Link
                class={
                  purchasable()
                    ? "ui-button public-consignment-preview__action"
                    : "ui-button ui-button--primary public-consignment-preview__action public-consignment-preview__action--primary"
                }
                href={detailsHref()}
              >
                {t("consignment-detail")}
              </Link>
            </Show>
            <Show when={showStepper() && touchLayout()}>{stepButton("next", false)}</Show>
          </div>
        </>
      }
    >
      <div ref={bodyElement} class="public-consignment-preview__content">
        <div class="public-consignment-preview__bar">
          <span class="public-consignment-preview__eyebrow">
            <span class="public-consignment-preview__eyebrow-text">
              {t("consignment-preview-eyebrow")}
            </span>
            <span class={stateBadgeClass(activeSummary().state)}>
              {publicListingStateLabel(activeSummary().state)}
            </span>
            <Show when={activeSummary().allow_offers}>
              <span class={OFFERS_BADGE_CLASS}>{t("consignment-offers-enabled-badge")}</span>
            </Show>
          </span>
          <Show when={showStepper() && !touchLayout()}>
            <div class="public-consignment-preview__stepper">
              <span class="public-consignment-preview__position">{positionText()}</span>
              <div class="public-consignment-preview__step-actions">
                {stepButton("prev", true)}
                {stepButton("next", true)}
              </div>
            </div>
          </Show>
        </div>
        <Switch
          fallback={<AsyncState kind="loading" variant="embedded" title={t("data-loading")} />}
        >
          <Match when={failure()}>
            {(error) => (
              <ConsignmentReadNotice
                error={error()}
                variant="embedded"
                onRetry={() => read.restart()}
              />
            )}
          </Match>
          <Match when={detail()}>
            {(value) => (
              <>
                {/* 抽屉顶栏已展示装备主名，装备面板隐藏重复的 h2 标题。 */}
                <EquipmentPanel equipment={value().equipment} hideTitle={true} />
                <section
                  class="ui-panel ui-panel--raised public-consignment-preview__listing-panel"
                  aria-label={t("consignment-detail")}
                >
                  <ListingFacts listing={value().summary} />
                  <dl class="ui-kv public-consignment-listing__facts public-consignment-detail__meta-facts">
                    <div class="ui-kv__row">
                      <dt class="ui-kv__term">{t("consignment-eid")}</dt>
                      <dd class="ui-kv__value">{value().summary.external_equipment_id}</dd>
                    </div>
                    <div class="ui-kv__row">
                      <dt class="ui-kv__term">{t("consignment-expires")}</dt>
                      <dd class="ui-kv__value">
                        <Time value={value().summary.expires_at} />
                      </dd>
                    </div>
                  </dl>
                </section>
                <Show when={value().summary.note}>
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
                <ModeNotice listing={value().summary} />
              </>
            )}
          </Match>
        </Switch>
      </div>
    </Drawer>
  );
}
