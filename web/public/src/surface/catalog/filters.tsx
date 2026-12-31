// 目录分组与等级筛选；草稿局部持有，加载或错误不卸载输入，查询由看板写回 URL。

import { createCell } from "@auction/web-shared/reactive/cell";
import { createValueMemo } from "@auction/web-shared/reactive/memo";
import { t } from "@auction/web-shared/ui/i18n";
import type { JSX } from "@solidjs/web";
import { createEffect, For, onCleanup, Show, untrack } from "solid-js";
import type { CatalogLevelFilter } from "../../api/model";
import { catalogLevelFilterParse } from "../../api/model";
import { WorldTabs } from "../board/world";
import { currentPublicPathname } from "../query";
import { equipmentGroupLabel } from "./presentation";

const INCLUDE_UNLEVELED_ID = "public-catalog-include-unleveled";

/** 分组、包含式等级上限和无等级开关共用一行；只表达读取条件，不修改装备或竞价资格。
 * `children` 渲染在工具栏右端，供拍卖页放置预览与往期场次的视图切换。 */
export function CatalogGroupFilters(props: {
  readonly activeEquipmentGroup: string;
  readonly maxLevel: string | null;
  readonly includeUnleveled: string;
  readonly onEquipmentGroupChange: (group: string) => void;
  readonly onLevelChange: (filter: CatalogLevelFilter) => void;
  readonly children: JSX.Element;
}): JSX.Element {
  const maximum = createCell(untrack(() => props.maxLevel ?? ""));
  const include = createCell(untrack(() => props.includeUnleveled === "true"));
  const invalid = createCell(
    untrack(() => !catalogLevelFilterParse(props.maxLevel ?? "", props.includeUnleveled).ok),
  );
  // 失焦提交延后到微任务：同一任务内的 change 或卸载可将其作废。
  let blurApplyToken = 0;
  onCleanup(() => {
    blurApplyToken += 1;
  });
  const applyAfterBlur = (event: FocusEvent): void => {
    // 点标签文字时浏览器先聚焦复选框、再派发 change，微任务会在两者之间运行：
    // 焦点移到复选框时不提交，由 change 或复选框失焦提交一次。
    if ((event.relatedTarget as Element | null)?.id === INCLUDE_UNLEVELED_ID) return;
    const token = blurApplyToken + 1;
    blurApplyToken = token;
    queueMicrotask(() => {
      if (token === blurApplyToken) apply(include());
    });
  };
  // 只在 URL 条件改变时恢复草稿；同条件后台刷新不能打断正在输入的等级。
  const levelDependency = createValueMemo(() => [props.maxLevel, props.includeUnleveled] as const);
  createEffect(levelDependency, ([maximumValue, includeValue]) => {
    const nextMaximum = maximumValue ?? "";
    invalid.set(!catalogLevelFilterParse(nextMaximum, includeValue).ok);
    maximum.set(nextMaximum);
    include.set(includeValue === "true");
  });
  const apply = (includeUnleveled: boolean): void => {
    const parsed = catalogLevelFilterParse(maximum(), includeUnleveled ? "true" : "false");
    if (parsed.ok) {
      invalid.set(false);
      props.onLevelChange(parsed.value);
    } else {
      invalid.set(true);
    }
  };
  return (
    <div class="public-auction-group-toolbar">
      {/* 世界切换与装备分组同一行；只有一个世界可选时整组不渲染。 */}
      <WorldTabs />
      <nav
        class="public-auction-filter public-desktop"
        aria-label={t("filter-equipment-group-label")}
      >
        <span class="public-auction-filter__label">{t("equipment-group")}</span>
        <div class="ui-segmented">
          <For each={["all", "rare", "fusion"] as const} keyed={false}>
            {(equipmentGroup) => (
              <button
                class="ui-segmented__item"
                type="button"
                aria-current={props.activeEquipmentGroup === equipmentGroup() ? "true" : "false"}
                onClick={() => props.onEquipmentGroupChange(equipmentGroup())}
              >
                {equipmentGroup() === "all"
                  ? t("filter-all")
                  : equipmentGroupLabel(equipmentGroup())}
              </button>
            )}
          </For>
        </div>
      </nav>
      <form
        class="public-catalog-level-filter"
        method="get"
        action={currentPublicPathname()}
        onSubmit={(event) => {
          event.preventDefault();
          apply(include());
        }}
      >
        <div class="public-catalog-level-filter__controls">
          <label class="public-catalog-level-filter__maximum" for="public-catalog-max-level">
            <span>{t("filter-max-level")}</span>
            <input
              class="ui-input ui-input--sm"
              id="public-catalog-max-level"
              name="max_level"
              type="text"
              inputmode="numeric"
              enterkeyhint="done"
              autocomplete="off"
              spellcheck="false"
              maxlength="19"
              value={maximum()}
              placeholder={t("filter-level-unlimited")}
              aria-invalid={invalid() ? "true" : "false"}
              aria-description={t("filter-level-hint")}
              aria-describedby={invalid() ? "public-catalog-level-error" : undefined}
              onInput={(event) => {
                maximum.set(event.currentTarget.value);
                invalid.set(false);
              }}
              onBlur={applyAfterBlur}
            />
          </label>
          <label
            class="public-catalog-level-filter__unleveled"
            for={INCLUDE_UNLEVELED_ID}
            // 按下鼠标就会让输入框失焦，微任务先于 change 运行，会多写一条中间筛选历史；
            // 阻止焦点转移，改由 change 一次提交。
            onMouseDown={(event) => event.preventDefault()}
          >
            <input
              id={INCLUDE_UNLEVELED_ID}
              name="include_unleveled"
              type="checkbox"
              checked={include()}
              aria-description={t("filter-level-hint")}
              onBlur={applyAfterBlur}
              onChange={(event) => {
                blurApplyToken += 1;
                const checked = event.currentTarget.checked;
                const parsed = catalogLevelFilterParse(maximum(), checked ? "true" : "false");
                if (!parsed.ok) {
                  // 草稿等级无效时不写地址栏；复选框恢复为地址栏已生效的值。
                  invalid.set(true);
                  event.currentTarget.checked = props.includeUnleveled === "true";
                  return;
                }
                include.set(checked);
                apply(checked);
              }}
            />
            <span>{t("filter-include-unleveled")}</span>
          </label>
        </div>
        <Show when={invalid()}>
          <p id="public-catalog-level-error" class="ui-field__error" role="alert">
            {t("filter-level-invalid")}
          </p>
        </Show>
      </form>
      {props.children}
    </div>
  );
}
