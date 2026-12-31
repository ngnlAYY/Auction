// 代理授权创建表单及其提交状态。

import { MAX_PUBLIC_BID_AMOUNT } from "@auction/contracts/dto/public/commands";
import { createCell } from "@auction/web-shared/reactive/cell";
import { createValueMemo } from "@auction/web-shared/reactive/memo";
import { formatCreditAmount } from "@auction/web-shared/ui/format";
import { t } from "@auction/web-shared/ui/i18n";
import type { JSX } from "@solidjs/web";
import { createEffect, Show, untrack, useContext } from "solid-js";

import { parseCreditAmount } from "../../catalog/presentation";
import { BidFormActions, createSettledFocus, FormError, ProxyMaximumInput } from "../form";
import {
  ConfirmPanel,
  initialProxyAmount,
  type PendingProxyCommand,
  type ProxyConfirmCommand,
  PublicCommandIdentityContext,
} from "../pending";

/** 代理授权创建表单；新建模式与上限只按冻结策略和当前 lot 状态计算。 */
export function ProxyCreateForm(props: {
  readonly lotId: string;
  readonly initialMinimum: number;
  readonly lotStatus: string;
  readonly allowSlow: boolean;
  /** 该场冻结策略的代理默认模式；未知时表单失败关闭。 */
  readonly defaultMode: string | null;
  readonly canSubmit: boolean;
  readonly blocked: boolean;
  readonly blockedReason: string;
  /** 由弹窗宿主注入的两阶段确认命令 hook（创建实例；见 ProxyFormInput）。 */
  readonly command: ProxyConfirmCommand;
  readonly onSubmit: (pending: PendingProxyCommand) => void;
  readonly onClose: () => void;
}): JSX.Element {
  const identity = useContext(PublicCommandIdentityContext);
  const maximumId = () => `public-proxy-maximum-${props.lotId}`;
  const modeName = () => `public-proxy-mode-${props.lotId}`;
  const fastModeId = () => `${modeName()}-fast`;
  const slowModeId = () => `${modeName()}-slow`;
  const fastHintId = () => `${modeName()}-fast-hint`;
  const slowHintId = () => `${modeName()}-slow-hint`;
  const slowReasonId = () => `${modeName()}-slow-disabled`;
  const slowDescribedBy = () =>
    props.allowSlow ? slowHintId() : `${slowHintId()} ${slowReasonId()}`;
  const maximumAmount = createCell(initialProxyAmount(props.initialMinimum));
  const initialMode = createValueMemo(() => initialProxyMode(props.defaultMode, props.allowSlow));
  // 策略未知时整张表单禁用（见下方 `blocked`），占位选项不会被提交。
  const mode = createCell(initialMode() ?? "fast");
  // 弹窗打开期间进入终阶段：慢速单选已禁用，选中项退为快速。
  createEffect(
    () => props.allowSlow,
    (allowSlow) => {
      if (!allowSlow && mode.peek() === "slow") mode.set("fast");
    },
  );
  // 最低上限随价格更新：草稿仍是上一份默认值时重同步，玩家已改写的输入保持原样。
  let lastDefault = initialProxyAmount(untrack(() => props.initialMinimum));
  createEffect(
    () => initialProxyAmount(props.initialMinimum),
    (next) => {
      if (maximumAmount.peek() === lastDefault) maximumAmount.set(next);
      lastDefault = next;
    },
  );
  const validation = createCell<string | null>(null);
  // 冻结策略的默认模式未知（只有往期目录拼装的已结算场次）时不提供新建，不替玩家假设模式。
  const biddingOpen = () => props.lotStatus === "live" && initialMode() !== null;
  const limitReached = () => props.initialMinimum > MAX_PUBLIC_BID_AMOUNT;
  const blocked = () => props.blocked || !biddingOpen() || limitReached();
  const submitDisabled = () => blocked() || !props.canSubmit;
  const blockedReason = () => {
    if (!biddingOpen()) {
      return t("bid-unavailable");
    }
    if (limitReached()) {
      return t("bid-limit-note");
    }
    return props.blockedReason;
  };
  const confirmationId = () => `public-proxy-create-confirmation-${props.lotId}`;
  const confirmation = createValueMemo((): { amount: number; modeLabel: string } | null => {
    const pending = props.command.confirmation();
    if (pending === null || pending.kind !== "create") {
      return null;
    }
    return {
      amount: pending.amount,
      modeLabel: pending.mode === "slow" ? t("proxy-mode-slow") : t("proxy-mode-fast"),
    };
  });
  const confirming = () => confirmation() !== null;
  const maximumFocus = createSettledFocus();

  return (
    <section class="public-auction-bid-form">
      <form
        onSubmit={(event) => {
          event.preventDefault();
          if (submitDisabled()) {
            return;
          }
          const currentCommand = props.command;
          const currentConfirmation = currentCommand.confirmation();
          let pending: PendingProxyCommand;
          if (currentConfirmation !== null) {
            if (currentConfirmation.kind !== "create") {
              currentCommand.reset();
              return;
            }
            if (currentConfirmation.amount > MAX_PUBLIC_BID_AMOUNT) {
              currentCommand.cancelConfirmation();
              validation.set(t("proxy-invalid-amount"));

              return;
            }
            if (currentConfirmation.amount < props.initialMinimum) {
              currentCommand.cancelConfirmation();
              validation.set(
                t("proxy-below-minimum", {
                  price: formatCreditAmount(props.initialMinimum),
                }),
              );

              return;
            }
            if (currentConfirmation.mode === "slow" && !props.allowSlow) {
              currentCommand.cancelConfirmation();
              validation.set(t("proxy-slow-forbidden"));

              return;
            }
            pending = currentConfirmation;
          } else {
            const value = parseCreditAmount(maximumAmount());
            if (value === null) {
              validation.set(t("proxy-invalid-amount"));

              return;
            }
            if (value < props.initialMinimum) {
              validation.set(
                t("proxy-below-minimum", {
                  price: formatCreditAmount(props.initialMinimum),
                }),
              );

              return;
            }
            const selectedMode = mode();
            if (selectedMode === "slow" && !props.allowSlow) {
              validation.set(t("proxy-slow-forbidden"));

              return;
            }
            currentCommand.begin(`${value}:${selectedMode}`, (commandId) => ({
              kind: "create",
              userId: identity.userId,
              amount: value,
              mode: selectedMode,
              commandId,
            }));
            validation.set(null);
            return;
          }
          validation.set(null);
          // 上面的确认守卫已保证此处必为 Create。
          if (pending.kind !== "create") {
            return;
          }
          props.onSubmit(pending);
        }}
      >
        <Show
          when={confirmation()}
          fallback={
            <>
              {/* 当前价与最低价已由弹窗顶部的拍品摘要展示，表单内不再重复。 */}
              <ProxyMaximumInput
                id={maximumId()}
                label={t("proxy-create-maximum-label")}
                hintId="public-proxy-amount-hint"
                errorId="public-proxy-error"
                amount={maximumAmount}
                validation={validation}
                inputRef={maximumFocus.ref}
                disabled={blocked()}
              />
              <p class="public-auction-bid-form__meta">{t("proxy-maximum-hint")}</p>
              <p class="public-auction-bid-form__hint">{t("proxy-shorthand-hint")}</p>
              <fieldset disabled={blocked()}>
                <legend>{t("proxy-create-mode-label")}</legend>
                <div class="public-auction-bid-form__mode">
                  <input
                    id={fastModeId()}
                    type="radio"
                    name={modeName()}
                    value="fast"
                    checked={mode() === "fast"}
                    aria-describedby={fastHintId()}
                    onChange={() => mode.set("fast")}
                  />
                  <label for={fastModeId()}>{t("proxy-mode-fast")}</label>
                  <p id={fastHintId()} class="public-auction-bid-form__mode-hint">
                    {t("proxy-mode-fast-hint")}
                  </p>
                </div>
                <div class="public-auction-bid-form__mode">
                  <input
                    id={slowModeId()}
                    type="radio"
                    name={modeName()}
                    value="slow"
                    checked={mode() === "slow"}
                    disabled={!props.allowSlow}
                    aria-describedby={slowDescribedBy()}
                    onChange={() => mode.set("slow")}
                  />
                  <label for={slowModeId()}>{t("proxy-mode-slow")}</label>
                  <p id={slowHintId()} class="public-auction-bid-form__mode-hint">
                    {t("proxy-mode-slow-hint")}
                  </p>
                </div>
              </fieldset>
              <Show when={!props.allowSlow}>
                <p id={slowReasonId()} class="public-auction-bid-form__hint" role="note">
                  {t("proxy-slow-forbidden")}
                </p>
              </Show>
            </>
          }
        >
          {(current) => (
            <ConfirmPanel
              id={confirmationId()}
              typeLabel={`${t("bid-tab-proxy")} · ${current().modeLabel}`}
              amount={formatCreditAmount(current().amount)}
              note={t("proxy-binding-note")}
            />
          )}
        </Show>
        <Show when={blocked()}>
          <p class="ui-field-message ui-field-message--hint" role="note">
            {blockedReason()}
          </p>
        </Show>
        <FormError id="public-proxy-error" message={validation()} />
        <BidFormActions
          command={props.command}
          confirming={confirming()}
          backLabel={confirming() ? t("proxy-confirm-back") : t("dialog-cancel")}
          submitLabel={confirming() ? t("proxy-create-confirm-submit") : t("proxy-create-submit")}
          disabled={submitDisabled()}
          describedBy={confirming() ? confirmationId() : undefined}
          onClose={() => props.onClose()}
          onBack={maximumFocus.focus}
        />
      </form>
    </section>
  );
}

/** 代理新建表单的初始模式：取该场冻结策略的默认模式；慢速当前不可新建（终阶段）时退为快速，
 * 玩家仍可切换，提交照常显式携带模式。策略未知或不在闭集内时返回 `null`，由表单失败关闭。
 * 仅供测试使用。 */
export function initialProxyMode(
  defaultMode: string | null,
  allowSlow: boolean,
): "slow" | "fast" | null {
  if (defaultMode === null) {
    return null;
  }
  switch (defaultMode) {
    case "slow":
      return allowSlow ? "slow" : "fast";
    case "fast":
      return "fast";
    default:
      return null;
  }
}
