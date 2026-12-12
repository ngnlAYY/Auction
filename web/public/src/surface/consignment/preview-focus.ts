// 手机整卡预览的还焦：记录触发行的名称链接，抽屉关闭后在焦点无处可归时回到它。

/** 预览触发点记录器：remember 在打开时记下元素，restore 在关闭后按需还焦。 */
export interface PreviewFocusOrigin {
  readonly remember: (origin: HTMLElement | null) => void;
  readonly restore: () => void;
}

/** 取行内的装备名链接作为还焦落点。 */
export function findNameLink(row: HTMLElement | null | undefined): HTMLElement | null {
  return row?.querySelector?.<HTMLElement>("a.public-consignment-catalog__item-link") ?? null;
}

/** 创建还焦记录器；仅当焦点落到 body/main（或为空）且元素仍在文档中时才还焦。 */
export function createPreviewFocusOrigin(): PreviewFocusOrigin {
  let origin: HTMLElement | null = null;
  return {
    remember: (next) => {
      origin = next;
    },
    restore: () => {
      const target = origin;
      origin = null;
      if (target === null) return;
      setTimeout(() => {
        const active = document.activeElement;
        const lost = active === null || active === document.body || active.tagName === "MAIN";
        if (lost && target.isConnected) target.focus({ preventScroll: true });
      }, 0);
    },
  };
}
