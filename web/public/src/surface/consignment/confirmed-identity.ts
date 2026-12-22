// 页面子树的挂载身份：会话暂时读取失败时沿用最近一次确认，明确匿名、退出或换号才改变。

import { createValueMemo } from "@auction/web-shared/reactive/memo";

import type { PublicSessionResource } from "../index";

/**
 * 返回已确认的用户 ID；确认匿名为 null，尚无可沿用的确认为 undefined。
 * 只决定子树是否保持挂载，不授权发包：写入与私有读取仍须按当前会话快照和主修订另行核对。
 * 不变量 1：子树里的冻结命令只在内存中，会话读回失败不能让它随卸载丢失。
 */
export function createConfirmedIdentity(
  session: () => ReturnType<PublicSessionResource>,
  commandOwner: () => string | null,
): () => string | null | undefined {
  let confirmed: string | null | undefined;
  return createValueMemo(() => {
    const snapshot = session();
    const owner = commandOwner();
    if (snapshot?.ok === true) {
      const value = snapshot.value;
      if (value?.authenticated !== true) confirmed = null;
      else confirmed = owner === value.user_id ? value.user_id : undefined;
    } else if (confirmed !== owner) {
      // 命令宿主已换号或退出，旧身份的确认随之失效。
      confirmed = undefined;
    }
    return confirmed;
  });
}
