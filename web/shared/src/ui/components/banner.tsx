// 页面级横幅：全宽、无圆角，用于过期构建、会话被顶下线、退出复核与分块加载失败。

import type { JSX } from "@solidjs/web";
import { Show } from "solid-js";

import { OverlayCloseButton } from "./dialog";

/** 横幅语气；与 `ui-banner--info|success|warning|danger` 一一对应。 */
export type BannerTone = "info" | "success" | "warning" | "danger";

/** 横幅的语气、正文、可选操作与关闭入口（`onDismiss` 与 `dismissLabel` 须同时提供才显示关闭键）。 */
export interface BannerProps {
  readonly tone: BannerTone;
  readonly children: JSX.Element;
  readonly actions?: JSX.Element;
  readonly onDismiss?: (() => void) | undefined;
  readonly dismissLabel?: string | undefined;
}

/** 只有危险横幅是 alert；其余是 status，不打断正在进行的操作。 */
export function bannerRole(tone: BannerTone): "alert" | "status" {
  return tone === "danger" ? "alert" : "status";
}

/** 渲染页面级横幅；关闭键使用小号 `ui-overlay-close`，触控断点放大到 `--size-target`。 */
export function Banner(props: BannerProps): JSX.Element {
  const dismiss = (): (() => void) | null => {
    const onDismiss = props.onDismiss;
    return props.dismissLabel === undefined || onDismiss === undefined ? null : onDismiss;
  };
  return (
    <div class={["ui-banner", `ui-banner--${props.tone}`]} role={bannerRole(props.tone)}>
      <p class="ui-banner__message">{props.children}</p>
      <Show when={props.actions}>
        {(actions) => <div class="ui-banner__actions">{actions()}</div>}
      </Show>
      <Show when={dismiss()}>
        {(onDismiss) => (
          <OverlayCloseButton
            label={props.dismissLabel ?? ""}
            small={true}
            extraClass="ui-banner__dismiss"
            onClose={() => onDismiss()()}
          />
        )}
      </Show>
    </div>
  );
}
