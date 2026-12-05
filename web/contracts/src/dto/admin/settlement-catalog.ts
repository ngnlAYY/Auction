// Admin 结算报表选择目录 DTO。

import * as v from "valibot";
import { integer, strictStruct } from "../../wire";
import { AdminStrictPaginationResponseSchema } from "./pagination";

export const AdminSettlementCatalogEntryResponseSchema = strictStruct({
  auction_id: v.string(),
  world_id: v.string(),
  sequence: integer,
  settled_at: v.string(),
});

export const AdminSettlementCatalogResponseSchema = strictStruct({
  auctions: v.pipe(v.array(AdminSettlementCatalogEntryResponseSchema), v.readonly()),
  pagination: AdminStrictPaginationResponseSchema,
});

export type AdminSettlementCatalogResponse = v.InferOutput<
  typeof AdminSettlementCatalogResponseSchema
>;
