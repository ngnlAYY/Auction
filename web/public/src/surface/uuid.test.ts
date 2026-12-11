// UUID 规范化：只接受 uuid crate 认可的四种文本形式，其余失败关闭。

import { expect, test } from "bun:test";

import { canonicalUuid } from "./uuid";

const CANONICAL = "01234567-89ab-cdef-0123-456789abcdef";

test("canonical uuid accepts the four text forms and rejects malformed input", () => {
  const accepted = [
    CANONICAL,
    CANONICAL.toUpperCase(),
    "0123456789ABCDEF0123456789abcdef",
    `{${CANONICAL.toUpperCase()}}`,
    `urn:uuid:${CANONICAL}`,
    `UrN:UuId:${CANONICAL.toUpperCase()}`,
  ];
  for (const value of accepted) {
    expect(canonicalUuid(value), value).toBe(CANONICAL);
  }
  const rejected = [
    null,
    "",
    CANONICAL.slice(1),
    `${CANONICAL}0`,
    `{${CANONICAL}`,
    `(${CANONICAL})`,
    `\u00fcrn:uuid:${CANONICAL}`,
    `urn:uuid:${CANONICAL.slice(1)}`,
    "0123456789abcdef0123456789abcdeg",
    "0123456-789ab-cdef-0123-456789abcdef0",
    CANONICAL.replace("a", "z"),
  ];
  for (const value of rejected) {
    expect(canonicalUuid(value), String(value)).toBeNull();
  }
});
