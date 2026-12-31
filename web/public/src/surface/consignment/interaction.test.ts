// 寄售备注、允许砍价开关、详情砍价/留言面板、`/consignment/offers` 与个人通知偏好的交互测试。

import { expect, test } from "bun:test";
import { okResponse } from "@auction/web-shared/testing/envelope-fixture";
import { createComponent } from "solid-js";

import { detail } from "./order-fixture";
import {
  ALICE,
  acceptedReceipt,
  DETAIL,
  fill,
  isWrite,
  listing,
  mountPrivate,
  NEW,
  OWNED_PATH,
  receipt,
  requestBody,
  submitRegistration,
} from "./private-fixture";
import {
  controlEvent,
  DOMText,
  failure,
  fakeFetch,
  LISTING_A,
  LISTING_B,
  mountConsignment,
  response,
  STATUS_PATH,
  settle,
  status,
} from "./read-fixture";
import { loadCatalog, loadDetail, loadOffersPanel } from "./render-fixture";

const TS = "2026-12-06T00:00:00Z";
const OFFER_ID = "00000000-0000-4000-8000-000000000801";
const COMMENT_ID = "00000000-0000-4000-8000-000000000802";
const BUYER_ID = "00000000-0000-4000-8000-000000000002";

test("登记页默认开启砍价并随备注一起提交，凭据碎片备注阻止提交", async () => {
  const transport = fakeFetch((request) => {
    const { pathname } = request.url;
    if (pathname === STATUS_PATH) return response(status(true));
    if (isWrite(request)) return acceptedReceipt(receipt(String(requestBody(request).command_id)));
    return response(listing("resolving"));
  });
  const page = await mountPrivate(NEW);
  await settle();
  fill(page, "consigned");
  const textarea = page.find((node) => node.tag === "textarea");
  expect(textarea).not.toBeNull();
  controlEvent(textarea, "onInput", "https://hentaiverse.org/equip/42/0123456789");
  expect(page.button("Submit registration")?.attributes.disabled).toBe(true);
  expect(page.text()).toContain("Note is invalid");

  controlEvent(textarea, "onInput", "可小刀\n现货直发");
  expect(page.button("Submit registration")?.attributes.disabled).toBe(false);
  submitRegistration(page);
  await settle();
  const sent = requestBody(transport.requests.find(isWrite));
  expect(sent.note).toBe("可小刀\n现货直发");
  expect(sent.allow_offers).toBe(true);
});

test("目录列表行显示可砍价徽章与截断备注预览", async () => {
  const { ConsignmentCatalog } = await loadCatalog();
  const base = detail().summary;
  const item = { ...base, allow_offers: true, note: "满配可小刀" };
  fakeFetch(({ url }) =>
    url.pathname === STATUS_PATH
      ? response(status(true))
      : response({ items: [item], total: 1, page: 1, page_size: 10 }),
  );
  const page = await mountConsignment("/consignment", () =>
    createComponent(ConsignmentCatalog, {}),
  );
  await settle();
  const row = page.find((node) => node.tag === "tr" && DOMText(node).includes(base.name));
  expect(row).not.toBeNull();
  expect(DOMText(row)).toContain("Offers open");
  expect(DOMText(row)).toContain("满配可小刀");
});

test("本人详情可编辑备注与砍价开关，并展开砍价与留言区回复买家", async () => {
  let note: string | null = null;
  let allowOffers = false;
  let version = 3;
  const transport = fakeFetch((request) => {
    const { pathname } = request.url;
    if (pathname === `${OWNED_PATH}/${LISTING_A}`) {
      return response(
        listing("available", {
          version,
          note,
          allow_offers: allowOffers,
          allowed_actions: ["reprice", "update_details", "withdraw"],
        }),
      );
    }
    if (pathname === `/api/v2/consignment/listings/${LISTING_A}/details`) {
      const body = requestBody(request);
      note = typeof body.note === "string" ? body.note : null;
      allowOffers = Boolean(body.allow_offers);
      version += 1;
      return response({
        schema_version: 2,
        operation: "update_details",
        disposition: "details_updated",
        command_id: body.command_id,
        listing_id: LISTING_A,
        listing_version: version,
        state: "available",
        changed: true,
        note,
        allow_offers: allowOffers,
      });
    }
    if (pathname === `/api/v2/consignment/listings/${LISTING_A}/offers`) {
      return response({
        listing_id: LISTING_A,
        offers: [
          {
            offer_id: OFFER_ID,
            listing_id: LISTING_A,
            world_id: "main",
            external_equipment_id: "42",
            equipment_name: "Fake Oak Staff",
            listing_mode: "consigned",
            listing_price: 101,
            buyer_user_id: BUYER_ID,
            buyer_name: "Buyer",
            seller_user_id: ALICE.user_id,
            seller_name: "Alice",
            offered_price: 90,
            note: "诚心要",
            state: "pending",
            decision_note: null,
            cancel_reason: null,
            contract_id: null,
            expires_at: TS,
            created_at: TS,
            decided_at: null,
          },
        ],
      });
    }
    if (pathname === `/api/v2/consignment/listings/${LISTING_A}/comments`) {
      if (request.init?.method === "POST") {
        const body = requestBody(request);
        expect(body.target_thread_id).toBe(BUYER_ID);
        return okResponse(
          {
            schema_version: 2,
            operation: "create_comment",
            disposition: "comment_created",
            command_id: body.command_id,
            listing_id: LISTING_A,
            comment_id: COMMENT_ID,
            thread_id: BUYER_ID,
            buyer_user_id: BUYER_ID,
            author_role: "seller",
            created_at: TS,
          },
          { status: 201, code: "created", message: "ok" },
        );
      }
      return response({
        listing_id: LISTING_A,
        comments: [
          {
            comment_id: COMMENT_ID,
            listing_id: LISTING_A,
            thread_id: BUYER_ID,
            buyer_user_id: BUYER_ID,
            buyer_name: "Buyer",
            buyer_verified: true,
            author_user_id: BUYER_ID,
            author_name: "Buyer",
            author_verified: true,
            author_role: "buyer",
            body: "最低多少出？",
            created_at: TS,
          },
        ],
      });
    }
    return response(null);
  });

  const page = await mountPrivate(DETAIL);
  await settle();
  controlEvent(page.button("Edit note & offer setting"), "onClick");
  const editArea = page.find((node) => node.tag === "textarea");
  controlEvent(editArea, "onInput", "可议价");
  controlEvent(page.input("checkbox"), "onChange", true);
  controlEvent(page.form("Save details"), "onSubmit");
  await settle();
  expect(page.text()).toContain("可议价");
  expect(page.text()).toContain("Allowed");

  controlEvent(page.button("Offers & public Q&A"), "onClick");
  await settle();
  expect(page.text()).toContain("诚心要");
  expect(page.text()).toContain("最低多少出？");
  const replyBox = page.find((node) => node.tag === "textarea");
  controlEvent(replyBox, "onInput", "95c 可出");
  controlEvent(page.form("Send reply"), "onSubmit");
  await settle();
  expect(
    transport.requests.some(
      ({ url, init }) =>
        url.pathname === `/api/v2/consignment/listings/${LISTING_A}/comments` &&
        init?.method === "POST",
    ),
  ).toBe(true);
});

test("/consignment/offers 展示我的砍价与保存 MM 通知开关", async () => {
  let savedPref = {
    global_enabled: false,
    offers: false,
    comments: false,
    sales: false,
    version: 1,
  };
  fakeFetch((request) => {
    const { pathname } = request.url;
    if (pathname === "/api/v2/me/consignment/offers") {
      return response({
        received: [],
        sent: [
          {
            offer_id: OFFER_ID,
            listing_id: LISTING_B,
            world_id: "main",
            external_equipment_id: "43",
            equipment_name: "Fake Iron Shield",
            listing_mode: "direct",
            listing_price: 500,
            buyer_user_id: ALICE.user_id,
            buyer_name: "Alice",
            seller_user_id: BUYER_ID,
            seller_name: "Bob",
            offered_price: 420,
            note: "求带走",
            state: "pending",
            decision_note: null,
            cancel_reason: null,
            contract_id: null,
            expires_at: TS,
            created_at: TS,
            decided_at: null,
          },
        ],
      });
    }
    if (pathname === "/api/v2/me/consignment/notification-preference") {
      if (request.init?.method === "PUT") {
        const body = requestBody(request);
        savedPref = {
          global_enabled: false,
          offers: Boolean(body.offers),
          comments: Boolean(body.comments),
          sales: Boolean(body.sales),
          version: savedPref.version + 1,
        };
      }
      return response(savedPref);
    }
    return response(null);
  });

  const page = await mountPrivate("/consignment/offers");
  await settle();
  await settle();
  expect(page.text()).toContain("Fake Iron Shield");
  expect(page.text()).toContain("求带走");
  expect(page.text()).toContain("disabled by admins");

  const offersCheck = page.find((node) => node.attributes.id === "mm-notify-offers");
  controlEvent(offersCheck, "onChange", true);
  controlEvent(page.form("Save notification settings"), "onSubmit");
  await settle();
  expect(savedPref.offers).toBe(true);
  expect(savedPref.version).toBe(2);
  expect(page.text()).toContain("Notification preferences saved.");
  expect(
    DOMText(
      page.find(
        (node) => node.tag === "a" && node.attributes.href === `/consignment/listings/${LISTING_B}`,
      ),
    ),
  ).toBe("Fake Iron Shield");
});

test("未登录访客可在公开详情页查看全部问答并发送匿名或带称呼留言", async () => {
  const { PublicDetail } = await loadDetail();
  const baseDetail = detail();
  const comments: Array<Record<string, unknown>> = [
    {
      comment_id: COMMENT_ID,
      listing_id: LISTING_A,
      thread_id: BUYER_ID,
      buyer_user_id: BUYER_ID,
      buyer_name: "Buyer",
      buyer_verified: true,
      author_user_id: BUYER_ID,
      author_name: "Buyer",
      author_verified: true,
      author_role: "buyer",
      body: "实名买家前置提问",
      created_at: TS,
    },
  ];
  let seq = 1;
  const transport = fakeFetch((request) => {
    const { pathname } = request.url;
    if (pathname === STATUS_PATH) return response(status(true));
    if (pathname === `/api/v2/consignment/listings/${LISTING_A}`) {
      return response({
        ...baseDetail,
        summary: { ...baseDetail.summary, allow_offers: true },
      });
    }
    if (pathname === `/api/v2/consignment/listings/${LISTING_A}/comments`) {
      if (request.init?.method === "POST") {
        expect(request.init.credentials).toBe("omit");
        const body = requestBody(request);
        const guestId = `00000000-0000-4000-8000-00000000090${seq}`;
        seq += 1;
        const guestName = typeof body.guest_name === "string" ? body.guest_name : null;
        comments.push({
          comment_id: guestId,
          listing_id: LISTING_A,
          thread_id: guestId,
          buyer_user_id: null,
          buyer_name: guestName,
          buyer_verified: false,
          author_user_id: null,
          author_name: guestName,
          author_verified: false,
          author_role: "buyer",
          body: String(body.body),
          created_at: TS,
        });
        return okResponse(
          {
            schema_version: 2,
            operation: "create_comment",
            disposition: "comment_created",
            command_id: body.command_id,
            listing_id: LISTING_A,
            comment_id: guestId,
            thread_id: guestId,
            buyer_user_id: null,
            author_role: "buyer",
            created_at: TS,
          },
          { status: 201, code: "created", message: "ok" },
        );
      }
      return response({ listing_id: LISTING_A, comments });
    }
    return response(null);
  });

  const page = await mountConsignment(
    `/consignment/listings/${LISTING_A}`,
    () => createComponent(PublicDetail, { params: { listing_id: LISTING_A }, query: {} }),
    false,
  );
  await settle();
  expect(page.text()).toContain("Sign in to submit price offers on this listing.");
  expect(page.text()).toContain("实名买家前置提问");
  // 留言框的标签是“Message”，不再沿用卖家备注的“Listing note”。
  const commentLabel = page.find(
    (node) => node.tag === "label" && node.attributes.for === `comment-new-${LISTING_A}`,
  );
  expect(DOMText(commentLabel)).toBe("Message");

  const sendForm = () =>
    page.find((node) => node.tag === "form" && DOMText(node).includes("Send message"));
  const commentBox = page.find((node) => node.tag === "textarea");
  controlEvent(commentBox, "onInput", "未填称呼匿名留言");
  controlEvent(sendForm(), "onSubmit");
  await settle();

  const firstPost = transport.requests.find(
    (req) =>
      req.url.pathname === `/api/v2/consignment/listings/${LISTING_A}/comments` &&
      req.init?.method === "POST",
  );
  expect(requestBody(firstPost).guest_name).toBeNull();
  expect(page.text()).toContain("未填称呼匿名留言");
  expect(page.text()).toContain("Anonymous visitor");
  expect(page.text()).toContain("Unverified");

  const guestInput = page.find((node) => node.attributes.id === `comment-guest-${LISTING_A}`);
  expect(guestInput?.attributes["aria-invalid"]).toBe("false");
  expect(guestInput?.attributes["aria-describedby"]).toBeUndefined();
  controlEvent(guestInput, "onInput", "https://hentaiverse.org/equip/42/0123456789");
  const invalidGuestInput = page.find(
    (node) => node.attributes.id === `comment-guest-${LISTING_A}`,
  );
  expect(invalidGuestInput?.attributes["aria-invalid"]).toBe("true");
  expect(invalidGuestInput?.attributes["aria-describedby"]).toBe(
    `comment-guest-${LISTING_A}-error`,
  );

  controlEvent(invalidGuestInput, "onInput", "GuestNick");
  controlEvent(
    page.find((node) => node.tag === "textarea"),
    "onInput",
    "带称呼游客留言",
  );
  controlEvent(sendForm(), "onSubmit");
  await settle();
  expect(page.text()).toContain("GuestNick");
  expect(page.text()).toContain("带称呼游客留言");
});

test("NoteField 超限/非法时更新计数器错误类，OfferPrice 关联提示与错误描述", async () => {
  const { ListingOffersPanel } = await loadOffersPanel();
  fakeFetch((request) => {
    const { pathname } = request.url;
    if (pathname === `/api/v2/consignment/listings/${LISTING_A}/offers`) {
      return response({ listing_id: LISTING_A, offers: [] });
    }
    return response(null);
  });

  const page = await mountConsignment(
    `/consignment/listings/${LISTING_A}`,
    () =>
      createComponent(ListingOffersPanel, {
        userId: ALICE.user_id,
        listingId: LISTING_A,
        listingPrice: 200,
        allowOffers: true,
        canCreateOffer: true,
        isSeller: false,
        canUse: () => true,
        onMutated: () => {},
      }),
    true,
  );
  await settle();
  const offerLabel = page.find(
    (node) => node.tag === "label" && node.attributes.for === `offer-note-${LISTING_A}`,
  );
  expect(DOMText(offerLabel)).toBe("Offer message (optional)");
  const priceInput = () => page.find((node) => node.attributes.id === `offer-price-${LISTING_A}`);
  expect(priceInput()?.attributes["aria-describedby"]).toBe(`offer-price-${LISTING_A}-hint`);
  controlEvent(priceInput(), "onInput", "300");
  expect(priceInput()?.attributes["aria-invalid"]).toBe("true");
  expect(priceInput()?.attributes["aria-describedby"]).toBe(
    `offer-price-${LISTING_A}-hint offer-price-${LISTING_A}-error`,
  );

  const noteArea = page.find((node) => node.attributes.id === `offer-note-${LISTING_A}`);
  controlEvent(noteArea, "onInput", "https://hentaiverse.org/equip/42/0123456789");
  expect(
    page.find((node) =>
      String(node.attributes.class).includes("public-consignment-note__counter--invalid"),
    ),
  ).not.toBeNull();
});

test("拒绝结果未知时撤下说明输入框，资格拒绝按当前账号与对方提示", async () => {
  const { ListingOffersPanel } = await loadOffersPanel();
  let writes = 0;
  fakeFetch((request) => {
    if (isWrite(request)) {
      writes += 1;
      return writes === 1
        ? failure(503, "outcome_unknown")
        : failure(403, "participant_ineligible");
    }
    return response({
      listing_id: LISTING_A,
      offers: [
        {
          offer_id: OFFER_ID,
          listing_id: LISTING_A,
          world_id: "main",
          external_equipment_id: "42",
          equipment_name: "Fake Oak Staff",
          listing_mode: "consigned",
          listing_price: 101,
          buyer_user_id: BUYER_ID,
          buyer_name: "Buyer",
          seller_user_id: ALICE.user_id,
          seller_name: "Alice",
          offered_price: 90,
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
    });
  });
  const page = await mountConsignment(
    `/consignment/listings/${LISTING_A}`,
    () =>
      createComponent(ListingOffersPanel, {
        userId: ALICE.user_id,
        listingId: LISTING_A,
        listingPrice: 101,
        allowOffers: true,
        canCreateOffer: false,
        isSeller: true,
        canUse: () => true,
        onMutated: () => {},
      }),
    true,
  );
  await settle();
  controlEvent(page.button("Reject"), "onClick");
  controlEvent(
    page.find((node) => node.tag === "textarea"),
    "onInput",
    "价格太低",
  );
  controlEvent(page.button("Confirm rejection"), "onClick");
  await settle();
  expect(page.find((node) => node.tag === "textarea")).toBeNull();
  // 状态播报只挂在文案上，重试按钮不在 live region 内。
  expect(page.find((node) => node.tag === "div" && node.attributes.role === "status")).toBeNull();
  controlEvent(page.button("Retry"), "onClick");
  await settle();
  expect(writes).toBe(2);
  expect(page.text()).toContain("You or the other party are not eligible for this action.");
});

test("通知偏好保存后读回新版本前停用表单", async () => {
  const reread = Promise.withResolvers<Response>();
  const saved = {
    global_enabled: false,
    offers: true,
    comments: false,
    sales: false,
    version: 2,
  };
  let written = false;
  fakeFetch((request) => {
    if (request.url.pathname !== "/api/v2/me/consignment/notification-preference") {
      return response({ received: [], sent: [] });
    }
    if (request.init?.method === "PUT") {
      written = true;
      return response(saved);
    }
    return written ? reread.promise : response({ ...saved, offers: false, version: 1 });
  });
  const page = await mountPrivate("/consignment/offers");
  await settle();
  await settle();
  const checkbox = () => page.find((node) => node.attributes.id === "mm-notify-offers");
  controlEvent(checkbox(), "onChange", true);
  controlEvent(page.form("Save notification settings"), "onSubmit");
  await settle();
  expect(checkbox()?.attributes.disabled).toBe(true);
  expect(page.button("Save notification settings")?.attributes.disabled).toBe(true);
  reread.resolve(response(saved));
  await settle();
  expect(checkbox()?.attributes.disabled).toBe(false);
});
