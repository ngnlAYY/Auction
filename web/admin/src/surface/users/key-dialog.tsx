// 一次性登录 Key 的脱敏封装、命令回执构造与展示弹窗；不依赖用户管理表单或 API 模块。

import { createCell } from "@auction/web-shared/reactive/cell";
import { Dialog, DialogActions } from "@auction/web-shared/ui/components/dialog";
import { t } from "@auction/web-shared/ui/i18n";
import type { JSX } from "@solidjs/web";
import { Show } from "solid-js";

import type { KeyVisibility } from "../auth/session";
import { type CommandDelivery, commandDeliveryReported } from "../pending";

/** 脱敏占位；与 Rust `Debug` 的 `[REDACTED]` 保持一致。 */
const ADMIN_USER_GENERATED_KEY_REDACTED = "[REDACTED]";

/** 一次性展示的登录 Key；默认序列化与字符串化都只给出脱敏占位。
 * 明文只能由一次性弹窗经 `reveal()` 显式读取，禁止记录、打印或持久化整个对象。 */
export interface AdminUserGeneratedKey {
  /** 来源页只有在交付时的展示版本仍有效时才可自动展开。 */
  readonly autoOpenRevision: number | null;
  /** 显式读取明文；只允许一次性展示弹窗调用。 */
  reveal(): string;
  /** 会话回执复制必须保留封装；不能用 `structuredClone` 退化成普通对象。 */
  copy(): AdminUserGeneratedKey;
  /** 嵌套进其他对象做 JSON 序列化时同样脱敏。 */
  toJSON(): "[REDACTED]";
  toString(): string;
}

/** 把明文收进闭包，实例本身没有可枚举或可检查的明文字段。 */
function adminUserGeneratedKey(
  plaintext: string,
  autoOpenRevision: number | null,
): AdminUserGeneratedKey {
  const generated: AdminUserGeneratedKey = {
    autoOpenRevision,
    reveal: () => plaintext,
    copy: () => adminUserGeneratedKey(plaintext, autoOpenRevision),
    toJSON: () => ADMIN_USER_GENERATED_KEY_REDACTED,
    toString: () => ADMIN_USER_GENERATED_KEY_REDACTED,
  };
  // 方法不枚举，控制台展开对象时也看不到明文或内部方法。
  for (const name of ["autoOpenRevision", "reveal", "copy", "toJSON", "toString"] as const) {
    Object.defineProperty(generated, name, { enumerable: false });
  }
  return Object.freeze(generated);
}

/** 生成的 Key 保存到会话回执中，直到操作员确认交付。 */
export function adminUserGeneratedKeyDelivery(
  key: string | null,
  reported: boolean,
  visibility: KeyVisibility | null = null,
): CommandDelivery {
  if (key !== null) {
    const revision = visibility !== null && !visibility.hidden ? visibility.revision : null;
    return {
      kind: "receipt",
      receipt: { kind: "generated-key", key: adminUserGeneratedKey(key, revision) },
    };
  }
  return commandDeliveryReported(reported, () => null);
}

/** 一次性密钥展示弹窗；外壳由共享 Dialog 接管，首选焦点落在复制动作以防误按回车销毁明文。 */
export function AdminUserGeneratedKeyDialog(props: {
  readonly generated: AdminUserGeneratedKey;
  readonly onClose: () => void;
}): JSX.Element {
  const copyState = createCell<"copied" | "failed" | null>(null);
  const copyKey = async () => {
    if (typeof navigator === "undefined" || navigator.clipboard === undefined) {
      copyState.set("failed");
      return;
    }
    try {
      await navigator.clipboard.writeText(props.generated.reveal());
      copyState.set("copied");
    } catch {
      copyState.set("failed");
    }
  };
  return (
    <Dialog
      title={t("admin-users-generated-key-title")}
      closeLabel={t("admin-users-generated-key-dismiss")}
      onClose={() => props.onClose()}
    >
      <div class="admin-users-secret">
        <p>{t("admin-users-generated-key-warning")}</p>
        <code>{props.generated.reveal()}</code>
        <Show when={copyState() === "failed"}>
          <p class="ui-field-message ui-field-message--error" role="alert">
            {t("admin-users-generated-key-copy-failed")}
          </p>
        </Show>
        <DialogActions>
          <button
            type="button"
            class="ui-button ui-button--primary"
            autofocus={true}
            onClick={() => void copyKey()}
          >
            {copyState() === "copied"
              ? t("admin-users-generated-key-copied")
              : t("admin-users-generated-key-copy")}
          </button>
          <button type="button" class="ui-button" onClick={() => props.onClose()}>
            {t("admin-users-generated-key-dismiss")}
          </button>
        </DialogActions>
      </div>
    </Dialog>
  );
}
