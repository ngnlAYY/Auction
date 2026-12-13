// 出价记录空态：筛选后无结果带“清除筛选”动作，没有筛选时保持原文案且不带动作。

import { expect, test } from "bun:test";
import { AsyncState } from "@auction/web-shared/ui/components/async-state";
import { t } from "@auction/web-shared/ui/i18n";

import { mountReadPage } from "../../pagination/browser-fixture";
import { BidLogTable } from "./table";

function emptyState(lotFilter: string, onClearFilter: () => void) {
  const mounted = mountReadPage("/", () => {
    BidLogTable({
      page: {
        bids: [],
        page: 1,
        page_size: 10,
        total: 0,
        cursor: null,
        next_cursor: null,
        has_more: false,
      },
      currentPage: 1,
      world: "main",
      lotFilter,
      onClearFilter,
      onPageChange: () => true,
      onPageClamp: () => true,
      onPageSizeChange: () => true,
    });
  });
  const state = mounted.elements.find(({ tag }) => tag === AsyncState);
  if (state === undefined) throw new Error("未渲染空态");
  return state.props;
}

test("有 lot 筛选时空态带清除动作，点击调用清除入口", () => {
  let cleared = 0;
  const props = emptyState("One12", () => {
    cleared += 1;
  });
  expect(props.kind).toBe("empty");
  expect(props.title).toBe(t("bidlog-filter-empty"));
  const action = props.action as { label: string; onClick: () => void };
  expect(action.label).toBe(t("filter-clear"));
  action.onClick();
  expect(cleared).toBe(1);
});

test("没有 lot 筛选时空态保持原文案且不带动作", () => {
  const props = emptyState("", () => {});
  expect(props.title).toBe(t("bidlog-empty"));
  expect(props.action).toBeUndefined();
});
