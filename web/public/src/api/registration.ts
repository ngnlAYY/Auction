// 登录页注册账号的匿名读取；只接收公开名单，不读取浏览器外的配置文件。

import {
  type PublicRegistrationInfoResponse,
  PublicRegistrationInfoResponseSchema,
} from "@auction/contracts/dto/public/account";
import { jsonExactObject } from "@auction/web-shared/net/wire";
import type { Result } from "@auction/web-shared/result";
import {
  asciiEqualsIgnoreCase,
  hasControlCharacter,
  rustTrim,
  utf8ByteLength,
} from "@auction/web-shared/text";
import { decodeSuccess } from "./decoder";
import { getDecoded } from "./read";

/** 读取注册页的匿名配置；沿用同源请求总期限，失败不能用示例账号替代配置。 */
export async function fetchRegistrationInfo(
  signal: AbortSignal,
): Promise<Result<PublicRegistrationInfoResponse, string>> {
  return getDecoded("/api/v1/registration-info", signal, (response) =>
    decodeSuccess(response, PublicRegistrationInfoResponseSchema, validRegistrationInfo),
  );
}

function validRegistrationInfo(value: unknown): boolean {
  const object = jsonExactObject(value, ["bot_players"]);
  if (object === null) {
    return false;
  }
  const players = object.bot_players;
  if (!Array.isArray(players) || players.length > 16) {
    return false;
  }
  return players.every((candidate, index) => {
    if (typeof candidate !== "string") {
      return false;
    }
    const name = candidate;
    if (
      name.length === 0 ||
      utf8ByteLength(name) > 64 ||
      rustTrim(name) !== name ||
      hasControlCharacter(name)
    ) {
      return false;
    }
    for (let previousIndex = 0; previousIndex < index; previousIndex += 1) {
      const previous = players[previousIndex];
      if (typeof previous === "string" && asciiEqualsIgnoreCase(previous, name)) {
        return false;
      }
    }
    return true;
  });
}
