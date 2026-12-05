// 认证测试使用真实默认译文，并在用例退出时恢复翻译入口。

import { adminLocaleSession, installAdminTranslation } from "../admin-locale-fixture.test";

/** 装配认证外壳使用的默认语言会话及译文替身。 */
export function installAuthLocale() {
  return { session: adminLocaleSession, restore: installAdminTranslation() };
}
