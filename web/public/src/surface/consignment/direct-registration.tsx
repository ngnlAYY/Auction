// 未登录访客的非寄售登记：默认选中非寄售并直接展示表单，寄售模式提示登录；受理后可按命令 ID 查看进度。

import type { DirectListingProgress, ListingMode } from "@auction/contracts/dto/public/consignment";
import { createCell } from "@auction/web-shared/reactive/cell";
import { createValueMemo } from "@auction/web-shared/reactive/memo";
import { createTaskScope } from "@auction/web-shared/reactive/tasks";
import { rustTrim, utf8ByteLength } from "@auction/web-shared/text";
import { Notice } from "@auction/web-shared/ui/components/notice";
import { t } from "@auction/web-shared/ui/i18n";
import type { JSX } from "@solidjs/web";
import { onCleanup, Show } from "solid-js";

import { fetchDirectCommand } from "../../api/consignment-direct";
import { CONSIGNMENT_NOTE_MAX_BYTES, normalizeSafeNote } from "../../api/consignment-note";
import type { ConsignmentPrivateError } from "../../api/consignment-private";
import { useConsignmentCapability } from "./capability";
import { type DirectPending, useDirectPending } from "./direct-pending";
import { listingReasonKey, listingStateKey } from "./labels";
import { ReenterUrl } from "./pending-view";
import { consignmentErrorMessage, LoginPrompt } from "./private-page";
import {
  CapabilityNotice,
  EquipmentUrlField,
  ModeChoice,
  NoteField,
  PriceField,
  RegistrationHeader,
} from "./registration-controls";
import { estimatedQuote, listingPrice, registrationEquipment } from "./registration-input";

const MAX_SELLER_GAME_NAME_BYTES = 128;
const SELLER_NAME_ID = "direct-seller-game-name";
const SELLER_NAME_HINT_ID = "direct-seller-game-name-hint";
const SELLER_NAME_ERROR_ID = "direct-seller-game-name-error";

/** 本地只拦截明显无效的名称；规范与凭据形状由服务端裁定。 */
function sellerGameName(text: string): string | null {
  return text !== "" &&
    text === rustTrim(text) &&
    utf8ByteLength(text) <= MAX_SELLER_GAME_NAME_BYTES
    ? text
    : null;
}

/** 免登录登记入口；默认进入非寄售表单，寄售仍需账户会话。 */
export function DirectRegistration(): JSX.Element {
  const capability = useConsignmentCapability();
  const status = () => {
    const value = capability();
    return value?.kind === "ready" ? value.status : null;
  };
  const mode = createCell<ListingMode | null>(null);
  const name = createCell("");
  const url = createCell("");
  const price = createCell("");
  const note = createCell("");
  const error = createCell<ConsignmentPrivateError | null>(null);
  const accepted = createCell<{ command_id: string; listing_id: string } | null>(null);
  let input: HTMLInputElement | null = null;
  const clearUrl = () => {
    url.set("");
    if (input !== null) input.value = "";
  };
  onCleanup(clearUrl);

  const pending = useDirectPending((result) => {
    if (result.ok) accepted.set(result.value);
    else error.set(result.error);
  });

  // 未登录访客只能提交非寄售挂单，默认高亮并展开“非寄售”模式，减少空白选择步骤。
  const readyMode = createValueMemo<ListingMode | null>(() => {
    const available = status()?.registration_modes;
    if (available === undefined) return null;
    const selected = mode();
    if (selected !== null) return available.includes(selected) ? selected : null;
    return available.includes("direct") ? "direct" : null;
  });
  const equipment = createValueMemo(() => registrationEquipment(url()));
  const amount = createValueMemo(() =>
    listingPrice(price(), status()?.min_price, status()?.max_price),
  );
  const directQuote = createValueMemo(() => {
    const value = amount();
    return value === null ? null : estimatedQuote(value, 0);
  });
  const availableWorld = createValueMemo(() => {
    const world = equipment()?.world_id;
    return world !== undefined && status()?.registration_worlds.includes(world) === true;
  });
  const nameInvalid = () => name() !== "" && sellerGameName(name()) === null;
  const parsedNote = createValueMemo(() => normalizeSafeNote(note(), CONSIGNMENT_NOTE_MAX_BYTES));
  const canSubmit = () =>
    !pending.blocked() &&
    readyMode() === "direct" &&
    sellerGameName(name()) !== null &&
    availableWorld() &&
    amount() !== null &&
    parsedNote().ok;

  return (
    <div class="ui-page ui-page--form public-consignment-register-page">
      <RegistrationHeader status={status()} signedIn={false} />
      <CapabilityNotice capability={capability()} refresh={capability.refresh} anonymous />
      <DirectPendingNotice pending={pending} />
      <Show when={error()}>
        {(failure) => <Notice tone="danger">{consignmentErrorMessage(failure())}</Notice>}
      </Show>
      <Show when={accepted()} keyed>
        {(receipt) => (
          <DirectAccepted
            commandId={receipt.command_id}
            onAnother={() => {
              if (pending.dismiss()) accepted.set(null);
            }}
          />
        )}
      </Show>
      <Show when={accepted() === null ? status() : null} keyed={false}>
        {(current) => (
          <form
            class="ui-panel public-consignment-register-form"
            autocomplete="off"
            onSubmit={(event) => {
              event.preventDefault();
              const seller = sellerGameName(name.peek());
              const identity = equipment();
              const value = amount();
              const safeNote = parsedNote();
              if (
                !canSubmit() ||
                seller === null ||
                identity === null ||
                value === null ||
                !safeNote.ok
              )
                return;
              // 不变量 1、6、7：冻结本次确认的名称、装备标识与金额，链接不进入恢复记录。
              error.set(null);
              if (
                pending.submit(
                  {
                    seller_game_name: seller,
                    ...identity,
                    price: value,
                    ...(safeNote.value !== null ? { note: safeNote.value } : {}),
                  },
                  url.peek(),
                )
              ) {
                clearUrl();
                note.set("");
              }
            }}
          >
            <fieldset class="public-consignment-register-form__body" disabled={pending.blocked()}>
              <ModeChoice status={current()} mode={readyMode()} anonymous onChange={mode.set} />
              <Show when={readyMode() === "consigned"}>
                <LoginPrompt message={t("consignment-consigned-login-required")} />
              </Show>
              <Show when={readyMode() === "direct"}>
                <div class="ui-field">
                  <label class="ui-field__label" for={SELLER_NAME_ID}>
                    {t("consignment-seller-game-name")}
                  </label>
                  <input
                    class="ui-input"
                    id={SELLER_NAME_ID}
                    autocomplete="off"
                    autocapitalize="none"
                    spellcheck={false}
                    maxlength="128"
                    placeholder={t("consignment-seller-game-name-placeholder")}
                    aria-invalid={nameInvalid() ? "true" : "false"}
                    aria-describedby={
                      nameInvalid()
                        ? `${SELLER_NAME_HINT_ID} ${SELLER_NAME_ERROR_ID}`
                        : SELLER_NAME_HINT_ID
                    }
                    value={name()}
                    onInput={(event) => name.set(event.currentTarget.value)}
                  />
                  <p id={SELLER_NAME_HINT_ID} class="ui-field__hint">
                    {t("consignment-seller-game-name-notice")}
                  </p>
                  <Show when={nameInvalid()}>
                    <p id={SELLER_NAME_ERROR_ID} class="ui-field__error" role="alert">
                      {t("consignment-invalid-seller-game-name")}
                    </p>
                  </Show>
                </div>
                <EquipmentUrlField
                  id="direct-equipment-url"
                  value={url()}
                  equipment={equipment()}
                  availableWorld={availableWorld()}
                  onInput={url.set}
                  inputRef={(element) => {
                    input = element;
                  }}
                />
                <PriceField
                  id="direct-asking-price"
                  value={price()}
                  amount={amount()}
                  quote={directQuote()}
                  onInput={price.set}
                />
                <NoteField id="direct-listing-note" value={note()} onInput={note.set} />
                <div class="public-consignment-register__footer">
                  <p class="public-consignment-register__disclosure">
                    {t("consignment-source-disclosure")}
                  </p>
                  <button
                    class="ui-button ui-button--primary ui-button--block public-consignment-register__submit"
                    type="submit"
                    disabled={!canSubmit()}
                  >
                    {t("consignment-submit")}
                  </button>
                </div>
              </Show>
            </fieldset>
          </form>
        )}
      </Show>
    </div>
  );
}

/** 结果未知时只能查原决定；查无记录后才可重新输入同一装备的链接原样重送。 */
function DirectPendingNotice(props: { readonly pending: DirectPending }): JSX.Element {
  return (
    <>
      <Show when={props.pending.record()}>
        <section
          class="ui-panel ui-panel--status-warn public-consignment-account__pending"
          aria-label={t("consignment-pending")}
        >
          <p role="status">{t("consignment-pending")}</p>
          <button
            class="ui-button"
            type="button"
            disabled={props.pending.busy()}
            onClick={() => props.pending.check()}
          >
            {t("data-retry")}
          </button>
          <Show when={props.pending.missing()}>
            <ReenterUrl disabled={props.pending.busy()} onRetry={props.pending.retry} />
          </Show>
        </section>
      </Show>
      <Show when={props.pending.error()}>
        {(error) => <Notice tone="danger">{consignmentErrorMessage(error())}</Notice>}
      </Show>
    </>
  );
}

/** 受理回执：免登录挂单没有本人页，凭命令 ID 读取当前进度。 */
function DirectAccepted(props: {
  readonly commandId: string;
  readonly onAnother: () => void;
}): JSX.Element {
  const progress = createCell<DirectListingProgress | null>(null);
  const error = createCell<ConsignmentPrivateError | null>(null);
  const busy = createCell(false);
  const tasks = createTaskScope();
  const refresh = () => {
    if (busy.peek() || !tasks.alive()) return;
    busy.set(true);
    error.set(null);
    tasks.spawn(async (context) => {
      const result = await fetchDirectCommand(props.commandId, context.signal);
      if (!context.alive()) return;
      busy.set(false);
      if (result.ok) progress.set(result.value.listing);
      else {
        progress.set(null);
        error.set(result.error);
      }
    });
  };
  // 聚合拒绝态没有独立文案，只显示原因。
  const stateLabel = (current: DirectListingProgress) => {
    const key = listingStateKey(current.effective_state);
    return key === null ? "" : t(key);
  };
  return (
    <section
      class="ui-panel ui-panel--status-ok public-consignment-register__accepted"
      aria-label={t("consignment-direct-accepted")}
    >
      <p class="public-consignment-register__accepted-title" role="status">
        {t("consignment-direct-accepted")}
      </p>
      <Show when={progress()}>
        {(current) => (
          <p class="public-consignment-register__accepted-progress">
            {stateLabel(current())}
            <Show when={current().effective_reason}>
              {(reason) => <> {t(listingReasonKey(reason()))}</>}
            </Show>
          </p>
        )}
      </Show>
      <div class="public-consignment-register__accepted-actions">
        <button
          class="ui-button ui-button--primary"
          type="button"
          disabled={busy()}
          onClick={refresh}
        >
          {t("consignment-direct-progress")}
        </button>
        <button type="button" class="ui-button" onClick={() => props.onAnother()}>
          {t("consignment-direct-register-another")}
        </button>
      </div>
      <Show when={error()}>
        {(failure) => <Notice tone="danger">{consignmentErrorMessage(failure())}</Notice>}
      </Show>
    </section>
  );
}
