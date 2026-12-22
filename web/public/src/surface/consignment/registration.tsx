// Solid Public 装备登记页，能力受限时只展示说明；未登录访客默认进入非寄售登记。

import type { ListingMode } from "@auction/contracts/dto/public/consignment";
import { createCell } from "@auction/web-shared/reactive/cell";
import { createValueMemo } from "@auction/web-shared/reactive/memo";
import { useRouter } from "@auction/web-shared/router";
import { AsyncState } from "@auction/web-shared/ui/components/async-state";
import { Notice } from "@auction/web-shared/ui/components/notice";
import { t } from "@auction/web-shared/ui/i18n";
import type { JSX } from "@solidjs/web";
import { createEffect, Show } from "solid-js";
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
  createListingDraft,
  ListingDraftFields,
  ModeChoice,
  RegistrationFooter,
  RegistrationHeader,
} from "./registration-controls";
import { estimatedQuote, registrationFee } from "./registration-input";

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
  const draft = createListingDraft(status);
  const allowOffers = createCell(true);
  const error = createCell<ConsignmentPrivateError | null>(null);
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

  const readyMode = createValueMemo(() => {
    const selected = mode();
    return selected !== null && status()?.registration_modes.includes(selected) ? selected : null;
  });
  const quote = createValueMemo(() => {
    const current = status();
    const selected = readyMode();
    const value = draft.amount();
    return current === null || selected === null || value === null
      ? null
      : estimatedQuote(value, registrationFee(selected, current));
  });
  const canSubmit = () =>
    props.canUse() &&
    !pending.blocked() &&
    readyMode() !== null &&
    draft.availableWorld() &&
    draft.amount() !== null &&
    draft.parsedNote().ok;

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
              const identity = draft.equipment();
              const value = draft.amount();
              const safeNote = draft.parsedNote();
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
                  draft.url.peek(),
                )
              ) {
                draft.clearSubmitted();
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
              <ListingDraftFields idPrefix="owned" draft={draft} quote={quote()} />
              <AllowOffersField
                id="owned-allow-offers"
                checked={allowOffers()}
                onChange={allowOffers.set}
              />
              <RegistrationFooter disabled={!canSubmit()} />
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
