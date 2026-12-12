// 用户状态到徽标语气的映射：样式只认语气，不出现业务状态名。

import type { BadgeTone } from "@auction/web-shared/ui/components/badge";

/** 用户状态的徽标语气：正常为绿，已列入黑名单为红；未知状态保持中性，不冒充正常。 */
export function userStatusTone(status: string): BadgeTone {
  switch (status) {
    case "active":
      return "ok";
    case "blacklisted":
      return "danger";
    default:
      return "neutral";
  }
}
