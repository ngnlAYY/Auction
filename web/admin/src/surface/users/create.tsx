// Admin 用户创建对话框、一次性登录 Key 展示与创建命令交付。

import type { Cell } from "@auction/web-shared/reactive/cell";
import { createCell } from "@auction/web-shared/reactive/cell";
import { Dialog, DialogActions } from "@auction/web-shared/ui/components/dialog";
import { t } from "@auction/web-shared/ui/i18n";
import type { JSX } from "@solidjs/web";
import { onCleanup, Show, useContext } from "solid-js";

import { createAdminUser, prepareAdminUserCreateOnce } from "../../api/users";
import { KeyVisibilityContext } from "../auth/key-visibility";
import type { KeyVisibility } from "../auth/session";
import { useAdminSessionHost } from "../auth/shell";
import {
  type CommandDelivery,
  type PendingCommandGate,
  requirePendingCommands,
  setIfAlive,
  trySetIfAlive,
} from "../pending";
import { type AdminActionFeedback, adminActionFeedbackMessage } from "../presentation";
import { useFocusField } from "../validation";
import {
  forumAccountIssue,
  manualKeyIssue,
  UserFieldError,
  type UserFieldIssue,
  usernameIssue,
} from "./fields";
import { adminUserGeneratedKeyDelivery } from "./key-dialog";

export {
  type AdminUserGeneratedKey,
  AdminUserGeneratedKeyDialog,
  adminUserGeneratedKeyDelivery,
} from "./key-dialog";

interface UserFieldErrors {
  readonly username: UserFieldIssue | null;
  readonly forumAccount: UserFieldIssue | null;
  readonly manualKey: UserFieldIssue | null;
}

const EMPTY_USER_FIELD_ERRORS: UserFieldErrors = {
  username: null,
  forumAccount: null,
  manualKey: null,
};

/** 表单顺序上的第一个错误字段；用于提交失败后把焦点移过去。 */
function firstInvalidId(errors: UserFieldErrors): string | null {
  if (errors.username !== null) {
    return "create-username";
  }
  if (errors.forumAccount !== null) {
    return "create-forum-account-id";
  }
  if (errors.manualKey !== null) {
    return "create-key";
  }
  return null;
}

function finishCreate(
  username: string,
  generatedKey: string | null,
  sourceAlive: boolean,
  open: Cell<boolean>,
  notice: Cell<string | null>,
  keyVisibility: () => KeyVisibility,
): CommandDelivery {
  const visibility = sourceAlive && generatedKey !== null ? keyVisibility() : null;
  // open/notice 由用户页持有；来源页卸载后 sourceAlive 为 false，回执留给会话接管。
  if (sourceAlive) {
    setIfAlive(open, false, () => true);
  }
  return adminUserGeneratedKeyDelivery(
    generatedKey,
    sourceAlive && trySetIfAlive(notice, username, () => true),
    visibility,
  );
}

/** 创建用户对话框；手动 Key 只保留在本次命令工厂的内存中。 */
export interface AdminUserCreateFormProps {
  readonly gate: PendingCommandGate;
  readonly open: Cell<boolean>;
  readonly notice: Cell<string | null>;
}

export function AdminUserCreateForm(props: AdminUserCreateFormProps): JSX.Element {
  const username = createCell("");
  const forumAccountId = createCell("");
  const keyMode = createCell("generated");
  const manualKey = createCell("");
  const pending = requirePendingCommands();
  const host = useAdminSessionHost();
  const keyVisibility = useContext(KeyVisibilityContext);
  const focusField = useFocusField();
  const feedback = createCell<AdminActionFeedback | null>(null);
  const fieldErrors = createCell<UserFieldErrors>(EMPTY_USER_FIELD_ERRORS);
  let alive = true;
  onCleanup(() => {
    alive = false;
  });
  const feedbackAlive = () => alive;
  const feedbackError = () => {
    const current = feedback();
    return current !== null && current.kind === "error" ? current : null;
  };

  // 外壳（遮罩/标题栏/关闭守卫）由共享 Dialog 接管。
  return (
    <Dialog
      title={t("admin-users-create-title")}
      closeLabel={t("admin-users-create-close")}
      busy={pending.isBusy("create-user")}
      onClose={() => props.open.set(false)}
    >
      <form
        id="admin-users-create-form"
        class="admin-users-create"
        method="post"
        action="/api/v1/admin/users"
        aria-label={t("admin-users-create-title")}
        novalidate
        onSubmit={(event) => {
          event.preventDefault();
          if (pending.contains("create-user") || props.gate.blocked()) {
            return;
          }
          const submittedUsername = username();
          const submittedForumAccountId = forumAccountId();
          const submittedKeyMode = keyMode();
          const submittedManualKey = manualKey();
          const errors: UserFieldErrors = {
            username: usernameIssue(submittedUsername),
            forumAccount: forumAccountIssue(submittedForumAccountId, false),
            manualKey: submittedKeyMode === "manual" ? manualKeyIssue(submittedManualKey) : null,
          };
          fieldErrors.set(errors);
          const invalidId = firstInvalidId(errors);
          if (invalidId !== null) {
            focusField(invalidId);
            return;
          }
          feedback.set(null);
          // 手动 Key 仅留在当前会话的工厂内存；重试复制原值，不从已清空的输入框重建。
          const manual = submittedKeyMode === "manual" ? submittedManualKey : null;
          const prepare = prepareAdminUserCreateOnce(
            submittedUsername,
            submittedForumAccountId === "" ? null : submittedForumAccountId,
            manual !== null ? "manual" : "generated",
            manual,
          );
          const submitted = pending.submitWithReceipt(
            "create-user",
            `${t("admin-users-create-open")} · ${submittedUsername}`,
            (commandId, signal) => createAdminUser(host, commandId, prepare, signal),
            (result, sourceAlive) =>
              finishCreate(
                result.user.username,
                result.generated_key,
                sourceAlive,
                props.open,
                props.notice,
                keyVisibility,
              ),
            (code) => {
              if (code === "user_conflict" && alive) {
                fieldErrors.update((current) => ({
                  ...current,
                  username: "username_conflict",
                }));
              }
              setIfAlive(feedback, { kind: "error", code }, feedbackAlive);
            },
          );
          if (submitted) {
            manualKey.set("");
          }
        }}
      >
        <div class="ui-field">
          <label class="ui-field__label" for="create-username">
            {t("admin-users-username")}
            <span class="ui-field__required" aria-hidden="true">
              {"*"}
            </span>
          </label>
          <input
            id="create-username"
            class="ui-input"
            autofocus={true}
            name="username"
            autocomplete="off"
            autocapitalize="none"
            spellcheck="false"
            disabled={pending.contains("create-user")}
            type="text"
            required
            aria-invalid={fieldErrors().username !== null ? "true" : "false"}
            aria-describedby={fieldErrors().username !== null ? "create-username-error" : undefined}
            value={username()}
            onInput={(event) => {
              if (pending.contains("create-user")) {
                return;
              }
              const value = event.currentTarget.value;
              if (fieldErrors.peek().username !== null) {
                fieldErrors.update((current) => ({ ...current, username: usernameIssue(value) }));
              }
              username.set(value);
            }}
          />
          <UserFieldError id="create-username-error" issue={fieldErrors().username} />
        </div>
        <div class="ui-field">
          <label class="ui-field__label" for="create-forum-account-id">
            {t("admin-users-forum-account-id")}
          </label>
          <input
            id="create-forum-account-id"
            class="ui-input"
            name="forum_account_id"
            autocomplete="off"
            disabled={pending.contains("create-user")}
            type="text"
            inputmode="numeric"
            aria-describedby={
              fieldErrors().forumAccount !== null
                ? "forum-account-id-help create-forum-account-id-error"
                : "forum-account-id-help"
            }
            aria-invalid={fieldErrors().forumAccount !== null ? "true" : "false"}
            value={forumAccountId()}
            onInput={(event) => {
              if (pending.contains("create-user")) {
                return;
              }
              const value = event.currentTarget.value;
              if (fieldErrors.peek().forumAccount !== null) {
                fieldErrors.update((current) => ({
                  ...current,
                  forumAccount: forumAccountIssue(value, false),
                }));
              }
              forumAccountId.set(value);
            }}
          />
          <p id="forum-account-id-help" class="ui-field__hint">
            {t("admin-users-forum-account-id-help")}
          </p>
          <UserFieldError id="create-forum-account-id-error" issue={fieldErrors().forumAccount} />
        </div>
        <div class="ui-field">
          <label class="ui-field__label" for="create-key-mode">
            {t("admin-users-key-mode")}
          </label>
          <select
            id="create-key-mode"
            class="ui-input ui-input--select"
            name="key_mode"
            autocomplete="off"
            disabled={pending.contains("create-user")}
            value={keyMode()}
            onChange={(event) => {
              if (pending.contains("create-user")) {
                return;
              }
              keyMode.set(event.currentTarget.value);
              manualKey.set("");
              fieldErrors.update((current) => ({ ...current, manualKey: null }));
            }}
          >
            <option value="generated">{t("admin-users-key-generated")}</option>
            <option value="manual">{t("admin-users-key-manual")}</option>
          </select>
        </div>
        <Show when={keyMode() === "manual"}>
          <div class="ui-field">
            <label class="ui-field__label" for="create-key">
              {t("admin-users-manual-key")}
              <span class="ui-field__required" aria-hidden="true">
                {"*"}
              </span>
            </label>
            <input
              id="create-key"
              class="ui-input"
              name="login_key"
              disabled={pending.contains("create-user")}
              type="password"
              autocomplete="new-password"
              required
              aria-invalid={fieldErrors().manualKey !== null ? "true" : "false"}
              aria-describedby={
                fieldErrors().manualKey === "manual_key"
                  ? "create-key-error"
                  : fieldErrors().manualKey !== null
                    ? "create-key-help create-key-error"
                    : "create-key-help"
              }
              value={manualKey()}
              onInput={(event) => {
                if (pending.contains("create-user")) {
                  return;
                }
                const value = event.currentTarget.value;
                if (fieldErrors.peek().manualKey !== null) {
                  fieldErrors.update((current) => ({
                    ...current,
                    manualKey: manualKeyIssue(value),
                  }));
                }
                manualKey.set(value);
              }}
            />
            <Show when={fieldErrors().manualKey !== "manual_key"}>
              <p id="create-key-help" class="ui-field__hint">
                {t("admin-users-field-manual-key-short")}
              </p>
            </Show>
            <UserFieldError id="create-key-error" issue={fieldErrors().manualKey} />
          </div>
        </Show>
      </form>
      <Show when={feedbackError()}>
        {(current) => (
          <p class="ui-field-message ui-field-message--error" role="alert">
            {adminActionFeedbackMessage(current(), "")}
          </p>
        )}
      </Show>
      <DialogActions>
        <button
          type="button"
          class="ui-button"
          disabled={pending.isBusy("create-user")}
          onClick={() => props.open.set(false)}
        >
          {t("admin-users-create-close")}
        </button>
        <button
          type="submit"
          form="admin-users-create-form"
          class="ui-button ui-button--primary"
          disabled={pending.contains("create-user") || props.gate.blocked()}
        >
          {t("admin-users-create-submit")}
        </button>
      </DialogActions>
    </Dialog>
  );
}
