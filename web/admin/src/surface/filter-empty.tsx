// 列表空态：区分“没有数据”与“筛选后无结果”；后者带“清除筛选”动作。

import { useFocusElementByIdAfterRender } from "@auction/web-shared/platform/a11y";
import { AsyncState } from "@auction/web-shared/ui/components/async-state";
import { t } from "@auction/web-shared/ui/i18n";
import type { JSX } from "@solidjs/web";

/** 筛选感知的空态属性；`filtered` 只在用户追加的条件生效时为真（必选上下文不算）。 */
export interface FilterEmptyStateProps {
  /** 是否有生效的用户筛选条件。 */
  readonly filtered: boolean;
  /** 没有筛选时的标题（“没有数据”）。 */
  readonly title: string;
  /** 有筛选时的标题（“没有符合当前筛选条件的…”）。 */
  readonly filteredTitle: string;
  /** 清除全部用户筛选并回到默认查询；写回 URL 的规则仍由页面自己的查询状态负责。 */
  readonly onClear: () => void;
  /** 清除后接收焦点的筛选控件 id；空态按钮随结果刷新消失，不指定则焦点回到文档。 */
  readonly focusId?: string | undefined;
}

/** 无结果状态块：无筛选时保持原文案且不带动作，有筛选时给出清除入口。 */
export function FilterEmptyState(props: FilterEmptyStateProps): JSX.Element {
  const focusAfterRender = useFocusElementByIdAfterRender();
  return (
    <AsyncState
      kind="empty"
      title={props.filtered ? props.filteredTitle : props.title}
      action={
        props.filtered
          ? {
              label: t("admin-audit-clear"),
              onClick: () => {
                props.onClear();
                const target = props.focusId;
                if (target !== undefined) {
                  focusAfterRender(target);
                }
              },
            }
          : undefined
      }
    />
  );
}
