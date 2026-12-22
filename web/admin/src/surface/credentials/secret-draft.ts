// 凭据导入的敏感输入随表单作用域释放。

import { createCell } from "@auction/web-shared/reactive/cell";
import { createAliveFlag } from "@auction/web-shared/reactive/tasks";
import { getOwner, onCleanup } from "solid-js";

/** 管理两种导入来源的敏感字段，离开表单作用域时释放草稿。 */
export function createCredentialSecretDraft() {
  const secret = createCell("");
  const username = createCell("");
  const password = createCell("");
  const clear = () => {
    secret.set("");
    username.set("");
    password.set("");
  };
  // 没有响应式宿主时 onCleanup 不生效，草稿将随调用方生命周期存活；本函数应在表单作用域内创建。
  const isAlive = createAliveFlag();
  if (getOwner() !== null) {
    // 离页后宿主可能仍持有回执回调，只有冻结命令继续持有已提交的秘密。
    onCleanup(clear);
  }
  return { secret, username, password, clear, isAlive };
}
