// 登记页的页头、模式选择卡、共用表单字段与能力提示，账户登记与免登录登记共用。

import type { ConsignmentStatus, ListingMode } from "@auction/contracts/dto/public/consignment";
import { createCell } from "@auction/web-shared/reactive/cell";
import { createValueMemo } from "@auction/web-shared/reactive/memo";
import { Link } from "@auction/web-shared/router";
import { rustTrim, utf8ByteLength } from "@auction/web-shared/text";
import { AsyncState } from "@auction/web-shared/ui/components/async-state";
import { badgeClass } from "@auction/web-shared/ui/components/badge";
import { Notice } from "@auction/web-shared/ui/components/notice";
import { PageHeader } from "@auction/web-shared/ui/components/page-header";
import { formatCreditAmount, formatCreditAmountFull } from "@auction/web-shared/ui/format";
import { t } from "@auction/web-shared/ui/i18n";
import type { JSX } from "@solidjs/web";
import { For, Match, onCleanup, Show, Switch } from "solid-js";

import { CONSIGNMENT_NOTE_MAX_BYTES, normalizeSafeNote } from "../../api/consignment-note";
import type { ConsignmentCapability } from "./capability";
import { consignmentWorldLabel } from "./filters";
import { listingModeKey } from "./labels";
import { FeeQuote, LoginPrompt } from "./private-page";
import { ConsignmentEmpty } from "./read-view";
import {
  formatFeeRatePercent,
  listingPrice,
  type RegistrationEquipment,
  registrationEquipment,
} from "./registration-input";

/** 登记页顶部导航与开放世界说明。 */
export function RegistrationHeader(props: {
  readonly status: ConsignmentStatus | null;
  readonly signedIn: boolean;
}): JSX.Element {
  const worldsText = () => {
    const worlds = props.status?.registration_worlds ?? [];
    return worlds.map((world) => consignmentWorldLabel(world)).join(" · ");
  };

  const actions = (
    <Show when={props.signedIn}>
      <Link class="ui-button ui-button--sm" href="/consignment/me">
        {t("consignment-mine")}
      </Link>
    </Show>
  );
  return (
    <Show
      when={worldsText() !== ""}
      fallback={
        <PageHeader
          title={t("consignment-new")}
          back={{ label: t("consignment-back-catalog"), href: "/consignment" }}
          actions={actions}
        />
      }
    >
      <PageHeader
        title={t("consignment-new")}
        back={{ label: t("consignment-back-catalog"), href: "/consignment" }}
        lede={t("consignment-open-worlds", { worlds: worldsText() })}
        actions={actions}
      />
    </Show>
  );
}

/** 模式只能从本次能力快照列出的登记模式中选择，使用卡片单选组呈现费用与交易方式。 */
export function ModeChoice(props: {
  readonly status: ConsignmentStatus;
  readonly mode: ListingMode | null;
  readonly anonymous?: boolean;
  readonly onChange: (mode: ListingMode | null) => void;
}): JSX.Element {
  const feeBadge = (choice: ListingMode): string =>
    choice === "direct"
      ? t("consignment-mode-fee-free")
      : t("consignment-mode-fee-rate", { rate: formatFeeRatePercent(props.status.fee_bps) });

  const summaryText = (choice: ListingMode): string =>
    choice === "direct"
      ? t("consignment-mode-direct-summary")
      : t("consignment-mode-consigned-summary");

  return (
    <fieldset class="public-consignment-mode-group">
      <legend>{t("consignment-mode")}</legend>
      <div class="public-consignment-mode-group__grid">
        <For each={props.status.registration_modes} keyed={false}>
          {(choice) => {
            const active = () => props.mode === choice();
            return (
              <label
                class={[
                  "public-consignment-mode-card",
                  { "public-consignment-mode-card--selected": active() },
                ]}
              >
                <input
                  type="radio"
                  name="consignment-mode"
                  value={choice()}
                  checked={active()}
                  onChange={() => props.onChange(choice())}
                />
                <span class="public-consignment-mode-card__top">
                  <span class="public-consignment-mode-card__title">
                    {t(listingModeKey(choice()))}
                  </span>
                  <span class="public-consignment-mode-card__badges">
                    <Show when={props.anonymous}>
                      <span class={badgeClass(choice() === "consigned" ? "warn" : "neutral")}>
                        {t(
                          choice() === "direct"
                            ? "consignment-mode-no-login"
                            : "consignment-mode-login-required",
                        )}
                      </span>
                    </Show>
                    <span class={badgeClass(choice() === "direct" ? "ok" : "neutral")}>
                      {feeBadge(choice())}
                    </span>
                  </span>
                </span>
                <span class="public-consignment-mode-card__desc">{summaryText(choice())}</span>
              </label>
            );
          }}
        </For>
      </div>
    </fieldset>
  );
}

/** 装备链接输入框与即时解析结果展示，保护 10 位装备 key 不外泄。 */
export function EquipmentUrlField(props: {
  readonly id: string;
  readonly value: string;
  readonly equipment: RegistrationEquipment | null;
  readonly availableWorld: boolean;
  readonly onInput: (value: string) => void;
  readonly inputRef: (element: HTMLInputElement) => void;
}): JSX.Element {
  const hintId = () => `${props.id}-hint`;
  const errorId = () => `${props.id}-error`;
  const invalidFormat = () => props.value !== "" && props.equipment === null;
  const unavailable = () => props.equipment !== null && !props.availableWorld;
  const hasError = () => invalidFormat() || unavailable();

  return (
    <div class="ui-field">
      <label class="ui-field__label" for={props.id}>
        {t("consignment-equipment-url")}
      </label>
      <input
        id={props.id}
        class="ui-input public-consignment-register__mono-input"
        type="password"
        autocomplete="off"
        autocapitalize="none"
        spellcheck={false}
        placeholder={t("consignment-equipment-url-placeholder")}
        aria-invalid={hasError() ? "true" : "false"}
        aria-describedby={hasError() ? `${hintId()} ${errorId()}` : hintId()}
        ref={props.inputRef}
        value={props.value}
        onInput={(event) => props.onInput(event.currentTarget.value)}
      />
      <p id={hintId()} class="ui-field__hint">
        {t("consignment-equipment-url-hint")}
      </p>
      <Show when={props.equipment}>
        {(identity) => (
          <Notice tone={props.availableWorld ? "success" : "danger"}>
            {t("consignment-world")} {consignmentWorldLabel(identity().world_id)}
            {" · "}
            {t("consignment-eid")} {identity().eid}
          </Notice>
        )}
      </Show>
      <Show when={invalidFormat()}>
        <p id={errorId()} class="ui-field__error" role="alert">
          {t("consignment-invalid-equipment-url")}
        </p>
      </Show>
      <Show when={unavailable()}>
        <p id={errorId()} class="ui-field__error" role="alert">
          {t("consignment-world-unavailable")}
        </p>
      </Show>
    </div>
  );
}

/** 标价输入框与实时金额 / 手续费摘要卡。 */
export function PriceField(props: {
  readonly id: string;
  readonly value: string;
  readonly amount: number | null;
  readonly quote: { readonly fee: number; readonly net: number } | null;
  readonly onInput: (value: string) => void;
}): JSX.Element {
  const hintId = () => `${props.id}-hint`;
  const errorId = () => `${props.id}-error`;
  const invalid = () => props.value !== "" && props.amount === null;

  return (
    <div class="ui-field">
      <label class="ui-field__label" for={props.id}>
        {t("consignment-price")}
      </label>
      <input
        id={props.id}
        class="ui-input public-consignment-register__numeric-input"
        inputmode="numeric"
        autocomplete="off"
        placeholder={t("consignment-price-placeholder")}
        aria-invalid={invalid() ? "true" : "false"}
        aria-describedby={invalid() ? `${hintId()} ${errorId()}` : hintId()}
        value={props.value}
        onInput={(event) => props.onInput(event.currentTarget.value)}
      />
      <p id={hintId()} class="ui-field__hint">
        {t("consignment-price-hint")}
      </p>
      <Show when={invalid()}>
        <p id={errorId()} class="ui-field__error" role="alert">
          {t("consignment-invalid-price")}
        </p>
      </Show>
      <Show when={props.amount}>
        {(value) => (
          <div class="ui-panel ui-panel--raised public-consignment-register__summary" role="status">
            <p class="public-consignment-account__price-hint">
              {`= ${formatCreditAmount(value())} (${t("price-exact", { amount: formatCreditAmountFull(value()) })})`}
            </p>
            <Show when={props.quote}>
              {(estimated) => <FeeQuote fee={estimated().fee} net={estimated().net} />}
            </Show>
          </div>
        )}
      </Show>
    </div>
  );
}

/** 挂单公开备注输入框与 UTF-8 字节计数；拦截凭据形态并保留普通换行。 */
export function NoteField(props: {
  readonly id: string;
  readonly value: string;
  readonly maxBytes?: number;
  /** 标签文本；缺省沿用挂单备注，砍价与留言各自传入专用标签。 */
  readonly label?: string;
  readonly onInput: (value: string) => void;
}): JSX.Element {
  const limit = () => props.maxBytes ?? CONSIGNMENT_NOTE_MAX_BYTES;
  const trimmedBytes = createValueMemo(() => utf8ByteLength(rustTrim(props.value)));
  const parsed = createValueMemo(() => normalizeSafeNote(props.value, limit()));
  const hintId = () => `${props.id}-hint`;
  const errorId = () => `${props.id}-error`;

  return (
    <div class="ui-field">
      <div class="public-consignment-note__label-row">
        <label class="ui-field__label" for={props.id}>
          {props.label ?? t("consignment-note-label")}
        </label>
        <span
          class={
            parsed().ok
              ? "public-consignment-note__counter"
              : "public-consignment-note__counter public-consignment-note__counter--invalid"
          }
        >
          {`${trimmedBytes()} / ${limit()}`}
        </span>
      </div>
      <textarea
        id={props.id}
        class="ui-input public-consignment-note__textarea"
        rows={3}
        placeholder={t("consignment-note-placeholder")}
        aria-invalid={!parsed().ok ? "true" : "false"}
        aria-describedby={!parsed().ok ? `${hintId()} ${errorId()}` : hintId()}
        value={props.value}
        onInput={(event) => props.onInput(event.currentTarget.value)}
      />
      <p id={hintId()} class="ui-field__hint">
        {t("consignment-note-hint", { max: String(limit()) })}
      </p>
      <Show when={!parsed().ok}>
        <p id={errorId()} class="ui-field__error" role="alert">
          {t("consignment-invalid-note")}
        </p>
      </Show>
    </div>
  );
}

export function AllowOffersField(props: {
  readonly id: string;
  readonly checked: boolean;
  readonly onChange: (checked: boolean) => void;
}): JSX.Element {
  return (
    <div class="ui-field">
      <label class="ui-check" for={props.id}>
        <input
          id={props.id}
          type="checkbox"
          checked={props.checked}
          onChange={(event) => props.onChange(event.currentTarget.checked)}
        />
        <span>{t("consignment-allow-offers-label")}</span>
      </label>
      <p class="ui-field__hint">{t("consignment-allow-offers-hint")}</p>
    </div>
  );
}

/**
 * 一次登记的链接、标价与备注草稿及其解析结果。链接含读取 key：清除时连原生输入框一起清空，
 * 卸载时必清。在组件体内调用。
 */
export function createListingDraft(status: () => ConsignmentStatus | null) {
  const url = createCell("");
  const price = createCell("");
  const note = createCell("");
  let input: HTMLInputElement | null = null;
  const clearUrl = () => {
    url.set("");
    if (input !== null) input.value = "";
  };
  onCleanup(clearUrl);
  const equipment = createValueMemo(() => registrationEquipment(url()));
  const amount = createValueMemo(() =>
    listingPrice(price(), status()?.min_price, status()?.max_price),
  );
  const availableWorld = createValueMemo(() => {
    const world = equipment()?.world_id;
    return world !== undefined && status()?.registration_worlds.includes(world) === true;
  });
  const parsedNote = createValueMemo(() => normalizeSafeNote(note(), CONSIGNMENT_NOTE_MAX_BYTES));
  return {
    url,
    price,
    note,
    equipment,
    amount,
    availableWorld,
    parsedNote,
    inputRef(element: HTMLInputElement): void {
      input = element;
    },
    /** 提交已受理：链接与备注不再保留。 */
    clearSubmitted(): void {
      clearUrl();
      note.set("");
    },
  };
}

/** 草稿对应的链接、标价与备注三个字段；`idPrefix` 区分账户登记与免登录登记的控件 ID。 */
export function ListingDraftFields(props: {
  readonly idPrefix: "owned" | "direct";
  readonly draft: ReturnType<typeof createListingDraft>;
  readonly quote: { readonly fee: number; readonly net: number } | null;
}): JSX.Element {
  return (
    <>
      <EquipmentUrlField
        id={`${props.idPrefix}-equipment-url`}
        value={props.draft.url()}
        equipment={props.draft.equipment()}
        availableWorld={props.draft.availableWorld()}
        onInput={props.draft.url.set}
        inputRef={props.draft.inputRef}
      />
      <PriceField
        id={`${props.idPrefix}-asking-price`}
        value={props.draft.price()}
        amount={props.draft.amount()}
        quote={props.quote}
        onInput={props.draft.price.set}
      />
      <NoteField
        id={`${props.idPrefix}-listing-note`}
        value={props.draft.note()}
        onInput={props.draft.note.set}
      />
    </>
  );
}

/** 表单末尾的来源说明与提交按钮。 */
export function RegistrationFooter(props: { readonly disabled: boolean }): JSX.Element {
  return (
    <div class="public-consignment-register__footer">
      <p class="public-consignment-register__disclosure">{t("consignment-source-disclosure")}</p>
      <button
        class="ui-button ui-button--primary ui-button--block public-consignment-register__submit"
        type="submit"
        disabled={props.disabled}
      >
        {t("consignment-submit")}
      </button>
    </div>
  );
}

/** 能力未就绪时的加载、停用与不可用提示。 */
export function CapabilityNotice(props: {
  readonly capability: ConsignmentCapability | undefined;
  readonly refresh: () => void;
  /** 匿名访客：登记暂停时先给出登录引导。 */
  readonly anonymous?: boolean;
}): JSX.Element {
  return (
    <Switch>
      <Match when={props.capability === undefined}>
        <AsyncState kind="loading" title={t("data-loading")} detail="" />
      </Match>
      <Match when={props.capability?.kind === "disabled"}>
        <ConsignmentEmpty kind="unavailable" title={t("consignment-disabled")} />
      </Match>
      <Match when={props.capability?.kind === "read-only"}>
        {/* 只读是登记暂停而非故障：重试不会改变结果，只给出说明与返回市场的去处。 */}
        <Show when={props.anonymous === true}>
          <LoginPrompt message={t("command-login-required")} />
        </Show>
        <Notice tone="info">{t("consignment-registration-paused")}</Notice>
      </Match>
      <Match when={props.capability?.kind === "failed"}>
        <AsyncState
          kind="error"
          title={t("consignment-unavailable")}
          detail=""
          retry={{ label: t("data-retry"), onRetry: props.refresh }}
        />
      </Match>
    </Switch>
  );
}
