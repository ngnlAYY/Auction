// 成交历史表格空态：有清除入口时带“清除筛选”动作，省略时不带。

import { expect, test } from "bun:test";
import { AsyncState } from "@auction/web-shared/ui/components/async-state";
import { t } from "@auction/web-shared/ui/i18n";

import { mountReadPage } from "../../pagination/browser-fixture";
import { PriceHistoryTable } from "./table";

function emptyProps(onClearFilters: (() => void) | undefined) {
  const mounted = mountReadPage("/", () => {
    PriceHistoryTable({
      page: {
        rows: [],
        stats: null,
        page: 1,
        page_size: 10,
        total: 0,
        cursor: null,
        next_cursor: null,
        has_more: false,
      },
      grouping: "flat",
      currentPage: 1,
      onClearFilters,
      onBuyerFilter: () => {},
      onSellerFilter: () => {},
      onPageChange: () => true,
      onPageClamp: () => true,
      onPageSizeChange: () => true,
    });
  });
  const state = mounted.elements.find(({ tag }) => tag === AsyncState);
  if (state === undefined) throw new Error("未渲染空态");
  return state.props;
}

test("筛选后无结果的空态带清除动作，点击调用清除入口", () => {
  let cleared = 0;
  const props = emptyProps(() => {
    cleared += 1;
  });
  expect(props.kind).toBe("empty");
  const action = props.action as { label: string; onClick: () => void };
  expect(action.label).toBe(t("filter-clear"));
  action.onClick();
  expect(cleared).toBe(1);
});

test("没有清除入口时空态不带动作", () => {
  expect(emptyProps(undefined).action).toBeUndefined();
});
