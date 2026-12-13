// 目录表格的空态：区分“没有数据”与“筛选后无结果”，后者提供清除筛选的动作。

import { AsyncState } from "@auction/web-shared/ui/components/async-state";
import { t } from "@auction/web-shared/ui/i18n";
import type { JSX } from "@solidjs/web";

import { catalogCategoryKeys } from "../../query";

/** 目录无行时的状态块。装备类型、装备分组与等级上限都是用户追加的筛选，任一生效即视为筛选后
 * 无结果并带“清除筛选”；世界与场次是上下文，不算筛选。无筛选时保持原文案且不带动作。 */
export function CatalogEmptyState(props: {
  readonly activeCategory: string;
  readonly activeEquipmentGroup: string;
  readonly levelFiltered: boolean;
  readonly onClearFilters: () => void;
}): JSX.Element {
  const categoryFiltered = (): boolean => catalogCategoryKeys(props.activeCategory).length > 0;
  const filtered = (): boolean =>
    categoryFiltered() || props.activeEquipmentGroup !== "all" || props.levelFiltered;
  const title = (): string => {
    if (props.activeEquipmentGroup !== "all" || props.levelFiltered) {
      return t("catalog-empty-filtered");
    }
    return categoryFiltered() ? t("catalog-empty-category") : t("catalog-empty-all");
  };
  return (
    <AsyncState
      kind="empty"
      title={title()}
      action={filtered() ? { label: t("filter-clear"), onClick: props.onClearFilters } : undefined}
    />
  );
}
