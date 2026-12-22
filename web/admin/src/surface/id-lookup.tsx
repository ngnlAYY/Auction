// 按 UUID 直接打开记录详情的查找表单；只接受规范 UUID，不猜测其他编号。

import { createCell } from "@auction/web-shared/reactive/cell";
import { useRouter } from "@auction/web-shared/router";
import { rustTrim } from "@auction/web-shared/text";
import { validUuid } from "@auction/web-shared/ui/validation";
import type { JSX } from "@solidjs/web";
import { Show } from "solid-js";

import { useFocusField } from "./validation";

/** 输入框与错误提示的 id 取自 `id`；提交合法标识后进入 `base/<uuid>`。 */
export function IdLookupForm(props: {
  readonly id: string;
  readonly label: string;
  readonly invalidMessage: string;
  readonly submitLabel: string;
  readonly base: string;
}): JSX.Element {
  const lookup = createCell("");
  const lookupInvalid = createCell(false);
  const focusField = useFocusField();
  const router = useRouter();
  const openLookup = (event: SubmitEvent): void => {
    event.preventDefault();
    const target = rustTrim(lookup());
    if (!validUuid(target)) {
      lookupInvalid.set(true);
      focusField(`${props.id}-id`);
      return;
    }
    lookupInvalid.set(false);
    router.push(`${props.base}/${target}`);
  };

  return (
    <form class="ui-toolbar" onSubmit={openLookup}>
      <div class="ui-field admin-lookup-field">
        <label class="ui-field__label" for={`${props.id}-id`}>
          {props.label}
        </label>
        <input
          class="ui-input admin-lookup-input"
          id={`${props.id}-id`}
          type="text"
          value={lookup()}
          aria-invalid={lookupInvalid() ? "true" : "false"}
          aria-describedby={lookupInvalid() ? `${props.id}-error` : undefined}
          onInput={(event) => {
            lookup.set(event.currentTarget.value);
            lookupInvalid.set(false);
          }}
        />
        <Show when={lookupInvalid()}>
          <p id={`${props.id}-error`} class="ui-field__error" role="alert">
            {props.invalidMessage}
          </p>
        </Show>
      </div>
      <button class="ui-button" type="submit">
        {props.submitLabel}
      </button>
    </form>
  );
}
