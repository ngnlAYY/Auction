// Public 顶栏的实时连接徽章文案与样式投影。

import { unreachable } from "@auction/web-shared/result";
import { t } from "@auction/web-shared/ui/i18n";

import type { PublicConnectionState } from "./board/realtime";

export function publicConnectionMessage(state: PublicConnectionState): string {
  switch (state) {
    case "connecting":
      return t("realtime-connection-connecting");
    case "degraded":
      return t("realtime-connection-degraded");
    case "live":
      return t("realtime-connection-live");
    case "manual":
      return t("realtime-connection-manual");
    case "preview":
      return t("realtime-connection-preview");
    case "idle":
      return t("realtime-connection-idle");
    case "unavailable":
      return t("realtime-connection-unavailable");
    default:
      return unreachable(state);
  }
}

/** 徽章的稳定状态名；同时作为 `data-state` 供样式与诊断使用。 */
export function publicConnectionStateName(state: PublicConnectionState): string {
  switch (state) {
    case "connecting":
    case "degraded":
    case "live":
    case "manual":
    case "preview":
    case "idle":
    case "unavailable":
      return state;
    default:
      return unreachable(state);
  }
}

/** 连接状态点的修饰 class（console-status 的语气）；中性状态用 idle 灰点。 */
export function publicConnectionClass(state: PublicConnectionState): string {
  switch (state) {
    case "live":
      return "console-status--ok";
    case "degraded":
      return "console-status--warn";
    case "unavailable":
      return "console-status--danger";
    case "connecting":
    case "manual":
    case "preview":
    case "idle":
      return "console-status--idle";
    default:
      return unreachable(state);
  }
}
