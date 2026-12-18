// 用户反馈页的 query 状态：状态筛选（闭集，默认 `open`）与页码；每页数量由分页 owner 同步。

import type { QueryPair, QueryState } from "@auction/web-shared/net/query";
import { useQueryState } from "@auction/web-shared/net/query";

import type { AdminFeedbackStatus } from "../../api/feedback";
import { pairValue, parsePage, pushPage } from "./primitives";

const FEEDBACK_KEYS: readonly string[] = ["status", "page"];

/** 状态筛选闭集；与服务端 `status` 参数一致。 */
const FEEDBACK_STATUS_VALUES = [
  "open",
  "handled",
  "all",
] as const satisfies readonly AdminFeedbackStatus[];

/** 缺省只看未处置；等于缺省值时不写地址栏。 */
const DEFAULT_FEEDBACK_STATUS: AdminFeedbackStatus = "open";

export interface FeedbackQuery {
  /** 合法值见 {@link FEEDBACK_STATUS_VALUES}。 */
  readonly status: AdminFeedbackStatus;
  /** 共享页码原语保留完整 `i64` 文本；不可请求的页码由 API 的偏移上限拒绝。 */
  readonly page: bigint;
}

/** 状态不在缺省的 `open` 时即为生效筛选；页码不算筛选。 */
export function feedbackQueryFiltered(query: FeedbackQuery): boolean {
  return query.status !== DEFAULT_FEEDBACK_STATUS;
}

/** 清除筛选：状态回到缺省的未处置并回到第一页。 */
export function feedbackQueryCleared(): FeedbackQuery {
  return { status: DEFAULT_FEEDBACK_STATUS, page: 1n };
}

/** 把输入映射到状态闭集；未知值返回 `null`，由调用方决定回退或忽略。 */
export function feedbackStatusChoice(value: string): AdminFeedbackStatus | null {
  return FEEDBACK_STATUS_VALUES.find((status) => status === value) ?? null;
}

/** 非法状态回退 `open`，非法页码回退第一页。 */
function parseFeedbackQuery(pairs: readonly QueryPair[]): FeedbackQuery {
  return {
    status: feedbackStatusChoice(pairValue(pairs, "status") ?? "") ?? DEFAULT_FEEDBACK_STATUS,
    page: parsePage(pairs, "page"),
  };
}

function feedbackQueryPairs(query: FeedbackQuery): readonly QueryPair[] {
  const pairs: QueryPair[] = [];
  if (query.status !== DEFAULT_FEEDBACK_STATUS) {
    pairs.push(["status", query.status]);
  }
  pushPage(pairs, "page", query.page);
  return pairs;
}

/** 反馈页的筛选与页码；从地址栏读取并写回。 */
export function useFeedbackQueryState(): QueryState<FeedbackQuery> {
  return useQueryState(FEEDBACK_KEYS, parseFeedbackQuery, feedbackQueryPairs, {
    sameAddress: "write",
  });
}
