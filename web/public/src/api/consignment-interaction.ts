// 寄售挂单备注编辑、买卖留言、砍价议价与个人 MM 通知偏好的 API 客户端。

import {
  type AcceptOfferResponse,
  AcceptOfferResponseSchema,
  type ConsignmentNotificationPreferenceResponse,
  ConsignmentNotificationPreferenceResponseSchema,
  type CreateCommentRequest,
  CreateCommentRequestSchema,
  type CreateCommentResponse,
  CreateCommentResponseSchema,
  type CreateOfferRequest,
  CreateOfferRequestSchema,
  type CreateOfferResponse,
  CreateOfferResponseSchema,
  type ListingCommentsResponse,
  ListingCommentsResponseSchema,
  type ListingOffersResponse,
  ListingOffersResponseSchema,
  type MyOffersResponse,
  MyOffersResponseSchema,
  type OfferActionRequest,
  OfferActionRequestSchema,
  type OfferTransitionResponse,
  OfferTransitionResponseSchema,
  type RejectOfferRequest,
  RejectOfferRequestSchema,
  type UpdateConsignmentNotificationPreferenceRequest,
  UpdateConsignmentNotificationPreferenceRequestSchema,
  type UpdateListingDetailsRequest,
  UpdateListingDetailsRequestSchema,
  type UpdateListingDetailsResponse,
  UpdateListingDetailsResponseSchema,
} from "@auction/contracts/dto/public/consignment";
import { decode } from "@auction/contracts/wire";
import { transportErrorCode } from "@auction/web-shared/net/transport";
import type { JsonFieldPolicy } from "@auction/web-shared/net/wire";
import { err, ok, type Result } from "@auction/web-shared/result";
import type { GenericSchema } from "valibot";

import { sendRequest } from "./clock";
import { COMMAND_NOT_SENT, commandNotSent } from "./commands";
import {
  CONSIGNMENT_NOTE_MAX_BYTES,
  CONSIGNMENT_REJECT_NOTE_MAX_BYTES,
  normalizeCommentGuestName,
  normalizeSafeNote,
} from "./consignment-note";
import {
  type ConsignmentPrivateError,
  decodePrivateResponse,
  requestPrivateConsignment,
  validConsignmentUuid,
} from "./consignment-private";

const LISTINGS_V2 = "/api/v2/consignment/listings";
const OFFERS_V2 = "/api/v2/consignment/offers";
const MY_OFFERS_V2 = "/api/v2/me/consignment/offers";
const NOTIFICATION_PREF_V2 = "/api/v2/me/consignment/notification-preference";

const OFFER_INTEGERS = [["listing_price"], ["offered_price"]] as const;

const DETAILS_RECEIPT_INTEGERS = [
  ["data", "schema_version"],
  ["data", "listing_version"],
] as const;

const CREATE_OFFER_RECEIPT_INTEGERS = [
  ["data", "schema_version"],
  ["data", "offered_price"],
] as const;

const ACCEPT_OFFER_RECEIPT_INTEGERS = [
  ["data", "schema_version"],
  ["data", "listing_version"],
  ["data", "contract_version"],
  ["data", "price"],
  ["data", "offered_price"],
] as const;

const SCHEMA_VERSION_INTEGERS = [["data", "schema_version"]] as const;
const NOTIFICATION_INTEGERS = [["data", "version"]] as const;

const INTERACTION_REJECTIONS: Readonly<Record<string, number>> = {
  invalid_expected_user_id: 400,
  unauthenticated: 401,
  origin_forbidden: 403,
  body_too_large: 413,
  unsupported_media_type: 415,
  session_changed: 409,
  rate_limited: 429,
  invalid_command_id: 400,
  invalid_listing_id: 400,
  invalid_listing_request: 400,
  invalid_price: 400,
  consignment_disabled: 404,
  listing_not_found: 404,
  offer_not_found: 404,
  participant_ineligible: 403,
  bot_party: 403,
  comment_not_allowed: 403,
  self_offer: 403,
  action_not_allowed: 403,
  command_id_conflict: 409,
  stale_version: 409,
  version_conflict: 409,
  listing_not_active: 409,
  anonymous_listing_unsupported: 409,
  offers_disabled: 409,
  price_not_lower: 409,
  offer_already_open: 409,
  offer_not_pending: 409,
  offer_expired: 409,
  operations_hold: 409,
  custody_unproven: 409,
  season_closed: 409,
  equipment_committed: 409,
};

/** 不变量 1、6：本地未派发或完整错误信封中的已知互动拒绝才允许结束一次写尝试；503 仅当 funding_unavailable 可结案。 */
export function interactionWriteRejected(error: ConsignmentPrivateError): boolean {
  return (
    commandNotSent(error) ||
    INTERACTION_REJECTIONS[error.code] === error.status ||
    (error.status === 503 && error.code === "funding_unavailable")
  );
}

/** 卖家编辑活动挂单的公开备注与允许砍价开关。 */
export async function updateListingDetails(
  userId: string,
  listingId: string,
  command: UpdateListingDetailsRequest,
  signal: AbortSignal,
  onSessionGuardRejected?: () => void,
): Promise<Result<UpdateListingDetailsResponse, ConsignmentPrivateError>> {
  if (!validConsignmentUuid(listingId)) return err({ status: 400, code: "invalid_listing_id" });
  const decoded = decode(UpdateListingDetailsRequestSchema, command);
  if (!decoded.ok) {
    return err({
      status: 400,
      code: validConsignmentUuid(command.command_id)
        ? "invalid_listing_request"
        : "invalid_command_id",
    });
  }
  if (
    typeof decoded.value.note === "string" &&
    !normalizeSafeNote(decoded.value.note, CONSIGNMENT_NOTE_MAX_BYTES).ok
  ) {
    return err({ status: 400, code: "invalid_listing_request" });
  }
  const result = await requestPrivateConsignment(
    userId,
    `${LISTINGS_V2}/${listingId}/details`,
    { method: "PATCH", body: decoded.value, onSessionGuardRejected },
    200,
    UpdateListingDetailsResponseSchema,
    signal,
    DETAILS_RECEIPT_INTEGERS,
  );
  return result.ok &&
    (result.value.command_id !== decoded.value.command_id || result.value.listing_id !== listingId)
    ? err({ status: 200, code: "invalid_response" })
    : result;
}

async function requestAnonymousCommentEndpoint<T>(
  url: string,
  request: { readonly method: "GET" } | { readonly method: "POST"; readonly body: object },
  status: 200 | 201,
  schema: GenericSchema<unknown, T>,
  signal: AbortSignal,
  integerPaths: NonNullable<JsonFieldPolicy["integerPaths"]>,
): Promise<Result<T, ConsignmentPrivateError>> {
  let dispatched = false;
  const sent = await sendRequest((requestSignal) => {
    if (requestSignal.aborted) return err({ kind: "network", status: null });
    const body = request.method === "GET" ? null : JSON.stringify(request.body);
    dispatched = true;
    const headers = { Accept: "application/json" };
    return ok({
      url,
      init: {
        method: request.method,
        // 未登录匿名访问显式不带 Cookie，防止浏览器残留过期会话导致服务端 fail-closed 401。
        credentials: "omit",
        cache: "no-store",
        redirect: "error",
        ...(body === null
          ? { headers }
          : { headers: { ...headers, "content-type": "application/json" }, body }),
      },
    });
  }, signal).catch(() => null);
  if (sent === null) {
    return dispatched ? err({ status: 0, code: "invalid_response" }) : err(COMMAND_NOT_SENT);
  }
  if (!dispatched) return err(COMMAND_NOT_SENT);
  if (signal.aborted) return err({ status: 0, code: "network_error" });
  return sent.ok
    ? decodePrivateResponse(sent.value, status, schema, integerPaths)
    : err({
        status: sent.error.kind === "network" ? (sent.error.status ?? 0) : 0,
        code: transportErrorCode(sent.error),
      });
}

/** 读取指定挂单下对当前查看方（匿名访客或已登录账号）可见的留言线程。 */
export async function fetchListingComments(
  userId: string | null,
  listingId: string,
  signal: AbortSignal,
): Promise<Result<ListingCommentsResponse, ConsignmentPrivateError>> {
  if (!validConsignmentUuid(listingId)) return err({ status: 400, code: "invalid_listing_id" });
  const url = `${LISTINGS_V2}/${listingId}/comments`;
  const result =
    userId === null
      ? await requestAnonymousCommentEndpoint(
          url,
          { method: "GET" },
          200,
          ListingCommentsResponseSchema,
          signal,
          [],
        )
      : await requestPrivateConsignment(
          userId,
          url,
          { method: "GET" },
          200,
          ListingCommentsResponseSchema,
          signal,
          [],
        );
  return result.ok && result.value.listing_id !== listingId
    ? err({ status: 200, code: "invalid_response" })
    : result;
}

/** 实名买家或匿名访客留言，或卖家回复指定线程。 */
export async function createListingComment(
  userId: string | null,
  listingId: string,
  command: CreateCommentRequest,
  signal: AbortSignal,
  onSessionGuardRejected?: () => void,
): Promise<Result<CreateCommentResponse, ConsignmentPrivateError>> {
  if (!validConsignmentUuid(listingId)) return err({ status: 400, code: "invalid_listing_id" });
  const decoded = decode(CreateCommentRequestSchema, command);
  if (!decoded.ok) {
    return err({
      status: 400,
      code: validConsignmentUuid(command.command_id)
        ? "invalid_listing_request"
        : "invalid_command_id",
    });
  }
  const normalized = normalizeSafeNote(decoded.value.body, CONSIGNMENT_NOTE_MAX_BYTES);
  if (!normalized.ok || normalized.value === null) {
    return err({ status: 400, code: "invalid_listing_request" });
  }
  if (
    userId !== null &&
    decoded.value.guest_name !== undefined &&
    decoded.value.guest_name !== null
  ) {
    return err({ status: 400, code: "invalid_listing_request" });
  }
  let normalizedGuestName: string | null | undefined = decoded.value.guest_name;
  if (
    userId === null &&
    decoded.value.guest_name !== undefined &&
    decoded.value.guest_name !== null
  ) {
    const guestCheck = normalizeCommentGuestName(decoded.value.guest_name);
    if (!guestCheck.ok) {
      return err({ status: 400, code: "invalid_listing_request" });
    }
    normalizedGuestName = guestCheck.value;
  }
  const payload: CreateCommentRequest = {
    ...decoded.value,
    body: normalized.value,
    ...(normalizedGuestName !== undefined ? { guest_name: normalizedGuestName } : {}),
  };
  const url = `${LISTINGS_V2}/${listingId}/comments`;
  const result =
    userId === null
      ? await requestAnonymousCommentEndpoint(
          url,
          { method: "POST", body: payload },
          201,
          CreateCommentResponseSchema,
          signal,
          SCHEMA_VERSION_INTEGERS,
        )
      : await requestPrivateConsignment(
          userId,
          url,
          { method: "POST", body: payload, onSessionGuardRejected },
          201,
          CreateCommentResponseSchema,
          signal,
          SCHEMA_VERSION_INTEGERS,
        );
  return result.ok &&
    (result.value.command_id !== decoded.value.command_id || result.value.listing_id !== listingId)
    ? err({ status: 201, code: "invalid_response" })
    : result;
}

/** 读取指定挂单下对当前用户可见的砍价列表。 */
export async function fetchListingOffers(
  userId: string,
  listingId: string,
  signal: AbortSignal,
): Promise<Result<ListingOffersResponse, ConsignmentPrivateError>> {
  if (!validConsignmentUuid(listingId)) return err({ status: 400, code: "invalid_listing_id" });
  const result = await requestPrivateConsignment(
    userId,
    `${LISTINGS_V2}/${listingId}/offers`,
    { method: "GET" },
    200,
    ListingOffersResponseSchema,
    signal,
    OFFER_INTEGERS.map((path) => ["data", "offers", null, ...path]),
  );
  return result.ok && result.value.listing_id !== listingId
    ? err({ status: 200, code: "invalid_response" })
    : result;
}

/** 读取本人收到与发出的全部砍价记录。 */
export async function fetchMyOffers(
  userId: string,
  signal: AbortSignal,
): Promise<Result<MyOffersResponse, ConsignmentPrivateError>> {
  return requestPrivateConsignment(
    userId,
    MY_OFFERS_V2,
    { method: "GET" },
    200,
    MyOffersResponseSchema,
    signal,
    [
      ...OFFER_INTEGERS.map((path) => ["data", "received", null, ...path]),
      ...OFFER_INTEGERS.map((path) => ["data", "sent", null, ...path]),
    ],
  );
}

/** 买家对支持议价的挂单发起砍价。 */
export async function createListingOffer(
  userId: string,
  listingId: string,
  command: CreateOfferRequest,
  signal: AbortSignal,
  onSessionGuardRejected?: () => void,
): Promise<Result<CreateOfferResponse, ConsignmentPrivateError>> {
  if (!validConsignmentUuid(listingId)) return err({ status: 400, code: "invalid_listing_id" });
  const decoded = decode(CreateOfferRequestSchema, command);
  if (!decoded.ok) {
    return err({
      status: 400,
      code: validConsignmentUuid(command.command_id) ? "invalid_price" : "invalid_command_id",
    });
  }
  if (typeof decoded.value.note === "string") {
    const normalized = normalizeSafeNote(decoded.value.note, CONSIGNMENT_NOTE_MAX_BYTES);
    if (!normalized.ok) return err({ status: 400, code: "invalid_listing_request" });
  }
  const result = await requestPrivateConsignment(
    userId,
    `${LISTINGS_V2}/${listingId}/offers`,
    { method: "POST", body: decoded.value, onSessionGuardRejected },
    201,
    CreateOfferResponseSchema,
    signal,
    CREATE_OFFER_RECEIPT_INTEGERS,
  );
  return result.ok &&
    (result.value.command_id !== decoded.value.command_id ||
      result.value.listing_id !== listingId ||
      result.value.offered_price !== decoded.value.offered_price)
    ? err({ status: 201, code: "invalid_response" })
    : result;
}

/** 买家撤回自己的待决砍价。 */
export async function withdrawListingOffer(
  userId: string,
  offerId: string,
  command: OfferActionRequest,
  signal: AbortSignal,
  onSessionGuardRejected?: () => void,
): Promise<Result<OfferTransitionResponse, ConsignmentPrivateError>> {
  if (!validConsignmentUuid(offerId)) return err({ status: 400, code: "invalid_listing_id" });
  const decoded = decode(OfferActionRequestSchema, command);
  if (!decoded.ok) return err({ status: 400, code: "invalid_command_id" });
  const result = await requestPrivateConsignment(
    userId,
    `${OFFERS_V2}/${offerId}/withdraw`,
    { method: "POST", body: decoded.value, onSessionGuardRejected },
    200,
    OfferTransitionResponseSchema,
    signal,
    SCHEMA_VERSION_INTEGERS,
  );
  return result.ok &&
    (result.value.operation !== "withdraw_offer" ||
      result.value.command_id !== decoded.value.command_id ||
      result.value.offer_id !== offerId)
    ? err({ status: 200, code: "invalid_response" })
    : result;
}

/** 卖家拒绝待决砍价（可选附带拒绝理由）。 */
export async function rejectListingOffer(
  userId: string,
  offerId: string,
  command: RejectOfferRequest,
  signal: AbortSignal,
  onSessionGuardRejected?: () => void,
): Promise<Result<OfferTransitionResponse, ConsignmentPrivateError>> {
  if (!validConsignmentUuid(offerId)) return err({ status: 400, code: "invalid_listing_id" });
  const decoded = decode(RejectOfferRequestSchema, command);
  if (!decoded.ok) {
    return err({
      status: 400,
      code: validConsignmentUuid(command.command_id)
        ? "invalid_listing_request"
        : "invalid_command_id",
    });
  }
  if (typeof decoded.value.decision_note === "string") {
    const normalized = normalizeSafeNote(
      decoded.value.decision_note,
      CONSIGNMENT_REJECT_NOTE_MAX_BYTES,
    );
    if (!normalized.ok) return err({ status: 400, code: "invalid_listing_request" });
  }
  const result = await requestPrivateConsignment(
    userId,
    `${OFFERS_V2}/${offerId}/reject`,
    { method: "POST", body: decoded.value, onSessionGuardRejected },
    200,
    OfferTransitionResponseSchema,
    signal,
    SCHEMA_VERSION_INTEGERS,
  );
  return result.ok &&
    (result.value.operation !== "reject_offer" ||
      result.value.command_id !== decoded.value.command_id ||
      result.value.offer_id !== offerId)
    ? err({ status: 200, code: "invalid_response" })
    : result;
}

/** 卖家同意待决砍价（寄售生成 Sale 合同，非寄售转已接受）。 */
export async function acceptListingOffer(
  userId: string,
  offerId: string,
  command: OfferActionRequest,
  signal: AbortSignal,
  onSessionGuardRejected?: () => void,
): Promise<Result<AcceptOfferResponse, ConsignmentPrivateError>> {
  if (!validConsignmentUuid(offerId)) return err({ status: 400, code: "invalid_listing_id" });
  const decoded = decode(OfferActionRequestSchema, command);
  if (!decoded.ok) return err({ status: 400, code: "invalid_command_id" });
  const result = await requestPrivateConsignment(
    userId,
    `${OFFERS_V2}/${offerId}/accept`,
    { method: "POST", body: decoded.value, onSessionGuardRejected },
    200,
    AcceptOfferResponseSchema,
    signal,
    ACCEPT_OFFER_RECEIPT_INTEGERS,
  );
  return result.ok &&
    (result.value.command_id !== decoded.value.command_id || result.value.offer_id !== offerId)
    ? err({ status: 200, code: "invalid_response" })
    : result;
}

/** 读取本人寄售 MM 互动通知偏好与管理员全局总开关状态。 */
export async function fetchConsignmentNotificationPreference(
  userId: string,
  signal: AbortSignal,
): Promise<Result<ConsignmentNotificationPreferenceResponse, ConsignmentPrivateError>> {
  return requestPrivateConsignment(
    userId,
    NOTIFICATION_PREF_V2,
    { method: "GET" },
    200,
    ConsignmentNotificationPreferenceResponseSchema,
    signal,
    NOTIFICATION_INTEGERS,
  );
}

/** 保存本人寄售 MM 互动通知偏好。 */
export async function updateConsignmentNotificationPreference(
  userId: string,
  command: UpdateConsignmentNotificationPreferenceRequest,
  signal: AbortSignal,
  onSessionGuardRejected?: () => void,
): Promise<Result<ConsignmentNotificationPreferenceResponse, ConsignmentPrivateError>> {
  const decoded = decode(UpdateConsignmentNotificationPreferenceRequestSchema, command);
  if (!decoded.ok) {
    return err({
      status: 400,
      code: validConsignmentUuid(command.command_id)
        ? "invalid_listing_request"
        : "invalid_command_id",
    });
  }
  return requestPrivateConsignment(
    userId,
    NOTIFICATION_PREF_V2,
    { method: "PUT", body: decoded.value, onSessionGuardRejected },
    200,
    ConsignmentNotificationPreferenceResponseSchema,
    signal,
    NOTIFICATION_INTEGERS,
  );
}
