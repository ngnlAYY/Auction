// 站点文档（规则、关于）草稿编辑、校验和发布 workspace。

import { sleep } from "@auction/web-shared/platform/timer";
import { createCell } from "@auction/web-shared/reactive/cell";
import { structuralEquals } from "@auction/web-shared/reactive/equality";
import { createValueMemo } from "@auction/web-shared/reactive/memo";
import { createTaskScope, type TaskHandle } from "@auction/web-shared/reactive/tasks";
import { err, ok, unreachable } from "@auction/web-shared/result";
import { rustTrim } from "@auction/web-shared/text";
import { ConfirmActions, Dialog } from "@auction/web-shared/ui/components/dialog";
import { Notice } from "@auction/web-shared/ui/components/notice";
import { Time } from "@auction/web-shared/ui/components/time";
import { SUPPORTED_LOCALES, t } from "@auction/web-shared/ui/i18n";
import type { JSX } from "@solidjs/web";
import { createEffect, For, Show, untrack } from "solid-js";

import { adminApiFailureClient, adminApiFailureIsConflict } from "../../api/failure";
import {
  type AdminDocumentKind,
  type AdminRules,
  type AdminRulesCandidate,
  adminDocumentKindPendingKey,
  prepareAdminRulesPublish,
  publishAdminRules,
  validateAdminRules,
} from "../../api/rules";
import { useAdminSessionHost } from "../auth/shell";
import { commandDeliveryReported, type PendingCommands, setIfAlive } from "../pending";
import { advanceCommandReload } from "../pending/sources";
import { DEFAULT_RULES_LOCALE, noticeText, toDraft } from "./draft";
import {
  type RuleNotice,
  type RulesDraft,
  type RulesTransition,
  rulesBaselineMatchesCandidate,
  rulesBaselineMatchesDocument,
} from "./model";
import { AdminRulesPreview } from "./preview";

/** 读到的权威文档、认证会话持有的该种文档草稿，以及命令宿主。 */
export interface AdminRulesWorkspaceProps {
  readonly kind: AdminDocumentKind;
  readonly document: AdminRules;
  readonly drafts: RulesDraft;
  readonly pending: PendingCommands;
}

/** 展示规则编辑器，并确保只有最近一次已校验草稿可以发布。 */
export function AdminRulesWorkspace(props: AdminRulesWorkspaceProps): JSX.Element {
  const host = useAdminSessionHost();
  const frozen = (): boolean =>
    props.drafts.busy() || props.pending.contains(adminDocumentKindPendingKey(props.kind));
  const transitionConfirmation = createCell<RulesTransition | null>(null);
  const currentDraft = createValueMemo(
    (): AdminRulesCandidate | null =>
      props.drafts.draft() ??
      (props.document.revision === 0 ? toDraft(props.document, props.drafts.target()) : null),
  );
  const conflict = createValueMemo((): boolean => {
    const base = props.drafts.baseline();
    return base === null || !rulesBaselineMatchesDocument(base, props.document);
  });
  const canPublish = createValueMemo((): boolean => {
    const candidate = currentDraft();
    return (
      !frozen() &&
      !conflict() &&
      props.drafts.dirty() &&
      structuralEquals(props.drafts.checkedCandidate(), candidate)
    );
  });
  // 预览渲染只对用户输入 onInput 防抖 120ms；首次挂载、切语种与校验/发布回写保持同步。
  let fromInput = false;
  let pendingPreview: TaskHandle | null = null;
  const previewTasks = createTaskScope();
  const previewDraft = createCell<AdminRulesCandidate | null>(untrack(currentDraft));
  createEffect(currentDraft, (next) => {
    pendingPreview?.cancel();
    pendingPreview = null;
    if (fromInput && next !== null) {
      fromInput = false;
      pendingPreview = previewTasks.spawn(async (context) => {
        if ((await sleep(120, context.signal)) && context.alive()) {
          previewDraft.set(next);
        }
      });
    } else {
      fromInput = false;
      previewDraft.set(next);
    }
  });

  const clearDraft = (): void => {
    props.drafts.draft.set(null);
    props.drafts.baseline.set(null);
    props.drafts.checkedCandidate.set(null);
    props.drafts.notice.set(null);
    transitionConfirmation.set(null);
  };

  // 修改目标或重载只在用户确认丢弃后执行；校验和已提交命令仍共用原门禁。
  const applyTransition = (transition: RulesTransition): void => {
    if (frozen()) {
      return;
    }
    switch (transition.kind) {
      case "select":
        if (transition.locale === props.drafts.target.peek()) {
          transitionConfirmation.set(null);
          return;
        }
        clearDraft();
        props.drafts.target.set(transition.locale);
        return;
      case "reload":
        clearDraft();
        advanceCommandReload(props.drafts.reloadGeneration);
        return;
      default:
        unreachable(transition);
    }
  };
  const requestTransition = (transition: RulesTransition): void => {
    if (frozen()) {
      return;
    }
    // 重新选择当前语言不能清空当前草稿。
    const sameTarget =
      transition.kind === "select" && transition.locale === props.drafts.target.peek();
    if (sameTarget) {
      applyTransition(transition);
      return;
    }
    const candidate = props.drafts.draft.peek();
    const base = props.drafts.baseline.peek();
    const hasEdits =
      candidate !== null && (base === null || !rulesBaselineMatchesCandidate(base, candidate));
    if (hasEdits) {
      transitionConfirmation.set(transition);
    } else {
      applyTransition(transition);
    }
  };

  const submitValidation = (event: SubmitEvent): void => {
    event.preventDefault();
    const candidate = currentDraft();
    if (
      candidate === null ||
      frozen() ||
      conflict() ||
      rustTrim(candidate.title).length === 0 ||
      !structuralEquals(props.drafts.draft.peek(), candidate)
    ) {
      return;
    }
    const requestedCandidate: AdminRulesCandidate = {
      locale: candidate.locale,
      title: candidate.title,
      markdown: candidate.markdown,
    };
    const { locale, title, markdown } = requestedCandidate;
    props.drafts.busy.set(true);
    props.drafts.notice.set(null);
    // 校验跟随 busy 所属的认证会话作用域：站内切页不取消，回执也只回写同一次编辑。
    props.pending.host.tasks.spawn(async (context) => {
      const result = await validateAdminRules(
        host,
        props.kind,
        locale,
        title,
        markdown,
        context.signal,
      ).catch(() => {
        // 校验接口用 Result 表达完成结果；Promise 拒绝是传输或程序边界异常，
        // 转成稳定错误码后仍按正常回执收尾，不能锁住 busy 或把异常原文交给全局钩子。
        return err(adminApiFailureClient("network_error"));
      });
      if (!context.alive()) {
        return;
      }
      // 校验只可回写发起时的语言与草稿，不能覆盖已切换的编辑目标。
      if (
        props.drafts.target.peek() !== locale ||
        !structuralEquals(props.drafts.draft.peek(), requestedCandidate)
      ) {
        props.drafts.busy.set(false);
        return;
      }
      if (result.ok) {
        props.drafts.checkedCandidate.set(result.value);
        props.drafts.draft.set(result.value);
        props.drafts.notice.set({ kind: "validated" });
      } else {
        // 未产生已校验候选：旧的校验回执不能再授权发布。
        props.drafts.checkedCandidate.set(null);
        props.drafts.notice.set(
          adminApiFailureIsConflict(result.error)
            ? { kind: "conflict" }
            : { kind: "action-error", code: result.error.code },
        );
      }
      props.drafts.busy.set(false);
    });
  };

  const publish = (): void => {
    const publishValue = currentDraft();
    if (
      publishValue === null ||
      frozen() ||
      conflict() ||
      props.drafts.target() !== publishValue.locale ||
      !structuralEquals(props.drafts.checkedCandidate.peek(), publishValue) ||
      !structuralEquals(props.drafts.draft.peek(), publishValue)
    ) {
      return;
    }
    const candidate: AdminRulesCandidate = {
      locale: publishValue.locale,
      title: publishValue.title,
      markdown: publishValue.markdown,
    };
    const revision = props.document.revision;
    // 正文在提交时冻结；同一次命令的每次原样重试都复用同一份输入。
    const prepare = prepareAdminRulesPublish(
      revision,
      candidate.locale,
      candidate.title,
      candidate.markdown,
    );
    props.drafts.notice.set(null);
    props.pending.submitWithReceipt(
      adminDocumentKindPendingKey(props.kind),
      t("admin-rules-publish"),
      async (commandId, signal) => {
        const result = await publishAdminRules(host, props.kind, commandId, prepare, signal);
        return result.ok ? ok(null) : result;
      },
      (_value, sourceAlive) => {
        const alive = (): boolean => props.pending.host.alive();
        // 旧编辑器卸载后的成功回执只触发重读，不能清掉新编辑器的草稿与基线。
        if (sourceAlive) {
          setIfAlive(props.drafts.draft, null, alive);
          setIfAlive(props.drafts.baseline, null, alive);
          setIfAlive(props.drafts.checkedCandidate, null, alive);
          setIfAlive(props.drafts.notice, { kind: "published" }, alive);
        }
        advanceCommandReload(props.drafts.reloadGeneration);
        return commandDeliveryReported(sourceAlive, () => null);
      },
      (code) => {
        const current = props.pending.source.peek();
        const live = props.pending.host.sources.peek().some((entry) => entry.deref() === current);
        if (live) {
          setIfAlive(props.drafts.notice, { kind: "action-error", code }, () =>
            props.pending.host.alive(),
          );
        }
      },
    );
  };

  const editDraft = (edit: (candidate: AdminRulesCandidate) => AdminRulesCandidate): void => {
    if (frozen()) {
      return;
    }
    const current = props.drafts.draft.peek();
    const candidate =
      current ??
      ({
        locale: props.drafts.target(),
        title: "",
        markdown: "",
      } satisfies AdminRulesCandidate);
    fromInput = true;
    props.drafts.draft.set(edit(candidate));
    if (props.drafts.checkedCandidate.peek() !== null) {
      props.drafts.checkedCandidate.set(null);
    }
    if (props.drafts.notice.peek() !== null) {
      props.drafts.notice.set(null);
    }
  };

  const visibleNotice = createValueMemo((): RuleNotice | null => {
    const current = props.drafts.notice();
    return current !== null && current.kind !== "published" ? current : null;
  });

  return (
    <>
      {/* biome-ignore lint/a11y/useSemanticElements: 保留带 role="group" 的 div；改成 fieldset 会改变布局与样式选择器。 */}
      <div
        class="ui-segmented admin-rules-tabs"
        role="group"
        aria-label={t("admin-rules-languages")}
      >
        <For each={SUPPORTED_LOCALES} keyed={(locale) => locale.code}>
          {(locale) => (
            <button
              class="ui-segmented__item"
              type="button"
              lang={locale().code}
              aria-pressed={locale().code === props.drafts.target() ? "true" : "false"}
              disabled={frozen()}
              onClick={() => requestTransition({ kind: "select", locale: locale().code })}
            >
              {locale().label}
            </button>
          )}
        </For>
      </div>
      <div class="ui-field admin-rules-default">
        <label class="ui-field__label" for="rules-default-locale">
          {t("admin-rules-default-locale")}
        </label>
        <select
          class="ui-input ui-input--select admin-rules-default-locale"
          disabled={true}
          id="rules-default-locale"
          name="default_locale"
          value={DEFAULT_RULES_LOCALE}
        >
          <option value={DEFAULT_RULES_LOCALE}>{DEFAULT_RULES_LOCALE}</option>
        </select>
      </div>
      <div class="admin-rules-facts">
        <span>{t("admin-rules-revision", { revision: props.document.revision })}</span>
        <span>{t("admin-rules-published", { actor: props.document.published_by })}</span>
        <span>
          {t("admin-rules-published-at")}
          <Time value={props.document.published_at} />
        </span>
      </div>
      <Show when={conflict()}>
        <Notice tone="danger">{t("admin-rules-draft-conflict")}</Notice>
      </Show>
      <Show when={currentDraft()}>
        {(value) => (
          <form class="admin-rules-form" onSubmit={submitValidation}>
            <div class="admin-rules-editor">
              <div class="admin-rules-fields">
                <div class="ui-field">
                  <label class="ui-field__label" for="rules-title-input">
                    {t("admin-rules-title")}
                  </label>
                  <input
                    id="rules-title-input"
                    class="ui-input"
                    name="title"
                    autocomplete="off"
                    required={true}
                    type="text"
                    value={value().title}
                    disabled={frozen()}
                    onInput={(event) => {
                      const nextTitle = event.currentTarget.value;
                      editDraft((candidate) => ({ ...candidate, title: nextTitle }));
                    }}
                  />
                </div>
                <div class="ui-field">
                  <label class="ui-field__label" for="rules-markdown">
                    {t("admin-rules-markdown")}
                  </label>
                  <textarea
                    id="rules-markdown"
                    class="ui-input"
                    name="markdown"
                    autocomplete="off"
                    spellcheck="false"
                    value={value().markdown}
                    disabled={frozen()}
                    onInput={(event) => {
                      const nextMarkdown = event.currentTarget.value;
                      editDraft((candidate) => ({ ...candidate, markdown: nextMarkdown }));
                    }}
                  />
                </div>
              </div>
              <AdminRulesPreview draft={previewDraft() ?? value()} />
            </div>

            <Show when={visibleNotice()}>
              {(currentNotice) => (
                <Notice tone={currentNotice().kind === "validated" ? "success" : "danger"}>
                  {noticeText(currentNotice())}
                </Notice>
              )}
            </Show>

            <div class="admin-rules-actions">
              <button
                type="button"
                class="ui-button"
                disabled={frozen()}
                onClick={() => requestTransition({ kind: "reload" })}
              >
                {t("admin-rules-reload")}
              </button>
              <button
                type="submit"
                class="ui-button"
                disabled={frozen() || conflict() || rustTrim(value().title).length === 0}
              >
                {props.drafts.busy() ? t("admin-action-working") : t("admin-rules-validate")}
              </button>
              <button
                type="button"
                class="ui-button ui-button--primary"
                disabled={!canPublish()}
                onClick={publish}
              >
                {props.document.revision === 0 ? t("admin-rules-create") : t("admin-rules-publish")}
              </button>
            </div>
          </form>
        )}
      </Show>
      <Show when={transitionConfirmation()}>
        {(transition) => (
          <Dialog
            title={t("admin-rules-discard-title")}
            closeLabel={t("admin-runtime-keep-editing")}
            onClose={() => transitionConfirmation.set(null)}
          >
            {transitionDetail(transition())}
            <ConfirmActions
              cancelLabel={t("admin-runtime-keep-editing")}
              confirmLabel={t("admin-rules-discard-confirm")}
              onCancel={() => transitionConfirmation.set(null)}
              onConfirm={() => applyTransition(transition())}
              confirmDisabled={frozen()}
              tone="danger"
              autofocusCancel={true}
            />
          </Dialog>
        )}
      </Show>
    </>
  );
}

/** 丢弃确认的正文随待执行的下一步变化，不携带发布命令或草稿正文。 */
function transitionDetail(transition: RulesTransition): JSX.Element {
  switch (transition.kind) {
    case "select":
      return <p>{t("admin-rules-discard-switch-detail", { locale: transition.locale })}</p>;
    case "reload":
      return <p>{t("admin-rules-discard-reload-detail")}</p>;
    default:
      return unreachable(transition);
  }
}
