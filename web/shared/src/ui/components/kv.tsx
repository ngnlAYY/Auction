// 键值列表的一行；外层 `<dl class="ui-kv …">` 仍由调用方书写。

import type { JSX } from "@solidjs/web";

/** 一行的术语、取值与两处追加类名。 */
export interface KvRowProps {
  readonly term: JSX.Element;
  /** 追加在 `ui-kv__row` 之后。 */
  readonly class?: string | undefined;
  /** 追加在 `ui-kv__value` 之后。 */
  readonly valueClass?: string | undefined;
  readonly children: JSX.Element;
}

/** `ui-kv` 列表的一行；类名按字符串拼接，属性值与手写标记逐字一致。 */
export function KvRow(props: KvRowProps): JSX.Element {
  return (
    <div class={props.class === undefined ? "ui-kv__row" : `ui-kv__row ${props.class}`}>
      <dt class="ui-kv__term">{props.term}</dt>
      <dd
        class={
          props.valueClass === undefined ? "ui-kv__value" : `ui-kv__value ${props.valueClass}`
        }
      >
        {props.children}
      </dd>
    </div>
  );
}
