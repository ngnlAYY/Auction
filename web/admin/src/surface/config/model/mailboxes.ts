// 仪表盘邮箱编辑行的不可变更新。

import { WORLDS } from "@auction/contracts/dto/world";

import type { RuntimeConfigForm } from "./state";

export const MAX_DASHBOARD_MAILBOXES = 2;

export interface RuntimeMailboxForm {
  readonly worldId: string;
  readonly mailboxKey: string;
}

export function runtimeConfigFormMailboxes(form: RuntimeConfigForm): readonly RuntimeMailboxForm[] {
  return form.mailboxes;
}

export function runtimeConfigFormAddMailbox(form: RuntimeConfigForm): RuntimeConfigForm {
  if (form.mailboxes.length >= MAX_DASHBOARD_MAILBOXES) {
    return form;
  }
  let worldId: string | null = null;
  for (const world of WORLDS) {
    if (form.mailboxes.every((mailbox) => mailbox.worldId !== world)) {
      worldId = world;
      break;
    }
  }
  // 没有空闲 world 时不能退回 "main"，否则追加行与既有行重复、服务端必然拒绝。
  if (worldId === null) {
    return form;
  }
  return {
    ...form,
    mailboxes: [...form.mailboxes, { worldId, mailboxKey: `mooglemail:${worldId}` }],
  };
}

export function runtimeConfigFormRemoveMailbox(
  form: RuntimeConfigForm,
  index: number,
): RuntimeConfigForm {
  if (index < 0 || index >= form.mailboxes.length) {
    return form;
  }
  return { ...form, mailboxes: form.mailboxes.filter((_, position) => position !== index) };
}

export function runtimeConfigFormSetMailboxWorld(
  form: RuntimeConfigForm,
  index: number,
  value: string,
): RuntimeConfigForm {
  if (index < 0 || index >= form.mailboxes.length) {
    return form;
  }
  return {
    ...form,
    mailboxes: form.mailboxes.map((mailbox, position) => {
      if (position !== index) {
        return mailbox;
      }
      // 只有仍沿用世界派生默认键时才随 world 改写；用户自填的键保持原样。
      const mailboxKey =
        mailbox.mailboxKey === `mooglemail:${mailbox.worldId}`
          ? `mooglemail:${value}`
          : mailbox.mailboxKey;
      return { ...mailbox, worldId: value, mailboxKey };
    }),
  };
}

export function runtimeConfigFormSetMailboxKey(
  form: RuntimeConfigForm,
  index: number,
  value: string,
): RuntimeConfigForm {
  if (index < 0 || index >= form.mailboxes.length) {
    return form;
  }
  return {
    ...form,
    mailboxes: form.mailboxes.map((mailbox, position) =>
      position === index ? { ...mailbox, mailboxKey: value } : mailbox,
    ),
  };
}
