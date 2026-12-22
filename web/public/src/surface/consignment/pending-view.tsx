// 未决命令的回执查询和手动原样重送入口。

import { createCell } from "@auction/web-shared/reactive/cell";
import { Link } from "@auction/web-shared/router";
import { Notice } from "@auction/web-shared/ui/components/notice";
import { t } from "@auction/web-shared/ui/i18n";
import type { JSX } from "@solidjs/web";
import { onCleanup, Show } from "solid-js";

import type { ConsignmentPending } from "./pending";
import { consignmentErrorMessage, ownedConsignmentHref } from "./private-page";

interface RecoveryForm {
  readonly registration?: boolean;
  readonly listingId?: string;
  readonly canRetryRegistration?: boolean;
}

function recoveryHref(record: NonNullable<ReturnType<ConsignmentPending["record"]>>): string {
  return record.operation === "register"
    ? "/consignment/new"
    : ownedConsignmentHref(record.listing_id);
}

/** 已确认身份的恢复入口；需要重新输入的链接从不成为原记录的一部分。 */
export function PendingCommand(
  props: RecoveryForm & {
    readonly pending: ConsignmentPending;
    readonly canUse: boolean;
  },
): JSX.Element {
  const inPlace = () => {
    const record = props.pending.record();
    if (record === null) return false;
    return record.operation === "register"
      ? props.registration === true
      : record.listing_id === props.listingId;
  };

  return (
    <>
      <Show when={props.pending.record()}>
        {(record) => (
          <PendingSection>
            <button
              class="ui-button"
              type="button"
              disabled={props.pending.busy() || !props.canUse}
              onClick={() => props.pending.check()}
            >
              {t("data-retry")}
            </button>
            <Show when={props.pending.missing()}>
              <Show
                when={inPlace()}
                fallback={
                  <Link class="ui-button" href={recoveryHref(record())}>
                    {t(
                      record().operation === "register" ? "consignment-new" : "consignment-detail",
                    )}
                  </Link>
                }
              >
                <Show
                  when={record().operation === "register"}
                  fallback={
                    <button
                      class="ui-button"
                      type="button"
                      disabled={!props.canUse || props.pending.busy()}
                      onClick={() => props.pending.retry()}
                    >
                      {t("session-duration-retry")}
                    </button>
                  }
                >
                  <Show when={props.canRetryRegistration}>
                    <ReenterUrl
                      disabled={!props.canUse || props.pending.busy()}
                      onRetry={props.pending.retry}
                    />
                  </Show>
                </Show>
              </Show>
            </Show>
          </PendingSection>
        )}
      </Show>
      <Show when={props.pending.error()}>
        {(error) => <Notice tone="danger">{consignmentErrorMessage(error())}</Notice>}
      </Show>
    </>
  );
}

/** 页级未决命令区块：提示结果未知，恢复控件由调用方给出。 */
export function PendingSection(props: { readonly children: JSX.Element }): JSX.Element {
  return (
    <section
      class="ui-panel ui-panel--status-warn public-consignment-account__pending"
      aria-label={t("consignment-pending")}
    >
      <p role="status">{t("consignment-pending")}</p>
      {props.children}
    </section>
  );
}

/** 页内面板自持的未决写命令：提示结果未知，只给原样重送按钮。 */
export function PendingRetryPanel(props: {
  readonly busy: boolean;
  readonly label: string;
  readonly buttonClass: string;
  readonly onRetry: () => void;
}): JSX.Element {
  return (
    <div class="ui-panel ui-panel--status-warn public-consignment-account__pending" role="status">
      <p>{t("consignment-pending")}</p>
      <button
        class={props.buttonClass}
        type="button"
        disabled={props.busy}
        onClick={() => props.onRetry()}
      >
        {props.label}
      </button>
    </div>
  );
}

/** 原样重送前重新输入装备链接；链接只交给这一次重送，不进入恢复记录。 */
export function ReenterUrl(props: {
  readonly disabled: boolean;
  readonly onRetry: (url: string) => boolean;
}): JSX.Element {
  let input: HTMLInputElement | null = null;
  const url = createCell("");
  const clear = () => {
    url.set("");
    if (input !== null) input.value = "";
  };
  onCleanup(clear);
  return (
    <form
      class="ui-panel public-consignment-account__form"
      autocomplete="off"
      onSubmit={(event) => {
        event.preventDefault();
        if (!props.disabled && url.peek() !== "" && props.onRetry(url.peek())) clear();
      }}
    >
      <label class="ui-field">
        {t("consignment-reenter-url")}
        <input
          class="ui-input"
          type="password"
          autocomplete="off"
          spellcheck={false}
          ref={(element) => {
            input = element;
          }}
          value={url()}
          onInput={(event) => url.set(event.currentTarget.value)}
        />
      </label>
      <button
        class="ui-button ui-button--primary"
        type="submit"
        disabled={props.disabled || url() === ""}
      >
        {t("session-duration-retry")}
      </button>
    </form>
  );
}
