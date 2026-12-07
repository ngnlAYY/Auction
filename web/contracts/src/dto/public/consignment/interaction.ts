// 寄售挂单备注编辑、买卖双方留言与砍价议价的请求、列表与回执 DTO。

import * as v from "valibot";

import { optionalNullable, requiredNullable, strictStruct } from "../../../wire";
import { CommandUuidV4Schema } from "./command";
import { ListingStateV2Schema } from "./listing-v2";
import { OrderStateV2Schema, OrderVersionV2Schema } from "./order-v2";
import {
  ConsignmentTimestampSchema,
  ConsignmentUuidSchema,
  consignmentMultilineTextSchema,
  consignmentTextSchema,
  ExternalEquipmentIdSchema,
  ListingPriceSchema,
  ListingVersionSchema,
} from "./scalar";
import { ListingModeSchema, ListingWorldSchema } from "./states";

/** 留言发布者在买家线程中的角色。 */
export const CommentAuthorRoleDtoSchema = v.picklist(["buyer", "seller"]);
/** 留言发布者角色。 */
export type CommentAuthorRoleDto = v.InferOutput<typeof CommentAuthorRoleDtoSchema>;

/** 砍价记录的持久/有效状态。 */
export const OfferStateDtoSchema = v.picklist([
  "pending",
  "accepted",
  "rejected",
  "withdrawn",
  "expired",
  "cancelled",
]);
/** 砍价状态。 */
export type OfferStateDto = v.InferOutput<typeof OfferStateDtoSchema>;

/** 砍价被系统自动取消的原因。 */
export const OfferCancelReasonDtoSchema = v.picklist([
  "listing_sold",
  "listing_inactive",
  "offers_disabled",
  "price_changed",
]);
/** 砍价自动取消原因。 */
export type OfferCancelReasonDto = v.InferOutput<typeof OfferCancelReasonDtoSchema>;

/** 编辑挂单公开备注与允许砍价开关请求。 */
export interface UpdateListingDetailsRequest {
  command_id: string;
  expected_version: number;
  allow_offers: boolean;
  note?: string | null;
}

/** 编辑挂单公开备注与允许砍价开关请求 schema。 */
export const UpdateListingDetailsRequestSchema = strictStruct({
  command_id: CommandUuidV4Schema,
  expected_version: ListingVersionSchema,
  allow_offers: v.boolean(),
  note: optionalNullable(v.string()),
});

/** 编辑挂单详情成功回执 schema。 */
export const UpdateListingDetailsResponseSchema = v.pipe(
  strictStruct({
    schema_version: v.literal(2),
    operation: v.literal("update_details"),
    disposition: v.picklist(["details_updated", "unchanged"]),
    command_id: ConsignmentUuidSchema,
    listing_id: ConsignmentUuidSchema,
    listing_version: ListingVersionSchema,
    state: ListingStateV2Schema,
    changed: v.boolean(),
    note: requiredNullable(consignmentMultilineTextSchema(500)),
    allow_offers: v.boolean(),
  }),
  v.check(({ disposition, changed }) => (disposition === "details_updated" ? changed : !changed)),
);
/** 编辑挂单详情成功回执。 */
export type UpdateListingDetailsResponse = v.InferOutput<typeof UpdateListingDetailsResponseSchema>;

/** 挂单下的单条公开问答留言 schema。 */
export const ListingCommentDtoSchema = v.pipe(
  strictStruct({
    comment_id: ConsignmentUuidSchema,
    listing_id: ConsignmentUuidSchema,
    thread_id: ConsignmentUuidSchema,
    buyer_user_id: requiredNullable(ConsignmentUuidSchema),
    buyer_name: requiredNullable(consignmentTextSchema(256)),
    buyer_verified: v.boolean(),
    author_user_id: requiredNullable(ConsignmentUuidSchema),
    author_name: requiredNullable(consignmentTextSchema(256)),
    author_verified: v.boolean(),
    author_role: CommentAuthorRoleDtoSchema,
    body: consignmentMultilineTextSchema(500),
    created_at: ConsignmentTimestampSchema,
  }),
  v.check((dto) => {
    if (dto.buyer_verified !== (dto.buyer_user_id !== null)) return false;
    if (dto.buyer_user_id !== null) {
      if (dto.buyer_name === null || dto.buyer_user_id !== dto.thread_id) return false;
    } else if (
      dto.buyer_name !== null &&
      !v.safeParse(consignmentTextSchema(128), dto.buyer_name).success
    ) {
      return false;
    }
    if (dto.author_verified !== (dto.author_user_id !== null)) return false;
    if (dto.author_user_id !== null) {
      if (dto.author_name === null) return false;
      if (dto.author_role === "buyer") {
        return dto.buyer_user_id !== null && dto.author_user_id === dto.buyer_user_id;
      }
      return true;
    }
    return (
      dto.author_role === "buyer" &&
      dto.buyer_user_id === null &&
      dto.author_name === dto.buyer_name
    );
  }),
);
/** 单条留言。 */
export type ListingCommentDto = v.InferOutput<typeof ListingCommentDtoSchema>;

/** 指定挂单对当前查看方可见的留言列表 schema。 */
export const ListingCommentsResponseSchema = strictStruct({
  listing_id: ConsignmentUuidSchema,
  comments: v.array(ListingCommentDtoSchema),
});
/** 留言列表响应。 */
export type ListingCommentsResponse = v.InferOutput<typeof ListingCommentsResponseSchema>;

/** 发送挂单留言或卖家回复请求。 */
export interface CreateCommentRequest {
  command_id: string;
  body: string;
  target_thread_id?: string | null;
  guest_name?: string | null;
}

/** 发送挂单留言或卖家回复请求 schema。 */
export const CreateCommentRequestSchema = strictStruct({
  command_id: CommandUuidV4Schema,
  body: v.string(),
  target_thread_id: optionalNullable(ConsignmentUuidSchema),
  guest_name: optionalNullable(v.string()),
});

/** 创建留言成功回执 schema。 */
export const CreateCommentResponseSchema = v.pipe(
  strictStruct({
    schema_version: v.literal(2),
    operation: v.literal("create_comment"),
    disposition: v.literal("comment_created"),
    command_id: ConsignmentUuidSchema,
    listing_id: ConsignmentUuidSchema,
    comment_id: ConsignmentUuidSchema,
    thread_id: ConsignmentUuidSchema,
    buyer_user_id: requiredNullable(ConsignmentUuidSchema),
    author_role: CommentAuthorRoleDtoSchema,
    created_at: ConsignmentTimestampSchema,
  }),
  v.check((dto) => dto.buyer_user_id === null || dto.buyer_user_id === dto.thread_id),
);
/** 创建留言成功回执。 */
export type CreateCommentResponse = v.InferOutput<typeof CreateCommentResponseSchema>;

/** 读侧展示的一条砍价记录 schema。 */
export const ListingOfferDtoSchema = v.pipe(
  strictStruct({
    offer_id: ConsignmentUuidSchema,
    listing_id: ConsignmentUuidSchema,
    world_id: ListingWorldSchema,
    external_equipment_id: ExternalEquipmentIdSchema,
    equipment_name: consignmentTextSchema(512),
    listing_mode: ListingModeSchema,
    listing_price: ListingPriceSchema,
    buyer_user_id: ConsignmentUuidSchema,
    buyer_name: consignmentTextSchema(256),
    seller_user_id: ConsignmentUuidSchema,
    seller_name: consignmentTextSchema(256),
    offered_price: ListingPriceSchema,
    note: requiredNullable(consignmentMultilineTextSchema(500)),
    state: OfferStateDtoSchema,
    decision_note: requiredNullable(consignmentMultilineTextSchema(300)),
    cancel_reason: requiredNullable(OfferCancelReasonDtoSchema),
    contract_id: requiredNullable(ConsignmentUuidSchema),
    expires_at: ConsignmentTimestampSchema,
    created_at: ConsignmentTimestampSchema,
    decided_at: optionalNullable(ConsignmentTimestampSchema),
  }),
  v.check((offer) => offer.buyer_user_id !== offer.seller_user_id),
);
/** 单条砍价记录。 */
export type ListingOfferDto = v.InferOutput<typeof ListingOfferDtoSchema>;

/** 挂单下对当前用户可见的砍价列表 schema。 */
export const ListingOffersResponseSchema = strictStruct({
  listing_id: ConsignmentUuidSchema,
  offers: v.array(ListingOfferDtoSchema),
});
/** 挂单砍价列表响应。 */
export type ListingOffersResponse = v.InferOutput<typeof ListingOffersResponseSchema>;

/** 本人“我的砍价”页的双视角列表 schema。 */
export const MyOffersResponseSchema = strictStruct({
  received: v.array(ListingOfferDtoSchema),
  sent: v.array(ListingOfferDtoSchema),
});
/** 我的砍价双视角响应。 */
export type MyOffersResponse = v.InferOutput<typeof MyOffersResponseSchema>;

/** 买家发起砍价请求。 */
export interface CreateOfferRequest {
  command_id: string;
  offered_price: number;
  note?: string | null;
}

/** 买家发起砍价请求 schema。 */
export const CreateOfferRequestSchema = strictStruct({
  command_id: CommandUuidV4Schema,
  offered_price: ListingPriceSchema,
  note: optionalNullable(v.string()),
});

/** 发起砍价成功回执 schema。 */
export const CreateOfferResponseSchema = strictStruct({
  schema_version: v.literal(2),
  operation: v.literal("create_offer"),
  disposition: v.literal("offer_created"),
  command_id: ConsignmentUuidSchema,
  listing_id: ConsignmentUuidSchema,
  offer_id: ConsignmentUuidSchema,
  offered_price: ListingPriceSchema,
  expires_at: ConsignmentTimestampSchema,
});
/** 发起砍价成功回执。 */
export type CreateOfferResponse = v.InferOutput<typeof CreateOfferResponseSchema>;

/** 买家撤回或卖家同意砍价请求。 */
export interface OfferActionRequest {
  command_id: string;
}

/** 买家撤回或卖家同意砍价请求 schema。 */
export const OfferActionRequestSchema = strictStruct({
  command_id: CommandUuidV4Schema,
});

/** 卖家拒绝砍价请求。 */
export interface RejectOfferRequest {
  command_id: string;
  decision_note?: string | null;
}

/** 卖家拒绝砍价请求 schema。 */
export const RejectOfferRequestSchema = strictStruct({
  command_id: CommandUuidV4Schema,
  decision_note: optionalNullable(v.string()),
});

/** 撤回或拒绝砍价成功回执 schema。 */
export const OfferTransitionResponseSchema = v.pipe(
  strictStruct({
    schema_version: v.literal(2),
    operation: v.picklist(["withdraw_offer", "reject_offer"]),
    disposition: v.picklist(["offer_withdrawn", "offer_rejected"]),
    command_id: ConsignmentUuidSchema,
    offer_id: ConsignmentUuidSchema,
    listing_id: ConsignmentUuidSchema,
    state: OfferStateDtoSchema,
  }),
  v.check(
    ({ operation, disposition, state }) =>
      (operation === "withdraw_offer" &&
        disposition === "offer_withdrawn" &&
        state === "withdrawn") ||
      (operation === "reject_offer" && disposition === "offer_rejected" && state === "rejected"),
  ),
);
/** 撤回或拒绝砍价成功回执。 */
export type OfferTransitionResponse = v.InferOutput<typeof OfferTransitionResponseSchema>;

/** 同意寄售砍价成功回执（同事务建 `Sale` 合同并进入 `sale_pending`）schema。 */
export const AcceptConsignedOfferResponseSchema = strictStruct({
  schema_version: v.literal(2),
  operation: v.literal("accept_offer"),
  disposition: v.literal("offer_accepted"),
  command_id: ConsignmentUuidSchema,
  offer_id: ConsignmentUuidSchema,
  listing_id: ConsignmentUuidSchema,
  listing_version: ListingVersionSchema,
  state: v.literal("sale_pending"),
  contract_id: ConsignmentUuidSchema,
  contract_version: OrderVersionV2Schema,
  equipment_id: ConsignmentUuidSchema,
  world: ListingWorldSchema,
  price: ListingPriceSchema,
  order_state: OrderStateV2Schema,
});
/** 同意寄售砍价回执。 */
export type AcceptConsignedOfferResponse = v.InferOutput<typeof AcceptConsignedOfferResponseSchema>;

/** 同意非寄售砍价成功回执 schema。 */
export const AcceptDirectOfferResponseSchema = strictStruct({
  schema_version: v.literal(2),
  operation: v.literal("accept_offer"),
  disposition: v.literal("offer_accepted_direct"),
  command_id: ConsignmentUuidSchema,
  offer_id: ConsignmentUuidSchema,
  listing_id: ConsignmentUuidSchema,
  state: v.literal("accepted"),
  offered_price: ListingPriceSchema,
});
/** 同意非寄售砍价回执。 */
export type AcceptDirectOfferResponse = v.InferOutput<typeof AcceptDirectOfferResponseSchema>;

/** `POST /api/v2/consignment/offers/{offer_id}/accept` 的 `data` schema。 */
export const AcceptOfferResponseSchema = v.union([
  AcceptConsignedOfferResponseSchema,
  AcceptDirectOfferResponseSchema,
]);
/** 同意砍价回执联合。 */
export type AcceptOfferResponse = v.InferOutput<typeof AcceptOfferResponseSchema>;
