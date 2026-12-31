// 寄售备注、留言、砍价与个人 MM 通知偏好 API 客户端的边界与回执核对测试。

import { expect, test } from "bun:test";
import { envelopeText } from "@auction/web-shared/testing/envelope-fixture";

import { ALICE, expectedUser } from "../surface/consignment/private-fixture";
import { fakeFetch, LISTING_A, LISTING_B, response } from "../surface/consignment/read-fixture";
import {
  acceptListingOffer,
  createListingComment,
  createListingOffer,
  fetchConsignmentNotificationPreference,
  fetchListingComments,
  fetchListingOffers,
  fetchMyOffers,
  interactionWriteRejected,
  rejectListingOffer,
  updateConsignmentNotificationPreference,
  updateListingDetails,
  withdrawListingOffer,
} from "./consignment-interaction";
import {
  CONSIGNMENT_NOTE_MAX_BYTES,
  CONSIGNMENT_REJECT_NOTE_MAX_BYTES,
  normalizeCommentGuestName,
  normalizeSafeNote,
} from "./consignment-note";

const COMMAND_ID = "00000000-0000-4000-8000-000000000701";
const OFFER_ID = "00000000-0000-4000-8000-000000000702";
const COMMENT_ID = "00000000-0000-4000-8000-000000000703";
const CONTRACT_ID = "00000000-0000-4000-8000-000000000704";
const TS = "2026-12-06T00:00:00Z";
const SIGNAL = () => new AbortController().signal;

test("normalizeSafeNote 允许换行并拦截超长、控制符与装备凭据片段", () => {
  expect(normalizeSafeNote("  ")).toEqual({ ok: true, value: null });
  expect(normalizeSafeNote(" 可小刀\n现货 ")).toEqual({ ok: true, value: "可小刀\n现货" });
  expect(normalizeSafeNote("字".repeat(167))).toEqual({ ok: false });
  expect(normalizeSafeNote("a".repeat(301), CONSIGNMENT_REJECT_NOTE_MAX_BYTES)).toEqual({
    ok: false,
  });
  expect(normalizeSafeNote("带有\r换行")).toEqual({ ok: false });
  expect(normalizeSafeNote("https://hentaiverse.org/equip/1/0123456789")).toEqual({ ok: false });
  expect(normalizeSafeNote("/equip?eid=1")).toEqual({ ok: false });
  expect(normalizeSafeNote("secret key=abc")).toEqual({ ok: false });
  expect(normalizeSafeNote(`C1-${"a".repeat(43)}`)).toEqual({ ok: false });

  expect(normalizeSafeNote("详见 https://example.invalid 说明")).toEqual({
    ok: true,
    value: "详见 https://example.invalid 说明",
  });
  expect(normalizeSafeNote(`c1-${"a".repeat(20)}`)).toEqual({ ok: false });
  const shortCode = `C1-${"a".repeat(19)}`;
  expect(normalizeSafeNote(shortCode)).toEqual({ ok: true, value: shortCode });

  expect(normalizeCommentGuestName("   ")).toEqual({ ok: true, value: null });
  expect(normalizeCommentGuestName(" Guest_01 ")).toEqual({ ok: true, value: "Guest_01" });
  expect(normalizeCommentGuestName("Guest\nOne")).toEqual({ ok: false });
  expect(normalizeCommentGuestName("a".repeat(129))).toEqual({ ok: false });
  expect(normalizeCommentGuestName("https://hentaiverse.org/equip/1/0123456789")).toEqual({
    ok: false,
  });
});

test("详情编辑、留言与通知偏好读写验证路径与回执身份", async () => {
  const transport = fakeFetch(({ url, init }) => {
    if (url.pathname === `/api/v2/consignment/listings/${LISTING_A}/details`) {
      expect(init?.method).toBe("PATCH");
      return response({
        schema_version: 2,
        operation: "update_details",
        disposition: "details_updated",
        command_id: COMMAND_ID,
        listing_id: LISTING_B,
        listing_version: 2,
        state: "available",
        changed: true,
        note: "可小刀",
        allow_offers: true,
      });
    }
    if (url.pathname === `/api/v2/consignment/listings/${LISTING_A}/comments`) {
      if (init?.method === "POST") {
        return new Response(
          envelopeText(
            {
              schema_version: 2,
              operation: "create_comment",
              disposition: "comment_created",
              command_id: COMMAND_ID,
              listing_id: LISTING_A,
              comment_id: COMMENT_ID,
              thread_id: ALICE.user_id,
              buyer_user_id: ALICE.user_id,
              author_role: "buyer",
              created_at: TS,
            },
            "created",
            "ok",
          ),
          { status: 201, headers: { "content-type": "application/json" } },
        );
      }
      return response({ listing_id: LISTING_A, comments: [] });
    }
    if (url.pathname === "/api/v2/me/consignment/notification-preference") {
      return response({
        global_enabled: false,
        offers: init?.method === "PUT",
        comments: false,
        sales: false,
        version: init?.method === "PUT" ? 2 : 1,
      });
    }
    return response(null);
  });

  // 挂单 ID 不匹配判 invalid_response
  const mismatched = await updateListingDetails(
    ALICE.user_id,
    LISTING_A,
    { command_id: COMMAND_ID, expected_version: 1, allow_offers: true, note: "可小刀" },
    SIGNAL(),
  );
  expect(mismatched).toEqual({ ok: false, error: { status: 200, code: "invalid_response" } });

  const comments = await fetchListingComments(ALICE.user_id, LISTING_A, SIGNAL());
  expect(comments.ok).toBe(true);

  const created = await createListingComment(
    ALICE.user_id,
    LISTING_A,
    { command_id: COMMAND_ID, body: " 请问还在吗 ", target_thread_id: null },
    SIGNAL(),
  );
  expect(created.ok).toBe(true);
  const sentRequest = transport.requests[0];
  expect(sentRequest ? expectedUser(sentRequest) : null).toBe(ALICE.user_id);

  // 已登录用户不允许传入 guest_name。
  const signedGuestRejected = await createListingComment(
    ALICE.user_id,
    LISTING_A,
    { command_id: COMMAND_ID, body: "hello", guest_name: "Guest" },
    SIGNAL(),
  );
  expect(signedGuestRejected).toEqual({
    ok: false,
    error: { status: 400, code: "invalid_listing_request" },
  });

  const pref = await fetchConsignmentNotificationPreference(ALICE.user_id, SIGNAL());
  expect(pref.ok).toBe(true);
  const updatedPref = await updateConsignmentNotificationPreference(
    ALICE.user_id,
    { command_id: COMMAND_ID, expected_version: 1, offers: true, comments: false, sales: false },
    SIGNAL(),
  );
  expect(updatedPref.ok && updatedPref.value.version).toBe(2);
});

test("未登录访客留言读写使用 credentials: omit 且校验可选称呼", async () => {
  const transport = fakeFetch(({ url, init }) => {
    if (url.pathname === `/api/v2/consignment/listings/${LISTING_A}/comments`) {
      if (init?.method === "POST") {
        return new Response(
          envelopeText(
            {
              schema_version: 2,
              operation: "create_comment",
              disposition: "comment_created",
              command_id: COMMAND_ID,
              listing_id: LISTING_A,
              comment_id: COMMENT_ID,
              thread_id: COMMENT_ID,
              buyer_user_id: null,
              author_role: "buyer",
              created_at: TS,
            },
            "created",
            "ok",
          ),
          { status: 201, headers: { "content-type": "application/json" } },
        );
      }
      return response({ listing_id: LISTING_A, comments: [] });
    }
    return response(null);
  });

  const loaded = await fetchListingComments(null, LISTING_A, SIGNAL());
  expect(loaded.ok).toBe(true);
  expect(transport.requests[0]?.init?.credentials).toBe("omit");
  expect(expectedUser(transport.requests[0])).toBeNull();

  const guestSent = await createListingComment(
    null,
    LISTING_A,
    { command_id: COMMAND_ID, body: " 请问还有货吗 ", guest_name: " VisitorOne " },
    SIGNAL(),
  );
  expect(guestSent.ok && guestSent.value.buyer_user_id === null).toBe(true);
  const postReq = transport.requests[1];
  expect(postReq?.init?.credentials).toBe("omit");
  expect(expectedUser(postReq)).toBeNull();
  expect(JSON.parse(String(postReq?.init?.body))).toEqual({
    command_id: COMMAND_ID,
    body: "请问还有货吗",
    target_thread_id: null,
    guest_name: "VisitorOne",
  });

  expect(CONSIGNMENT_NOTE_MAX_BYTES).toBe(500);
});

test("砍价读取与创建/撤回/拒绝/同意回执校验 integerPaths 与拒绝口径", async () => {
  const offerRow = {
    offer_id: OFFER_ID,
    listing_id: LISTING_A,
    world_id: "main",
    external_equipment_id: "42",
    equipment_name: "Fake Oak Staff",
    listing_mode: "consigned",
    listing_price: 1000,
    buyer_user_id: ALICE.user_id,
    buyer_name: "Alice",
    seller_user_id: "00000000-0000-4000-8000-000000000009",
    seller_name: "Bob",
    offered_price: 900,
    note: null,
    state: "pending",
    decision_note: null,
    cancel_reason: null,
    contract_id: null,
    expires_at: TS,
    created_at: TS,
    decided_at: null,
  };
  fakeFetch(({ url, init }) => {
    if (url.pathname === `/api/v2/consignment/listings/${LISTING_A}/offers`) {
      if (init?.method === "POST") {
        return new Response(
          envelopeText(
            {
              schema_version: 2,
              operation: "create_offer",
              disposition: "offer_created",
              command_id: COMMAND_ID,
              listing_id: LISTING_A,
              offer_id: OFFER_ID,
              offered_price: 900,
              expires_at: TS,
            },
            "created",
            "ok",
          ),
          { status: 201, headers: { "content-type": "application/json" } },
        );
      }
      return response({ listing_id: LISTING_A, offers: [offerRow] });
    }
    if (url.pathname === "/api/v2/me/consignment/offers") {
      return response({ received: [], sent: [offerRow] });
    }
    if (url.pathname === `/api/v2/consignment/offers/${OFFER_ID}/withdraw`) {
      return response({
        schema_version: 2,
        operation: "withdraw_offer",
        disposition: "offer_withdrawn",
        command_id: COMMAND_ID,
        offer_id: OFFER_ID,
        listing_id: LISTING_A,
        state: "withdrawn",
      });
    }
    if (url.pathname === `/api/v2/consignment/offers/${OFFER_ID}/reject`) {
      return response({
        schema_version: 2,
        operation: "reject_offer",
        disposition: "offer_rejected",
        command_id: COMMAND_ID,
        offer_id: OFFER_ID,
        listing_id: LISTING_A,
        state: "rejected",
      });
    }
    if (url.pathname === `/api/v2/consignment/offers/${OFFER_ID}/accept`) {
      return response({
        schema_version: 2,
        operation: "accept_offer",
        disposition: "offer_accepted",
        command_id: COMMAND_ID,
        offer_id: OFFER_ID,
        listing_id: LISTING_A,
        listing_version: 4,
        state: "sale_pending",
        contract_id: CONTRACT_ID,
        contract_version: 1,
        equipment_id: LISTING_B,
        world: "main",
        price: 900,
        order_state: "awaiting_payment",
      });
    }
    return response(null);
  });

  expect((await fetchListingOffers(ALICE.user_id, LISTING_A, SIGNAL())).ok).toBe(true);
  expect((await fetchMyOffers(ALICE.user_id, SIGNAL())).ok).toBe(true);
  expect(
    (
      await createListingOffer(
        ALICE.user_id,
        LISTING_A,
        { command_id: COMMAND_ID, offered_price: 900, note: "诚心收" },
        SIGNAL(),
      )
    ).ok,
  ).toBe(true);
  expect(
    (await withdrawListingOffer(ALICE.user_id, OFFER_ID, { command_id: COMMAND_ID }, SIGNAL())).ok,
  ).toBe(true);
  expect(
    (
      await rejectListingOffer(
        ALICE.user_id,
        OFFER_ID,
        { command_id: COMMAND_ID, decision_note: "不议价" },
        SIGNAL(),
      )
    ).ok,
  ).toBe(true);
  const accepted = await acceptListingOffer(
    ALICE.user_id,
    OFFER_ID,
    { command_id: COMMAND_ID },
    SIGNAL(),
  );
  expect(accepted.ok && accepted.value.disposition === "offer_accepted").toBe(true);
});

test("重放互动命令时，只有账本给出的拒绝能结案，守卫与限流拒绝保留原命令", () => {
  for (const replay of [false, true]) {
    for (const error of [
      { status: 409, code: "offers_disabled" },
      { status: 404, code: "consignment_disabled" },
      { status: 503, code: "funding_unavailable" },
    ]) {
      expect(interactionWriteRejected(error, replay)).toBe(true);
    }
    expect(interactionWriteRejected({ status: 503, code: "consignment_unavailable" }, replay)).toBe(
      false,
    );
  }
  for (const error of [
    { status: 429, code: "rate_limited" },
    { status: 401, code: "unauthenticated" },
    { status: 403, code: "origin_forbidden" },
    { status: 409, code: "session_changed" },
    { status: 400, code: "invalid_listing_request" },
  ]) {
    expect(interactionWriteRejected(error, false)).toBe(true);
    expect(interactionWriteRejected(error, true)).toBe(false);
  }
});
