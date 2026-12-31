// 桌面装备类型标签；只消费页面投影与事件。桌面侧栏导航见 `presentation::console`，
// 账户章节入口只在 `presentation::mobile`。

import { EQUIPMENT_CATEGORY_CODES } from "@auction/contracts/dto/public/catalog/lot";
import { focusElementById } from "@auction/web-shared/platform/a11y";
import type { Cell } from "@auction/web-shared/reactive/cell";
import { t } from "@auction/web-shared/ui/i18n";
import type { JSX } from "@solidjs/web";
import { For, onSettled, Show } from "solid-js";

import { catalogCategoryLabel } from "../catalog/presentation";
import { catalogCategoryKeys, toggleCatalogCategory } from "../query";

/** 桌面分类条第一个按钮（“全部”）的元素 ID；清除筛选后的焦点候选之一。 */
export const DESKTOP_CATEGORY_FIRST_ID = "public-catalog-category-all";

/** 分类标签是多选开关。回调收到新的当前值。 */
export function CategoryFilter(props: {
  active: string;
  /** 各分类的数量角标；缺省时不显示（寄售目录没有按分类的统计）。 */
  counts?: readonly [number, number, number, number, number, number, number, number];
  onChange: (category: string) => boolean;
  /** 由页面级组件持有的待归还焦点按钮 ID；应用分类会让本工具栏随目录重读卸载。 */
  focusRequest?: Cell<string | null>;
}): JSX.Element {
  // 重新挂载后只在焦点无人接手（停在 body）时归还，用户已移到别处就放弃。
  onSettled(() => {
    const id = props.focusRequest?.peek() ?? null;
    if (id === null) return;
    props.focusRequest?.set(null);
    if (document.activeElement === null || document.activeElement === document.body) {
      focusElementById(id);
    }
  });
  const apply = (value: string, buttonId: string): void => {
    // 先登记再写查询；写入被拒时工具栏不会重新挂载，必须撤销，否则请求会遗留到下一次无关挂载。
    props.focusRequest?.set(buttonId);
    if (!props.onChange(value)) props.focusRequest?.set(null);
  };
  return (
    <nav class="public-auction-filter public-desktop" aria-label={t("filter-label")}>
      <span class="public-auction-filter__label">{t("filter-equipment-type")}</span>
      <button
        id={DESKTOP_CATEGORY_FIRST_ID}
        type="button"
        class="ui-chip"
        aria-pressed={catalogCategoryKeys(props.active).length === 0 ? "true" : "false"}
        aria-current={catalogCategoryKeys(props.active).length === 0 ? "true" : "false"}
        onClick={() => apply("all", DESKTOP_CATEGORY_FIRST_ID)}
      >
        {t("filter-all")}
        <Show when={props.counts}>
          {(counts) => <span class="public-auction-filter__count">{counts()[0]}</span>}
        </Show>
      </button>
      <For each={EQUIPMENT_CATEGORY_CODES} keyed={(entry) => entry[0]}>
        {(entry, index) => {
          const category = () => entry()[0];
          const selected = () => catalogCategoryKeys(props.active).includes(category());
          return (
            <button
              id={`public-catalog-category-${category()}`}
              type="button"
              class="ui-chip"
              aria-pressed={selected() ? "true" : "false"}
              aria-current={selected() ? "true" : "false"}
              onClick={() =>
                apply(
                  toggleCatalogCategory(props.active, category()),
                  `public-catalog-category-${category()}`,
                )
              }
            >
              {catalogCategoryLabel(category())}
              <Show when={props.counts}>
                {(counts) => (
                  <span class="public-auction-filter__count">{counts()[index() + 1]}</span>
                )}
              </Show>
            </button>
          );
        }}
      </For>
    </nav>
  );
}
