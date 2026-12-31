// 凭据表单字段在提交、编辑和离焦时共享的校验与反馈。

import type { Cell } from "@auction/web-shared/reactive/cell";
import { createCell } from "@auction/web-shared/reactive/cell";
import { unreachable } from "@auction/web-shared/result";
import { rustTrim, utf8ByteLength } from "@auction/web-shared/text";
import { t } from "@auction/web-shared/ui/i18n";
import type { JSX } from "@solidjs/web";
import { Show } from "solid-js";

import { validSafeText } from "../../api/validation";
import type { FieldAnnouncer } from "../field-announcement";

/** 凭据表单的文本字段。 */
export type CredentialField = "label" | "player_name" | "secret" | "username" | "password";

/** 全部字段；顺序就是表单序，决定首个错误焦点。 */
export const CREDENTIAL_FIELD_ALL: readonly CredentialField[] = [
  "label",
  "player_name",
  "secret",
  "username",
  "password",
];

/** 字段对应控件的 DOM id。 */
export function credentialFieldId(field: CredentialField): string {
  switch (field) {
    case "label":
      return "import-label";
    case "player_name":
      return "import-player-name";
    case "secret":
      return "import-secret";
    case "username":
      return "import-username";
    case "password":
      return "current-password";
    default:
      return unreachable(field);
  }
}

/** 字段值的本地校验分类；`null` 表示当前值可提交。 */
export function credentialFieldIssue(
  field: CredentialField,
  value: string,
): CredentialFieldIssue | null {
  // 标签与凭据内容只含空白时优先按“必填”处理。
  if ((field === "label" || field === "secret") && rustTrim(value).length === 0) {
    return "required";
  }
  switch (field) {
    case "label":
      return validSafeText(value, 256) ? null : "label_invalid";
    case "player_name":
      // 预期完整玩家名称可以为空；非空时仍须满足原文长度与字符边界。
      return value === "" || validSafeText(value, 256) ? null : "player_name_invalid";
    case "secret":
      return null;
    case "username":
    case "password":
      if (value === "") {
        return "required";
      }
      if (field === "username") {
        return validSafeText(value, 256) ? null : "username_invalid";
      }
      return utf8ByteLength(value) > 4096 || hasAsciiControl(value) ? "password_invalid" : null;
    default:
      return unreachable(field);
  }
}

/** 按字段记录的错误；缺项与 `null` 都表示无错误。 */
export type CredentialFieldErrors = Partial<
  Readonly<Record<CredentialField, CredentialFieldIssue | null>>
>;

/** 表单序上第一个错误字段的控件 id 及其文案类型。 */
export function credentialFieldErrorsFirstInvalid(
  errors: CredentialFieldErrors,
): readonly [string, CredentialFieldIssue] | null {
  for (const field of CREDENTIAL_FIELD_ALL) {
    const issue = errors[field] ?? null;
    if (issue !== null) {
      return [credentialFieldId(field), issue];
    }
  }
  return null;
}

/** 只有服务端明确归属字段的错误才移动焦点。 */
export function credentialFieldErrorsFromServer(
  code: string,
  cookieSource: boolean,
): CredentialFieldErrors {
  switch (code) {
    case "invalid_credential_label":
      return { label: "label_invalid" };
    case "invalid_credential_player_name":
      return { player_name: "player_name_invalid" };
    case "invalid_credential_secret":
      return cookieSource ? { secret: "secret_invalid" } : {};
    default:
      return {};
  }
}

/** 凭据表单的字段错误反馈句柄；状态随创建它的组件存活。 */
export interface CredentialFieldFeedback {
  error(field: CredentialField): CredentialFieldIssue | null;
  show(errors: CredentialFieldErrors): void;
  edited(field: CredentialField, value: string): void;
  blurred(field: CredentialField, value: string): void;
  reset(fields: readonly CredentialField[]): void;
}

/** 为一次凭据表单创建字段错误状态；离焦提示共用页面提供的播报器。 */
export function useCredentialFields(announcer: FieldAnnouncer): CredentialFieldFeedback {
  const touched = new Set<CredentialField>();
  const announced = new Map<CredentialField, CredentialFieldIssue | null>();
  const errors: Cell<CredentialFieldErrors> = createCell({});
  return {
    error: (field) => errors()[field] ?? null,
    show: (next) => {
      errors.set(next);
      // 提交失败已就地展示并聚焦播报；记录后离焦不重复播报同一条。
      for (const field of CREDENTIAL_FIELD_ALL) {
        const issue = next[field] ?? null;
        if (issue !== null) {
          announced.set(field, issue);
        } else {
          announced.delete(field);
        }
      }
    },
    edited: (field, value) => {
      touched.add(field);
      const previous = errors.peek()[field] ?? null;
      if (previous !== null) {
        const issue = credentialFieldIssue(field, value);
        if (issue !== previous) {
          errors.update((current) => ({ ...current, [field]: issue }));
          // 错误消除后同一条再次出现属于新错误，离焦时需要重新播报。
          if (issue === null) {
            announced.delete(field);
          }
          announcer.clearField(credentialFieldId(field));
        }
      }
    },
    blurred: (field, value) => {
      if (!touched.has(field)) {
        return;
      }
      // 离焦时提示；仍有效的服务端错误保留至输入发生变化。
      // 值一旦改动 edited 就会重算已展示的错误，本地无错时仍留着的只能是服务端拒绝。
      const issue = credentialFieldIssue(field, value) ?? errors.peek()[field] ?? null;
      if ((errors.peek()[field] ?? null) !== issue) {
        errors.update((current) => ({ ...current, [field]: issue }));
      }
      // 错误表只说明当前展示；播报记录单独跟踪，换成新消息时仍会播报。
      if (announced.get(field) !== issue) {
        announced.set(field, issue);
        if (issue !== null) {
          announcer.announceOnBlur(credentialFieldId(field), credentialFieldIssueMessage(issue));
        }
      }
    },
    reset: (fields) => {
      errors.update((current) => {
        let next = current;
        for (const field of fields) {
          touched.delete(field);
          announced.delete(field);
          next = { ...next, [field]: null };
        }
        return next;
      });
    },
  };
}

/** 字段错误的分类；渲染时翻译，保证切换语言后已展示的错误同步更新。 */
export type CredentialFieldIssue =
  | "required"
  /** 标签不符合长度或字符边界。 */
  | "label_invalid"
  /** 预期完整玩家名称不符合原文边界。 */
  | "player_name_invalid"
  | "secret_invalid"
  /** 论坛账号名称超出长度或字符边界。 */
  | "username_invalid"
  | "password_invalid";

const CREDENTIAL_FIELD_ISSUE_MESSAGES: Record<CredentialFieldIssue, () => string> = {
  required: () => t("admin-field-required"),
  label_invalid: () => t("admin-credentials-field-label-invalid"),
  player_name_invalid: () => t("admin-credentials-field-player-name-invalid"),
  secret_invalid: () => t("admin-credentials-field-secret-invalid"),
  username_invalid: () => t("admin-credentials-field-username-invalid"),
  password_invalid: () => t("admin-credentials-field-password-invalid"),
};

export function credentialFieldIssueMessage(issue: CredentialFieldIssue): string {
  return CREDENTIAL_FIELD_ISSUE_MESSAGES[issue]();
}

export interface CredentialFieldErrorProps {
  readonly id: string;
  readonly issue?: CredentialFieldIssue | null;
}

/** 有错误时渲染一行 `ui-field__error`；无错误时不输出节点。 */
export function CredentialFieldError(props: CredentialFieldErrorProps): JSX.Element {
  return (
    <Show when={props.issue ?? null}>
      {(issue) => (
        <p class="ui-field__error" id={props.id}>
          {credentialFieldIssueMessage(issue())}
        </p>
      )}
    </Show>
  );
}

/** Rust `u8::is_ascii_control`：0x00–0x1F 与 0x7F；不包含 C1 控制符。 */
function hasAsciiControl(value: string): boolean {
  for (let index = 0; index < value.length; index += 1) {
    const code = value.charCodeAt(index);
    if (code <= 0x1f || code === 0x7f) {
      return true;
    }
  }
  return false;
}
