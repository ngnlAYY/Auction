// 出价记录与履约进度共用的拍品编号筛选条；草稿与写址由 `useLotFilterDraft` 持有。

import { t } from "@auction/web-shared/ui/i18n";
import type { JSX } from "@solidjs/web";
import { Show } from "solid-js";

import type { useLotFilterDraft } from "./bid-log/lots";

/** lot 筛选生效的防抖窗口：输入停顿后才应用筛选并无历史记录地写回地址栏，连续输入只发一次
 * 记录请求。 */
export const LOT_FILTER_WRITE_DEBOUNCE_MILLIS = 300;

export function LotFilterToolbar(props: {
  readonly id: string;
  readonly errorId: string;
  readonly class: string;
  readonly errorClass: string;
  readonly lot: ReturnType<typeof useLotFilterDraft>;
  readonly disabled: boolean;
  readonly label: string;
  readonly placeholder: string;
  readonly clearLabel: string;
  readonly invalidLabel: string;
  readonly onClear: () => void;
}): JSX.Element {
  return (
    <div class={props.class}>
      <label for={props.id}>{props.label}</label>
      <input
        class="ui-input ui-input--sm"
        id={props.id}
        name="lot"
        autocomplete="off"
        type="search"
        enterkeyhint="search"
        autocapitalize="none"
        spellcheck="false"
        value={props.lot.draft()}
        disabled={props.disabled}
        placeholder={props.placeholder}
        aria-invalid={props.lot.interacted() && props.lot.draftError() !== null ? "true" : "false"}
        aria-describedby={props.lot.draftError() === null ? undefined : props.errorId}
        onInput={(event) => props.lot.input(event.currentTarget.value)}
        onBlur={() => props.lot.blur()}
      />
      <Show when={props.lot.draft() !== "" || !props.lot.appliedValid()}>
        <button
          type="button"
          class="ui-button ui-button--sm"
          disabled={props.disabled}
          onClick={() => props.onClear()}
        >
          {props.clearLabel}
        </button>
      </Show>
      <Show when={props.lot.draftError() !== null}>
        {/* 节点连同文字一起插入时 polite 区域常不播报；错误只在离开输入框后出现，用 alert 不会打断输入。 */}
        <p id={props.errorId} class={props.errorClass} role="alert">
          {props.lot.draftError() === "duplicate"
            ? t("filter-error-duplicate")
            : props.invalidLabel}
          <Show when={props.lot.errorOriginal() !== null}>
            <bdi> {props.lot.errorOriginal()}</bdi>
          </Show>
        </p>
      </Show>
    </div>
  );
}
