// 目录空态：任一筛选生效时带“清除筛选”，无筛选时保持原文案且不带动作。

import { expect, test } from "bun:test";
import { AsyncState } from "@auction/web-shared/ui/components/async-state";
import { t } from "@auction/web-shared/ui/i18n";

import { mountReadPage } from "../../pagination/browser-fixture";
import { CatalogEmptyState } from "./empty";

function emptyProps(
  activeCategory: string,
  activeEquipmentGroup: string,
  levelFiltered: boolean,
  onClearFilters: () => void = () => {},
) {
  const mounted = mountReadPage("/", () => {
    CatalogEmptyState({ activeCategory, activeEquipmentGroup, levelFiltered, onClearFilters });
  });
  const state = mounted.elements.find(({ tag }) => tag === AsyncState);
  if (state === undefined) throw new Error("未渲染空态");
  return state.props;
}

test("没有筛选时保持“无拍品”文案且不带动作", () => {
  const props = emptyProps("all", "all", false);
  expect(props.title).toBe(t("catalog-empty-all"));
  expect(props.action).toBeUndefined();
});

test.each([
  ["分组", "all", "rare", false, "catalog-empty-filtered"],
  ["等级", "all", "all", true, "catalog-empty-filtered"],
  ["类型", "one", "all", false, "catalog-empty-category"],
] as const)("%s筛选后无结果带清除动作，点击调用清除入口", (_name, category, group, level, key) => {
  let cleared = 0;
  const props = emptyProps(category, group, level, () => {
    cleared += 1;
  });
  expect(props.title).toBe(t(key));
  const action = props.action as { label: string; onClick: () => void };
  expect(action.label).toBe(t("filter-clear"));
  action.onClick();
  expect(cleared).toBe(1);
});
