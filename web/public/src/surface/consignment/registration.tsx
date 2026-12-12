// Solid Public 装备登记页，能力受限时只展示说明；未登录访客默认进入非寄售登记。

import type { ListingMode } from "@auction/contracts/dto/public/consignment";
import { createCell } from "@auction/web-shared/reactive/cell";
import { createValueMemo } from "@auction/web-shared/reactive/memo";
import { useRouter } from "@auction/web-shared/router";
import { AsyncState } from "@auction/web-shared/ui/components/async-state";
import { Notice } from "@auction/web-shared/ui/components/notice";
import { t } from "@auction/web-shared/ui/i18n";
import type { JSX } from "@solidjs/web";
import { createEffect, onCleanup, Show } from "solid-js";
import { CONSIGNMENT_NOTE_MAX_BYTES, normalizeSafeNote } from "../../api/consignment-note";
import type { ConsignmentPrivateError } from "../../api/consignment-private";
import { type ConsignmentCapability, useConsignmentCapability } from "./capability";
import { DirectRegistration } from "./direct-registration";
import { useConsignmentPending } from "./pending";
import { PendingCommand } from "./pending-view";
import {
  consignmentErrorMessage,
  ownedConsignmentHref,
  PrivateConsignmentPage,
} from "./private-page";
import { useConsignmentRefresh } from "./refresh";
import {
  AllowOffersField,
  CapabilityNotice,
  EquipmentUrlField,
  ModeChoice,
  NoteField,
  PriceField,
  RegistrationHeader,
} from "./registration-controls";
import {
  estimatedQuote,
  listingPrice,
  registrationEquipment,
  registrationFee,
} from "./registration-input";

/** 登记页入口，链接草稿由当前表单独占；未登录访客只可做非寄售登记。 */
export function RegistrationForm(): JSX.Element {
  return (
    <PrivateConsignmentPage title={t("consignment-new")} anonymous={() => <DirectRegistration />}>
      {(_userId, canUse) => <Registration canUse={canUse} />}
    </PrivateConsignmentPage>
  );
}

function Registration(props: { readonly canUse: () => boolean }): JSX.Element {
  const router = useRouter();
  const capability = useConsignmentCapability();
  const feeRejected = createCell<ConsignmentCapability | undefined>(undefined);
  const checkingFee = () => feeRejected() !== undefined && feeRejected() === capability();
  const status = () => {
    const value = capability();
    return value?.kind === "ready" && !checkingFee() ? value.status : null;
  };
  const mode = createCell<ListingMode | null>(null);
  const url = createCell("");
  const price = createCell("");
  const note = createCell("");
  const allowOffers = createCell(true);
  const error = createCell<ConsignmentPrivateError | null>(null);
  let input: HTMLInputElement | null = null;
  const clearUrl = () => {
    url.set("");
    if (input !== null) input.value = "";
  };
  onCleanup(clearUrl);

  const pending = useConsignmentPending(props.canUse, (result, record) => {
    if (record.operation !== "register") return;
    if (result.ok) {
      if (result.value.listing_id !== null)
        router.push(ownedConsignmentHref(result.value.listing_id));
      return;
    }
    error.set(result.error);
    if (result.error.code === "fee_changed") {
      feeRejected.set(capability());
      capability.refresh();
    }
  });
  // 费率拒绝触发能力重读；刷新落定后提示已不再是当前输入的错误，随表单重新出现一并清除。
  createEffect(checkingFee, (checking) => {
    if (!checking && error.peek()?.code === "fee_changed") error.set(null);
  });
  useConsignmentRefresh(() => false, capability.refresh);

  const equipment = createValueMemo(() => registrationEquipment(url()));
  const amount = createValueMemo(() =>
    listingPrice(price(), status()?.min_price, status()?.max_price),
  );
  const readyMode = createValueMemo(() => {
    const selected = mode();
    return selected !== null && status()?.registration_modes.includes(selected) ? selected : null;
  });
  const quote = createValueMemo(() => {
    const current = status();
    const selected = readyMode();
    const value = amount();
    return current === null || selected === null || value === null
      ? null
      : estimatedQuote(value, registrationFee(selected, current));
  });
  const availableWorld = createValueMemo(() => {
    const world = equipment()?.world_id;
    return world !== undefined && status()?.registration_worlds.includes(world) === true;
  });
  const parsedNote = createValueMemo(() => normalizeSafeNote(note(), CONSIGNMENT_NOTE_MAX_BYTES));
  const canSubmit = () =>
    props.canUse() &&
    !pending.blocked() &&
    readyMode() !== null &&
    availableWorld() &&
    amount() !== null &&
    parsedNote().ok;

  return (
    <div class="ui-page ui-page--form public-consignment-register-page">
      <RegistrationHeader status={status()} signedIn={true} />
      <CapabilityNotice capability={capability()} refresh={capability.refresh} />
      <PendingCommand
        pending={pending}
        canUse={props.canUse()}
        registration
        canRetryRegistration={status() !== null}
      />
      <Show when={error()}>
        {(failure) => <Notice tone="danger">{consignmentErrorMessage(failure())}</Notice>}
      </Show>
      <Show when={status()} keyed={false}>
        {(current) => (
          <form
            class="ui-panel public-consignment-register-form"
            autocomplete="off"
            onSubmit={(event) => {
              event.preventDefault();
              const snapshot = status();
              const selected = readyMode();
              const identity = equipment();
              const value = amount();
              const safeNote = parsedNote();
              if (
                !canSubmit() ||
                snapshot === null ||
                selected === null ||
                identity === null ||
                value === null ||
                !safeNote.ok
              )
                return;
              // 不变量 1、6、7、10：冻结本次确认的身份、金额和费率，链接不进入恢复记录。
              error.set(null);
              if (
                pending.submit(
                  {
                    operation: "register",
                    ...identity,
                    mode: selected,
                    price: value,
                    expected_fee_bps: registrationFee(selected, snapshot),
                    allow_offers: allowOffers.peek(),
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
            <fieldset
              class="public-consignment-register-form__body"
              disabled={pending.blocked() || !props.canUse()}
            >
              <ModeChoice status={current()} mode={readyMode()} onChange={mode.set} />
              <Show when={readyMode() === null}>
                <p class="ui-field__hint">{t("consignment-mode-select-hint")}</p>
              </Show>
              <EquipmentUrlField
                id="owned-equipment-url"
                value={url()}
                equipment={equipment()}
                availableWorld={availableWorld()}
                onInput={url.set}
                inputRef={(element) => {
                  input = element;
                }}
              />
              <PriceField
                id="owned-asking-price"
                value={price()}
                amount={amount()}
                quote={quote()}
                onInput={price.set}
              />
              <NoteField id="owned-listing-note" value={note()} onInput={note.set} />
              <AllowOffersField
                id="owned-allow-offers"
                checked={allowOffers()}
                onChange={allowOffers.set}
              />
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
            </fieldset>
          </form>
        )}
      </Show>
      <Show when={checkingFee()}>
        <AsyncState kind="loading" title={t("data-loading")} detail="" />
      </Show>
    </div>
  );
}
