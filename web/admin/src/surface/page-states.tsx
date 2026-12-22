// 列表分区的读取三态：加载中、读取失败（带重试）与内容。页头、筛选与分页留在各页面。

import { AsyncState } from "@auction/web-shared/ui/components/async-state";
import { t } from "@auction/web-shared/ui/i18n";
import type { JSX } from "@solidjs/web";
import { type Accessor, Match, Switch, untrack } from "solid-js";

/** 错误优先于内容；两者都为空时呈现加载态。 */
export function PageStates<T>(props: {
  readonly loading: string;
  readonly error: { readonly code: string } | null;
  readonly message: (code: string) => string;
  readonly onRetry: () => void;
  readonly ready: T | null;
  readonly children: (ready: Accessor<T>) => JSX.Element;
}): JSX.Element {
  const render = untrack(() => props.children);
  return (
    <Switch fallback={<AsyncState kind="loading" title={props.loading} />}>
      <Match when={props.error}>
        {(error) => (
          <AsyncState
            kind="error"
            title={props.message(error().code)}
            retry={{ label: t("common-retry"), onRetry: () => props.onRetry() }}
          />
        )}
      </Match>
      <Match when={props.ready}>{(ready) => render(ready)}</Match>
    </Switch>
  );
}
