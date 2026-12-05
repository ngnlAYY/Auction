// Admin 寄售的拍卖碰撞记录、运营说明筛查与下架请求的线协议；列表与详情见 `listing-v2.ts`。

import * as v from "valibot";

import { strictStruct } from "../../../wire";
import {
  ConsignmentTimestampSchema,
  ConsignmentUuidSchema,
  consignmentTextSchema,
  ListingVersionSchema,
} from "../../public/consignment/scalar";

// 与 Rust `eq_ignore_ascii_case`、`is_ascii_alphanumeric` 同一口径：只折叠 ASCII 大小写。
// `i` 标志的非 ASCII 折叠随 `u` 标志变化（`/s/iu` 认 ſ，`/s/i` 不认），显式 ASCII 类
// 让筛查规则不依赖引擎的折叠细节。带 3 字节前缀的 46 字节凭据形态也在这里补齐。
const EQUIPMENT_KEY = /^[0-9a-fA-F]{10}$/;
const EQUIPMENT_LINK = /\/(?:[eE][qQ][uU][iI][pP])[/?]|[kK][eE][yY]=/;
const NON_ALPHANUMERIC = /[^0-9a-zA-Z]/;
const NON_TOKEN_CHARACTER = /[^0-9a-zA-Z_-]/;
/** 本项目自身 `C1-`/`R1-`/`S1-` + 43 字节的 46 字节凭据形态，前缀可能与主体连成一段。 */
const TOKEN_PREFIXES: readonly string[] = ["C1-", "R1-", "S1-"];

/** 运营下架说明的凭据筛查；v1 与 v2 Admin 记录共用，规则与 `ListingDelistReason::new` 逐项相同。 */
export const DELIST_REASON = v.pipe(
  consignmentTextSchema(256),
  v.check((reason) => !EQUIPMENT_LINK.test(reason)),
  v.check((reason) => !reason.split(NON_ALPHANUMERIC).some((token) => EQUIPMENT_KEY.test(token))),
  v.check(
    (reason) =>
      !reason
        .split(NON_TOKEN_CHARACTER)
        .some(
          (token) =>
            token.length === 43 ||
            (token.length === 46 && TOKEN_PREFIXES.some((prefix) => token.startsWith(prefix))),
        ),
  ),
);

/** 挂单与已提交拍卖 lot 的碰撞记录。 */
export const ListingAuctionConflictSchema = strictStruct({
  lot_id: ConsignmentUuidSchema,
  detected_at: ConsignmentTimestampSchema,
});
/** 可供运营追溯的拍卖碰撞。 */
export type ListingAuctionConflict = v.InferOutput<typeof ListingAuctionConflictSchema>;

/**
 * 不变量 1、6、7：下架绑定稳定命令、预期版本与私有说明。
 * 说明只进 Admin 私有视图。与应用层一致，在全文按 ASCII 大小写无关匹配
 * `/equip/`、`/equip?`、`key=`，并拒绝独立的 10 位十六进制片段和
 * 恰为 43 个 ASCII 字母、数字、连字符或下划线的片段。
 */
export interface AdminDelistListing {
  command_id: string;
  expected_version: number;
  reason: string;
}

/** 下架请求的闭集线协议，说明按规范单行与字节上限校验。 */
export const AdminDelistListingSchema = strictStruct({
  command_id: ConsignmentUuidSchema,
  expected_version: ListingVersionSchema,
  reason: DELIST_REASON,
});
