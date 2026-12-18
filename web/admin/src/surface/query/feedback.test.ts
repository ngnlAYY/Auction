// 用户反馈页 query：非法值回退、闭集往返与缺省值省略。

import { expect, test } from "bun:test";

import { type FeedbackQuery, feedbackStatusChoice, useFeedbackQueryState } from "./feedback";
import { mountQueryState } from "./query-fixture";

const DEFAULT_QUERY: FeedbackQuery = { status: "open", page: 1n };

function parseAt(search: string): FeedbackQuery {
  const mounted = mountQueryState(`/admin/feedback${search}`, useFeedbackQueryState);
  try {
    return mounted.state.state.peek();
  } finally {
    mounted.dispose();
  }
}

test("feedback_query_falls_back_to_open_first_page_on_invalid_values", () => {
  expect(parseAt("")).toEqual(DEFAULT_QUERY);
  expect(parseAt("?status=active&page=0")).toEqual(DEFAULT_QUERY);
  expect(parseAt("?status=ALL&page=-3")).toEqual(DEFAULT_QUERY);
  expect(feedbackStatusChoice("handled")).toBe("handled");
  expect(feedbackStatusChoice("")).toBeNull();
});

test("feedback_query_round_trips_closed_status_and_omits_defaults", () => {
  const mounted = mountQueryState("/admin/feedback?status=all&page=3", useFeedbackQueryState);
  mounted.state.set(DEFAULT_QUERY, "push");
  expect(mounted.fake.location.search).toBe("");

  mounted.state.set({ status: "handled", page: 2n }, "push");
  expect(mounted.fake.location.search).toBe("?status=handled&page=2");
  expect(parseAt(mounted.fake.location.search)).toEqual({ status: "handled", page: 2n });

  mounted.state.set({ status: "open", page: 4n }, "push");
  expect(mounted.fake.location.search).toBe("?page=4");
  mounted.dispose();
});
