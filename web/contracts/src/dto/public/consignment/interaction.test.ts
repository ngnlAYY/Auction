// 寄售备注、留言、砍价与个人 MM 通知偏好契约的解码与拒绝测试。

import { describe, expect, test } from "bun:test";

import * as v from "valibot";

import {
  AcceptOfferResponseSchema,
  ConsignmentNotificationPreferenceResponseSchema,
  CreateCommentRequestSchema,
  CreateCommentResponseSchema,
  CreateOfferRequestSchema,
  CreateOfferResponseSchema,
  ListingCommentsResponseSchema,
  ListingOffersResponseSchema,
  MyOffersResponseSchema,
  OfferTransitionResponseSchema,
  RejectOfferRequestSchema,
  UpdateConsignmentNotificationPreferenceRequestSchema,
  UpdateListingDetailsRequestSchema,
  UpdateListingDetailsResponseSchema,
} from "./index";
import { OwnedCommandReceiptV2Schema } from "./receipt-v2";

const UUID_1 = "11111111-1111-4111-8111-111111111111";
const UUID_2 = "22222222-2222-4222-8222-222222222222";
const UUID_3 = "33333333-3333-4333-8333-333333333333";
const UUID_4 = "44444444-4444-4444-8444-444444444444";
const UUID_5 = "55555555-5555-4555-8555-555555555555";
const TS = "2026-12-06T00:00:00Z";

describe("consignment interaction contracts", () => {
  test("接受详情编辑、留言与砍价请求与回执", () => {
    expect(
      v.parse(UpdateListingDetailsRequestSchema, {
        command_id: UUID_1,
        expected_version: 2,
        allow_offers: true,
        note: "可小刀\n现货直发",
      }),
    ).toEqual({
      command_id: UUID_1,
      expected_version: 2,
      allow_offers: true,
      note: "可小刀\n现货直发",
    });

    const detailsReceipt = v.parse(UpdateListingDetailsResponseSchema, {
      schema_version: 2,
      operation: "update_details",
      disposition: "details_updated",
      command_id: UUID_1,
      listing_id: UUID_2,
      listing_version: 3,
      state: "available",
      changed: true,
      note: "可小刀\n现货直发",
      allow_offers: true,
    });
    expect(v.parse(OwnedCommandReceiptV2Schema, detailsReceipt)).toEqual(detailsReceipt);

    expect(
      v.parse(CreateCommentRequestSchema, {
        command_id: UUID_1,
        body: "请问还能优惠吗？",
        target_thread_id: null,
        guest_name: "VisitorOne",
      }),
    ).toEqual({
      command_id: UUID_1,
      body: "请问还能优惠吗？",
      target_thread_id: null,
      guest_name: "VisitorOne",
    });

    const commentReceipt = v.parse(CreateCommentResponseSchema, {
      schema_version: 2,
      operation: "create_comment",
      disposition: "comment_created",
      command_id: UUID_1,
      listing_id: UUID_2,
      comment_id: UUID_3,
      thread_id: UUID_4,
      buyer_user_id: UUID_4,
      author_role: "buyer",
      created_at: TS,
    });
    expect(v.parse(OwnedCommandReceiptV2Schema, commentReceipt)).toEqual(commentReceipt);

    const guestCommentReceipt = v.parse(CreateCommentResponseSchema, {
      schema_version: 2,
      operation: "create_comment",
      disposition: "comment_created",
      command_id: UUID_1,
      listing_id: UUID_2,
      comment_id: UUID_3,
      thread_id: UUID_3,
      buyer_user_id: null,
      author_role: "buyer",
      created_at: TS,
    });
    expect(v.parse(OwnedCommandReceiptV2Schema, guestCommentReceipt)).toEqual(guestCommentReceipt);

    expect(
      v.parse(ListingCommentsResponseSchema, {
        listing_id: UUID_2,
        comments: [
          {
            comment_id: UUID_3,
            listing_id: UUID_2,
            thread_id: UUID_4,
            buyer_user_id: UUID_4,
            buyer_name: "Alice",
            buyer_verified: true,
            author_user_id: UUID_4,
            author_name: "Alice",
            author_verified: true,
            author_role: "buyer",
            body: "请问还能优惠吗？",
            created_at: TS,
          },
          {
            comment_id: UUID_5,
            listing_id: UUID_2,
            thread_id: UUID_5,
            buyer_user_id: null,
            buyer_name: null,
            buyer_verified: false,
            author_user_id: null,
            author_name: null,
            author_verified: false,
            author_role: "buyer",
            body: "匿名访客咨询",
            created_at: TS,
          },
        ],
      }).comments,
    ).toHaveLength(2);
  });

  test("接受砍价请求、双视角列表与同意/拒绝/撤回回执", () => {
    expect(
      v.parse(CreateOfferRequestSchema, {
        command_id: UUID_1,
        offered_price: 9000,
        note: "诚心收",
      }).offered_price,
    ).toBe(9000);

    const createOfferReceipt = v.parse(CreateOfferResponseSchema, {
      schema_version: 2,
      operation: "create_offer",
      disposition: "offer_created",
      command_id: UUID_1,
      listing_id: UUID_2,
      offer_id: UUID_3,
      offered_price: 9000,
      expires_at: TS,
    });
    expect(v.parse(OwnedCommandReceiptV2Schema, createOfferReceipt)).toEqual(createOfferReceipt);

    const offer = {
      offer_id: UUID_3,
      listing_id: UUID_2,
      world_id: "main",
      external_equipment_id: "123456",
      equipment_name: "Peerless Oak Staff of the Hawk",
      listing_mode: "consigned",
      listing_price: 10000,
      buyer_user_id: UUID_4,
      buyer_name: "Buyer",
      seller_user_id: UUID_5,
      seller_name: "Seller",
      offered_price: 9000,
      note: "诚心收",
      state: "pending",
      decision_note: null,
      cancel_reason: null,
      contract_id: null,
      expires_at: TS,
      created_at: TS,
      decided_at: null,
    } as const;

    expect(
      v.parse(ListingOffersResponseSchema, {
        listing_id: UUID_2,
        offers: [offer],
      }).offers,
    ).toHaveLength(1);
    expect(
      v.parse(MyOffersResponseSchema, {
        received: [offer],
        sent: [],
      }).received,
    ).toHaveLength(1);

    expect(
      v.parse(RejectOfferRequestSchema, {
        command_id: UUID_1,
        decision_note: "最低 9500",
      }).decision_note,
    ).toBe("最低 9500");

    expect(
      v.parse(OfferTransitionResponseSchema, {
        schema_version: 2,
        operation: "reject_offer",
        disposition: "offer_rejected",
        command_id: UUID_1,
        offer_id: UUID_3,
        listing_id: UUID_2,
        state: "rejected",
      }).state,
    ).toBe("rejected");

    expect(
      v.parse(AcceptOfferResponseSchema, {
        schema_version: 2,
        operation: "accept_offer",
        disposition: "offer_accepted_direct",
        command_id: UUID_1,
        offer_id: UUID_3,
        listing_id: UUID_2,
        state: "accepted",
        offered_price: 9000,
      }).disposition,
    ).toBe("offer_accepted_direct");
  });

  test("接受个人 MM 通知偏好读与写请求", () => {
    expect(
      v.parse(ConsignmentNotificationPreferenceResponseSchema, {
        global_enabled: false,
        offers: true,
        comments: false,
        sales: true,
        version: 4,
      }).version,
    ).toBe(4);

    expect(
      v.parse(UpdateConsignmentNotificationPreferenceRequestSchema, {
        command_id: UUID_1,
        expected_version: 4,
        offers: true,
        comments: true,
        sales: false,
      }).expected_version,
    ).toBe(4);
  });

  test("拒绝不合法的多行备注、买卖双方同号与错误回执状态", () => {
    expect(() =>
      v.parse(UpdateListingDetailsResponseSchema, {
        schema_version: 2,
        operation: "update_details",
        disposition: "details_updated",
        command_id: UUID_1,
        listing_id: UUID_2,
        listing_version: 3,
        state: "available",
        changed: false,
        note: null,
        allow_offers: false,
      }),
    ).toThrow();

    expect(() =>
      v.parse(MyOffersResponseSchema, {
        received: [
          {
            offer_id: UUID_3,
            listing_id: UUID_2,
            world_id: "main",
            external_equipment_id: "123456",
            equipment_name: "Staff",
            listing_mode: "consigned",
            listing_price: 10000,
            buyer_user_id: UUID_4,
            buyer_name: "Same",
            seller_user_id: UUID_4,
            seller_name: "Same",
            offered_price: 9000,
            note: null,
            state: "pending",
            decision_note: null,
            cancel_reason: null,
            contract_id: null,
            expires_at: TS,
            created_at: TS,
            decided_at: null,
          },
        ],
        sent: [],
      }),
    ).toThrow();
  });
});
