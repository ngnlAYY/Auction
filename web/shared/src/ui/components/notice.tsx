// 区块内的语气提示：左侧语气线、语气边与淡底；role 随语气自动决定。

import type { JSX } from "@solidjs/web";
import { Show } from "solid-js";

/** 提示语气；与 `ui-notice--info|success|warning|danger` 一一对应。 */
export type NoticeTone = "info" | "success" | "warning" | "danger";

/** 提示的语气、可选标题、正文与操作区。 */
export interface NoticeProps {
  readonly tone: NoticeTone;
  readonly title?: string | undefined;
  readonly children: JSX.Element;
  readonly actions?: JSX.Element;
}

/** 危险与警告需要立即播报（alert），信息与成功只在空闲时播报（status）。 */
export function noticeRole(tone: NoticeTone): "alert" | "status" {
  return tone === "danger" || tone === "warning" ? "alert" : "status";
}

/** 渲染区块内提示；正文用正文色，语气色只出现在线、边与淡底上。 */
export function Notice(props: NoticeProps): JSX.Element {
  return (
    <div class={["ui-notice", `ui-notice--${props.tone}`]} role={noticeRole(props.tone)}>
      <Show when={props.title}>
        {(title) => <strong class="ui-notice__title">{title()}</strong>}
      </Show>
      {props.children}
      <Show when={props.actions}>
        {(actions) => <div class="ui-notice__actions">{actions()}</div>}
      </Show>
    </div>
  );
}
