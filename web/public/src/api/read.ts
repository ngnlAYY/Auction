// 匿名公开 GET 的共用收尾：传输错误、调用方取消、状态码，最后交给各读取自己的解码器。

import {
  isResponseOk,
  type TransportResponse,
  transportErrorCode,
} from "@auction/web-shared/net/transport";
import { err, type Result } from "@auction/web-shared/result";

import { sendGet } from "./clock";
import { decodeErrorCode } from "./decoder";

/** 检查顺序固定：先报传输错误，再看取消，非成功状态只解错误码。 */
export async function getDecoded<T>(
  url: string,
  signal: AbortSignal,
  decode: (response: TransportResponse) => Result<T, string>,
): Promise<Result<T, string>> {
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
  return decode(response);
}
