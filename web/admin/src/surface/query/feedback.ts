// 用户反馈页的 query 状态：状态筛选（闭集，默认 `open`）与页码；每页数量由分页 owner 同步。

import type { AdminFeedbackStatus } from "../../api/feedback";
import { type StatusPageQuery, statusPageQuery } from "./primitives";

/** 状态筛选闭集与服务端 `status` 参数一致；缺省只看未处置。 */
const FEEDBACK = statusPageQuery<AdminFeedbackStatus>(["open", "handled", "all"], "open");

export type FeedbackQuery = StatusPageQuery<AdminFeedbackStatus>;

export const feedbackQueryFiltered = FEEDBACK.filtered;
export const feedbackQueryCleared = FEEDBACK.cleared;
export const feedbackStatusChoice = FEEDBACK.choice;
export const useFeedbackQueryState = FEEDBACK.useState;
