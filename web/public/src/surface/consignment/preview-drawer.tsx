// 寄售目录行快速预览抽屉：仅在点击预览按钮时按需读取公开详情，支持本页上下件切换与关闭交互。

import type {
  ListingSummaryV2,
  PublicListingStateV2,
} from "@auction/contracts/dto/public/consignment/listing-v2";
import { createValueMemo } from "@auction/web-shared/reactive/memo";
import { createTaskResource } from "@auction/web-shared/reactive/resource";
import { Link } from "@auction/web-shared/router";
import { AsyncState } from "@auction/web-shared/ui/components/async-state";
import { Time } from "@auction/web-shared/ui/components/time";
import { t } from "@auction/web-shared/ui/i18n";
import type { JSX } from "@solidjs/web";
import { createEffect, Match, Show, Switch } from "solid-js";

import { fetchConsignmentDetailV2 } from "../../api/consignment-orders";
import { isActivationKey } from "../catalog/presentation";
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

function PreviewCloseIcon(): JSX.Element {
  return (
    <svg
      class="public-consignment-preview__close-icon"
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      stroke-width="1.5"
      stroke-linecap="round"
      stroke-linejoin="round"
      aria-hidden="true"
    >
      <path d="M6 6l12 12M18 6 6 18" />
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

function stateBadgeClass(state: PublicListingStateV2): string {
  switch (state) {
    case "available":
      return "public-consignment-badge public-consignment-badge--available public-consignment-badge--live";
    case "awaiting_deposit":
      return "public-consignment-badge public-consignment-badge--awaiting-deposit";
    case "displayed":
      return "public-consignment-badge public-consignment-badge--displayed";
    default:
      return "public-consignment-badge";
  }
}

/**
 * 寄售列表行右侧滑出预览抽屉：
 * - 单实例常驻挂载时随 `props.summary.listing_id` 按需请求公开详情，切件不销毁抽屉与焦点。
 * - 暴露 `[role="dialog"][aria-modal="true"]`、`aria-labelledby`、`tabindex="-1"` 与
 *   关闭按钮 `autofocus`，直接接入根壳层 `useDialogFocusTrap` 的焦点循环、背景滚动锁与焦点恢复。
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

  // 切换预览条目时重置正文滚动位置，避免沿用上一件的滚动偏移。
  createEffect(
    () => props.summary.listing_id,
    () => {
      if (bodyElement !== undefined && "scrollTop" in bodyElement) {
        bodyElement.scrollTop = 0;
      }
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
  // 手机布局下步进器移到底部固定条；桌面抽屉保持头部步进器。
  const touchLayout = createTouchLayoutCell();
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
        class="public-consignment-preview__step"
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
    <>
      {/* 抽屉无未提交表单输入，点击遮罩直接关闭；阻止事件冒泡避免触发底层列表。 */}
      {/* biome-ignore lint/a11y/noStaticElementInteractions: 遮罩只承担关闭点击，键盘关闭由抽屉根处理。 */}
      {/* biome-ignore lint/a11y/useKeyWithClickEvents: 抽屉根统一处理 Escape，遮罩不单独接收键盘。 */}
      <div
        class="public-consignment-preview__scrim"
        onClick={(event) => {
          event.stopPropagation?.();
          close();
        }}
      />
      <aside
        class="public-consignment-preview"
        role="dialog"
        aria-modal="true"
        aria-labelledby={PREVIEW_TITLE_ID}
        tabindex="-1"
        onKeyDown={(event) => {
          if (event.key === "Escape") {
            event.preventDefault();
            event.stopPropagation?.();
            close();
          } else if (
            event.key === "ArrowLeft" &&
            !event.altKey &&
            !event.ctrlKey &&
            !event.metaKey &&
            !event.shiftKey
          ) {
            if (canPrev()) {
              event.preventDefault();
              goPrev();
            }
          } else if (
            event.key === "ArrowRight" &&
            !event.altKey &&
            !event.ctrlKey &&
            !event.metaKey &&
            !event.shiftKey
          ) {
            if (canNext()) {
              event.preventDefault();
              goNext();
            }
          } else if (event.repeat && isActivationKey(event.key)) {
            // 按住 Enter/Space 打开抽屉后，重复按键落到刚聚焦的关闭按钮上时不得立刻关闭抽屉。
            event.preventDefault();
          }
        }}
      >
        <header class="public-consignment-preview__head">
          <div class="public-consignment-preview__head-main">
            <div id={PREVIEW_TITLE_ID} class="public-consignment-preview__heading">
              <div class="public-consignment-preview__eyebrow">
                <span class="public-consignment-preview__eyebrow-text">
                  {t("consignment-preview-eyebrow")}
                </span>
                <span class={stateBadgeClass(activeSummary().state)}>
                  {publicListingStateLabel(activeSummary().state)}
                </span>
                <Show when={activeSummary().allow_offers}>
                  <span class="public-consignment-badge public-consignment-badge--offers">
                    {t("consignment-offers-enabled-badge")}
                  </span>
                </Show>
              </div>
              <h2 class="public-consignment-preview__title">
                {detail()?.equipment.name ?? props.summary.name}
              </h2>
            </div>
            <button
              class="public-consignment-preview__close"
              type="button"
              aria-label={t("catalog-close")}
              title={t("catalog-close")}
              autofocus
              onClick={(event) => {
                event.stopPropagation?.();
                close();
              }}
            >
              <PreviewCloseIcon />
            </button>
          </div>
          <Show when={showStepper() && !touchLayout()}>
            <div class="public-consignment-preview__stepper">
              <span class="public-consignment-preview__position">{positionText()}</span>
              <div class="public-consignment-preview__step-actions">
                {stepButton("prev", true)}
                {stepButton("next", true)}
              </div>
            </div>
          </Show>
        </header>
        <div ref={bodyElement} class="public-consignment-preview__body">
          <Switch fallback={<AsyncState kind="loading" title={t("data-loading")} detail="" />}>
            <Match when={failure()}>
              {(error) => <ConsignmentReadNotice error={error()} onRetry={() => read.restart()} />}
            </Match>
            <Match when={detail()}>
              {(value) => (
                <>
                  {/* 抽屉顶栏已展示装备主名，装备面板隐藏重复的 h2 标题。 */}
                  <EquipmentPanel equipment={value().equipment} hideTitle={true} />
                  <section
                    class="public-consignment-preview__listing-panel"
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
                </>
              )}
            </Match>
          </Switch>
        </div>
        <footer class="public-consignment-preview__foot">
          <Show when={showStepper() && touchLayout()}>
            <span class="public-consignment-preview__position public-consignment-preview__position--foot">
              {positionText()}
            </span>
          </Show>
          <div class="public-consignment-preview__foot-actions">
            <Show when={showStepper() && touchLayout()}>{stepButton("prev", false)}</Show>
            <Show when={purchasable()}>
              <Link
                class="public-consignment-preview__action public-consignment-preview__action--primary"
                href={purchaseHref(props.summary.listing_id)}
              >
                {t("consignment-purchase-action")}
              </Link>
            </Show>
            <Show when={failure()?.kind !== "not-found"}>
              <Link
                class={
                  purchasable()
                    ? "public-consignment-preview__action"
                    : "public-consignment-preview__action public-consignment-preview__action--primary"
                }
                href={detailsHref()}
              >
                {t("consignment-detail")}
              </Link>
            </Show>
            <Show when={showStepper() && touchLayout()}>{stepButton("next", false)}</Show>
          </div>
        </footer>
      </aside>
    </>
  );
}
