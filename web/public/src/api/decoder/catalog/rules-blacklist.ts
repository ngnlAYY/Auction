// 规则文档与公开黑名单编号页的字段闭集校验。

import {
  type PublicBlacklistResponse,
  PublicBlacklistResponseSchema,
  type PublicRulesResponse,
  PublicRulesResponseSchema,
} from "@auction/contracts/dto/public/account";
import type { TransportResponse } from "@auction/web-shared/net/transport";
import type { Result } from "@auction/web-shared/result";

import {
  accountNonempty,
  anyValue,
  decodeSuccess,
  isString,
  matchesShape,
  object,
  positive,
  time,
} from "..";
import { NUMBERED_PAGE_RULES } from "./auction";

export function decodeRules(response: TransportResponse): Result<PublicRulesResponse, string> {
  return decodeSuccess(response, PublicRulesResponseSchema, validRules);
}

export function decodeBlacklist(
  response: TransportResponse,
): Result<PublicBlacklistResponse, string> {
  return decodeSuccess(response, PublicBlacklistResponseSchema, validBlacklistPage);
}

/** 校验已发布规则文档的字段闭集与出处。 */
export function validRules(value: unknown): boolean {
  const rules = object(value);
  if (rules === null) return false;
  return matchesShape(rules, {
    locale: accountNonempty,
    title: accountNonempty,
    markdown: isString,
    revision: positive,
    published_at: time,
  });
}

/** 校验公开黑名单编号页与逐项字段闭集。 */
export function validBlacklistPage(value: unknown): boolean {
  const page = object(value);
  if (page === null) return false;
  const users = page.users;
  return (
    matchesShape(page, { ...NUMBERED_PAGE_RULES, users: anyValue }) &&
    Array.isArray(users) &&
    users.every((entry: unknown) => {
      const user = object(entry);
      return (
        user !== null &&
        matchesShape(user, {
          username: accountNonempty,
          reason: isString,
          blacklisted_at: time,
        })
      );
    })
  );
}
