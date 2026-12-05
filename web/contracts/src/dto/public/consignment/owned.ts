// 本人挂单的解析进度线协议；v2 视图（`listing-v2.ts`）复用这里的进度结构。

import * as v from "valibot";

import { requiredNullable, strictStruct, unsignedInteger } from "../../../wire";
import { ConsignmentTimestampSchema } from "./scalar";
import { LookupReasonSchema } from "./states";

const MAX_LOOKUP_ATTEMPTS = 6;

/** 解析进度只携带安全分类，排除工作租约、令牌与实例标识。 */
export const LookupProgressSchema = strictStruct({
  attempts: v.pipe(unsignedInteger, v.maxValue(MAX_LOOKUP_ATTEMPTS)),
  max_attempts: v.literal(MAX_LOOKUP_ATTEMPTS),
  next_attempt_at: requiredNullable(ConsignmentTimestampSchema),
  last_reason: requiredNullable(LookupReasonSchema),
  paused: v.boolean(),
  deadline_at: ConsignmentTimestampSchema,
});
/** 本人可见的解析进度。 */
export type LookupProgress = v.InferOutput<typeof LookupProgressSchema>;
