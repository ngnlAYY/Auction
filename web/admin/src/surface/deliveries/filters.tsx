// Delivery 检索筛选器组件：状态 + 收件人、参考编号、模板、类别、世界与时间。

import { useFocusElementByIdAfterRender } from "@auction/web-shared/platform/a11y";
import { createCell } from "@auction/web-shared/reactive/cell";
import { structuralEquals } from "@auction/web-shared/reactive/equality";
import { createValueMemo } from "@auction/web-shared/reactive/memo";
import { type Result, unreachable } from "@auction/web-shared/result";
import { rustTrim } from "@auction/web-shared/text";
import { t } from "@auction/web-shared/ui/i18n";
import type { JSX } from "@solidjs/web";
import { createEffect, For, Show, untrack } from "solid-js";

import { parseStrictRfc3339 } from "../../api/session-time";
import { datetimeLocalValue, type LocalTimeError, parseLocalDatetime } from "../../api/validation";
import { adminWorldLabel } from "../presentation";
import { DELIVERY_STATUS_VALUES, deliveryCategoryLabel, deliveryStatusLabel } from "./labels";

/** 提交前的筛选草稿；只在「应用筛选」时写入地址栏，输入过程不触发网络请求。 */
export interface DeliveryFiltersDraft {
  readonly recipient: string;
  readonly reference: string;
  readonly template: string;
  readonly category: string;
  readonly world: string;
  readonly createdFrom: string;
  readonly createdTo: string;
}

const DELIVERY_CATEGORY_VALUES: readonly string[] = [
  "outbid",
  "account",
  "intake",
  "settlement",
  "equipment",
  "operations",
  "manual",
];
const CREATED_FROM_FIELD = "delivery-created-from";
const CREATED_TO_FIELD = "delivery-created-to";

/** 只转换显示值，草稿在实际编辑前保留地址栏的精确时刻。 */
function timestampToLocalInput(value: string): string {
  if (parseStrictRfc3339(value) !== null) {
    return datetimeLocalValue(value) ?? "";
  }
  return value;
}

function timeBound(value: string): Result<string, LocalTimeError> {
  if (value === "" || parseStrictRfc3339(value) !== null) {
    return { ok: true, value };
  }
  // 无效边界不能降级成无界查询。
  return parseLocalDatetime(value);
}

function timeBoundError(issue: LocalTimeError): string {
  switch (issue) {
    case "invalid":
      return t("admin-auctions-invalid-local-time");
    case "nonexistent":
      return t("admin-auctions-nonexistent-local-time");
    case "ambiguous":
      return t("admin-auctions-ambiguous-local-time");
    default:
      return unreachable(issue);
  }
}

/** 投递检索筛选器的属性；状态立即写回地址栏，其余字段作为草稿在提交时写回。 */
export interface DeliveryFiltersProps {
  /** 当前状态筛选（地址栏恢复后的值）。 */
  readonly status: string;
  readonly recipient: string;
  readonly reference: string;
  readonly template: string;
  /** 类别筛选草稿；空串表示全部类别。 */
  readonly category: string;
  /** 世界筛选草稿；空串表示全部世界。 */
  readonly world: string;
  /** 创建时间下限草稿，保留地址栏的精确时刻直到编辑。 */
  readonly createdFrom: string;
  /** 创建时间上限草稿，保留地址栏的精确时刻直到编辑。 */
  readonly createdTo: string;
  readonly onStatusChange: (status: string) => void;
  /** 提交筛选时携带校验并裁剪后的草稿。 */
  readonly onFiltersChange: (filters: DeliveryFiltersDraft) => void;
  /** 一键清空全部筛选并回到第一页（未传入时退回逐项回调）。 */
  readonly onClear?: () => void;
}

const EMPTY_FILTERS: DeliveryFiltersDraft = {
  recipient: "",
  reference: "",
  template: "",
  category: "",
  world: "",
  createdFrom: "",
  createdTo: "",
};

/** 渲染投递检索筛选器；输入只改草稿，提交时才校验时间边界并通知页面。 */
export function DeliveryFilters(props: DeliveryFiltersProps): JSX.Element {
  const applied = createValueMemo<DeliveryFiltersDraft>(() => ({
    recipient: props.recipient,
    reference: props.reference,
    template: props.template,
    category: props.category,
    world: props.world,
    createdFrom: props.createdFrom,
    createdTo: props.createdTo,
  }));
  // 只取一次初值，后续由两段式 effect 同步已应用筛选。
  const draft = createCell<DeliveryFiltersDraft>(untrack(applied));
  const fromError = createCell<LocalTimeError | null>(null);
  const toError = createCell<LocalTimeError | null>(null);
  const rangeError = createCell(false);
  const focusElementById = useFocusElementByIdAfterRender();
  // 已应用筛选随前进/后退或提交变化时整体重建草稿；否则旧草稿会在下一次“应用”时把过期
  // 条件写回地址栏。已应用筛选不变时保留操作员尚未提交的编辑。
  createEffect(applied, (next) => {
    if (!structuralEquals(draft.peek(), next)) {
      draft.set(next);
    }
    fromError.set(null);
    toError.set(null);
    rangeError.set(false);
  });
  const submit = (event: SubmitEvent): void => {
    event.preventDefault();
    const current = draft();
    const from = timeBound(current.createdFrom);
    const to = timeBound(current.createdTo);
    fromError.set(from.ok ? null : from.error);
    toError.set(to.ok ? null : to.error);
    const fromNanos = from.ok && from.value !== "" ? parseStrictRfc3339(from.value) : null;
    const toNanos = to.ok && to.value !== "" ? parseStrictRfc3339(to.value) : null;
    const rangeInvalid = fromNanos !== null && toNanos !== null && fromNanos > toNanos;
    rangeError.set(rangeInvalid);
    if (!from.ok || !to.ok) {
      focusElementById(from.ok ? CREATED_TO_FIELD : CREATED_FROM_FIELD);
      return;
    }
    if (rangeInvalid) {
      focusElementById(CREATED_TO_FIELD);
      return;
    }
    props.onFiltersChange({
      recipient: rustTrim(current.recipient),
      reference: rustTrim(current.reference),
      template: rustTrim(current.template),
      category: current.category,
      world: current.world,
      createdFrom: from.value,
      createdTo: to.value,
    });
  };
  const hasClearableFilters = (): boolean => {
    const current = draft();
    return (
      props.status !== "" ||
      current.recipient !== "" ||
      current.reference !== "" ||
      current.template !== "" ||
      current.category !== "" ||
      current.world !== "" ||
      current.createdFrom !== "" ||
      current.createdTo !== ""
    );
  };
  // 次要条件折进 details：已有值或校验错误时默认展开，折叠不影响草稿与 URL 查询。
  const advancedActive = (): boolean => {
    const current = draft();
    return (
      current.template !== "" ||
      current.reference !== "" ||
      current.category !== "" ||
      current.world !== "" ||
      current.createdFrom !== "" ||
      current.createdTo !== "" ||
      fromError() !== null ||
      toError() !== null ||
      rangeError()
    );
  };
  const clearFilters = (): void => {
    draft.set(EMPTY_FILTERS);
    fromError.set(null);
    toError.set(null);
    rangeError.set(false);
    if (props.onClear !== undefined) {
      props.onClear();
      return;
    }
    if (props.status !== "") {
      props.onStatusChange("");
    }
    props.onFiltersChange(EMPTY_FILTERS);
  };
  return (
    <form class="ui-toolbar ui-toolbar--card admin-delivery-search" onSubmit={submit}>
      <label class="ui-field" for="delivery-status">
        <span class="ui-field__label">{t("delivery-filter")}</span>
        <select
          class="ui-input ui-input--select"
          id="delivery-status"
          value={props.status}
          onChange={(event) => props.onStatusChange(event.currentTarget.value)}
        >
          <option value="">{t("delivery-all")}</option>
          <For each={DELIVERY_STATUS_VALUES} keyed={false}>
            {(status) => <option value={status()}>{deliveryStatusLabel(status())}</option>}
          </For>
        </select>
      </label>
      <label class="ui-field" for="delivery-recipient">
        <span class="ui-field__label">{t("delivery-search-recipient")}</span>
        <input
          class="ui-input"
          id="delivery-recipient"
          type="text"
          maxlength="256"
          value={draft().recipient}
          onInput={(event) =>
            draft.update((current) => ({ ...current, recipient: event.currentTarget.value }))
          }
        />
      </label>
      <label class="ui-field" for="delivery-reference">
        <span class="ui-field__label">{t("delivery-search-reference")}</span>
        <input
          class="ui-input"
          id="delivery-reference"
          type="text"
          maxlength="36"
          value={draft().reference}
          onInput={(event) =>
            draft.update((current) => ({ ...current, reference: event.currentTarget.value }))
          }
        />
      </label>
      <details
        class="ui-disclosure ui-disclosure--link admin-filter-advanced admin-expand-on-desktop"
        open={advancedActive()}
      >
        <summary class="ui-disclosure__summary">{t("admin-audit-advanced-filters")}</summary>
        <div class="admin-filter-advanced__grid">
          <label class="ui-field" for="delivery-template">
            <span class="ui-field__label">{t("delivery-template")}</span>
            <input
              class="ui-input"
              id="delivery-template"
              type="text"
              maxlength="64"
              value={draft().template}
              onInput={(event) =>
                draft.update((current) => ({ ...current, template: event.currentTarget.value }))
              }
            />
          </label>
          <label class="ui-field" for="delivery-category">
            <span class="ui-field__label">{t("delivery-category")}</span>
            <select
              class="ui-input ui-input--select"
              id="delivery-category"
              value={draft().category}
              onChange={(event) =>
                draft.update((current) => ({ ...current, category: event.currentTarget.value }))
              }
            >
              <option value="">{t("delivery-category-all")}</option>
              <For each={DELIVERY_CATEGORY_VALUES} keyed={false}>
                {(value) => <option value={value()}>{deliveryCategoryLabel(value())}</option>}
              </For>
            </select>
          </label>
          <label class="ui-field" for="delivery-world">
            <span class="ui-field__label">{t("delivery-world")}</span>
            <select
              class="ui-input ui-input--select"
              id="delivery-world"
              value={draft().world}
              onChange={(event) =>
                draft.update((current) => ({ ...current, world: event.currentTarget.value }))
              }
            >
              <option value="">{t("delivery-world-all")}</option>
              <option value="main">{adminWorldLabel("main")}</option>
              <option value="isekai">{adminWorldLabel("isekai")}</option>
            </select>
          </label>
          <label class="ui-field" for={CREATED_FROM_FIELD}>
            <span class="ui-field__label">{t("delivery-created-from")}</span>
            <input
              class="ui-input"
              id={CREATED_FROM_FIELD}
              type="datetime-local"
              aria-invalid={fromError() === null ? "false" : "true"}
              aria-describedby={fromError() === null ? undefined : "delivery-created-from-error"}
              value={timestampToLocalInput(draft().createdFrom)}
              onInput={(event) => {
                const value = event.currentTarget.value;
                if (fromError.peek() !== null && timeBound(value).ok) {
                  fromError.set(null);
                }
                if (rangeError.peek()) {
                  rangeError.set(false);
                }
                draft.update((current) => ({ ...current, createdFrom: value }));
              }}
            />
            <Show when={fromError()}>
              {(issue) => (
                <small id="delivery-created-from-error" class="ui-field__error" role="alert">
                  {timeBoundError(issue())}
                </small>
              )}
            </Show>
          </label>
          <label class="ui-field" for={CREATED_TO_FIELD}>
            <span class="ui-field__label">{t("delivery-created-to")}</span>
            <input
              class="ui-input"
              id={CREATED_TO_FIELD}
              type="datetime-local"
              aria-invalid={toError() === null && !rangeError() ? "false" : "true"}
              aria-describedby={
                toError() !== null
                  ? "delivery-created-to-error"
                  : rangeError()
                    ? "delivery-created-range-error"
                    : undefined
              }
              value={timestampToLocalInput(draft().createdTo)}
              onInput={(event) => {
                const value = event.currentTarget.value;
                if (toError.peek() !== null && timeBound(value).ok) {
                  toError.set(null);
                }
                if (rangeError.peek()) {
                  rangeError.set(false);
                }
                draft.update((current) => ({ ...current, createdTo: value }));
              }}
            />
            <Show when={toError()}>
              {(issue) => (
                <small id="delivery-created-to-error" class="ui-field__error" role="alert">
                  {timeBoundError(issue())}
                </small>
              )}
            </Show>
            <Show when={rangeError()}>
              <small id="delivery-created-range-error" class="ui-field__error" role="alert">
                {t("delivery-created-range")}
              </small>
            </Show>
          </label>
        </div>
      </details>
      <div class="ui-toolbar__actions">
        <button class="ui-button ui-button--primary" type="submit">
          {t("delivery-search-apply")}
        </button>
        <Show when={hasClearableFilters()}>
          <button class="ui-button" type="button" onClick={clearFilters}>
            {t("admin-audit-clear")}
          </button>
        </Show>
      </div>
    </form>
  );
}
