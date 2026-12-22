// 详情页读取失败的统一呈现：记录不存在用 not-found（带返回列表、无重试），其余失败用 error（带重试）。

import { AsyncState } from "@auction/web-shared/ui/components/async-state";
import { t } from "@auction/web-shared/ui/i18n";
import type { JSX } from "@solidjs/web";
import { Show } from "solid-js";

/** 读取失败的错误码、已本地化的标题与返回入口。 */
export interface RecordLoadFailureProps {
  readonly code: string;
  readonly message: string;
  readonly back: { readonly label: string; readonly href: string };
  readonly onRetry: () => void;
}

/** 服务端用 `not_found` 或 `*_not_found` 表示记录已不存在；重试无意义，改给返回列表。 */
export function isNotFoundCode(code: string): boolean {
  return code === "not_found" || code.endsWith("_not_found");
}

/** 渲染详情读取失败：不存在 -> not-found 加返回；其余 -> error 加重试。 */
export function RecordLoadFailure(props: RecordLoadFailureProps): JSX.Element {
  return (
    <Show
      when={isNotFoundCode(props.code)}
      fallback={
        <AsyncState
          kind="error"
          title={props.message}
          retry={{ label: t("common-retry"), onRetry: () => props.onRetry() }}
        />
      }
    >
      <AsyncState kind="not-found" title={t("admin-record-not-found")} action={props.back} />
    </Show>
  );
}
