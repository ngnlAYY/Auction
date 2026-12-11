// Public 补偿池 HTTP DTO 与请求。

import type {
  PublicCompensationLotPageResponse,
  PublicCompensationLotResponse,
  PublicCompensationResponse,
  PublicCompensationRoundResponse,
} from "@auction/contracts/dto/public/catalog/compensation";
import { MAX_PUBLIC_PAGE_SIZE } from "@auction/contracts/dto/public/pagination";
import { isResponseOk, transportErrorCode } from "@auction/web-shared/net/transport";
import { err, type Result } from "@auction/web-shared/result";
import { sendGet } from "./clock";
import { decodeErrorCode } from "./decoder";
import { decodeCompensationLots, decodeCompensationPool } from "./decoder/catalog";

export type CompensationLot = PublicCompensationLotResponse;
export type CompensationLotPage = PublicCompensationLotPageResponse;
export type CompensationPoolPage = PublicCompensationResponse;
export type CompensationRound = PublicCompensationRoundResponse;

export async function fetchCompensationPool(
  page: number,
  pageSize: number,
  signal: AbortSignal,
): Promise<Result<PublicCompensationResponse, string>> {
  const normalizedPage = Number.isSafeInteger(page) && page >= 1 ? page : 1;
  // 页长必须是契约接受的安全正整数；NaN、小数与越界值不进入请求地址。
  if (!Number.isSafeInteger(pageSize) || pageSize < 1 || pageSize > MAX_PUBLIC_PAGE_SIZE) {
    return err("invalid_response");
  }
  const url = `/api/v1/compensation-pool?page=${normalizedPage}&page_size=${pageSize}`;
  const sent = await sendGet(url, signal);
  if (!sent.ok) {
    return err(transportErrorCode(sent.error));
  }
  if (signal.aborted) {
    return err("network_error");
  }
  const response = sent.value;
  if (!isResponseOk(response.status)) {
    return err(decodeErrorCode(response));
  }
  return decodeCompensationPool(response);
}

/** 读取补偿池中指定场次的拍品页。 */
export async function fetchCompensationLots(
  auctionId: string,
  page: number,
  pageSize: number,
  signal: AbortSignal,
): Promise<Result<PublicCompensationLotPageResponse, string>> {
  const normalizedPage = Number.isSafeInteger(page) && page >= 1 ? page : 1;
  if (!Number.isSafeInteger(pageSize) || pageSize < 1 || pageSize > MAX_PUBLIC_PAGE_SIZE) {
    return err("invalid_response");
  }
  const url = `/api/v1/compensation-pool/${encodeURIComponent(auctionId)}/lots?page=${normalizedPage}&page_size=${pageSize}`;
  const sent = await sendGet(url, signal);
  if (!sent.ok) {
    return err(transportErrorCode(sent.error));
  }
  if (signal.aborted) {
    return err("network_error");
  }
  const response = sent.value;
  if (!isResponseOk(response.status)) {
    return err(decodeErrorCode(response));
  }
  return decodeCompensationLots(response);
}
