#!/usr/bin/env bash
# 验证 Web 样式门禁的层归属、媒体断点、字面量判定、退出码与行号。

set -euo pipefail
cd "$(dirname "$0")/../.."
SELFTEST_LABEL='Web 样式门禁回归失败'
# shellcheck source=ci/checks/selftest.sh
source ci/checks/selftest.sh
selftest_fixture

mkdir -p "$fixture/web/shared/style" "$fixture/web/public"
cat >"$fixture/web/shared/style/base.css" <<'CSS'
@layer foundation, surface, desktop, mobile, page;

@layer foundation {
  :root {
    --color-text: #1b1f24;
    --radius-md: 0.5rem;
    --font-weight-medium: 500;
    --z-dialog: 100;
  }
}
CSS
cat >"$fixture/web/public/allowed.css" <<'CSS'
/* 注释里的 z-index: 9; #fff 与 .outside { } 不计 */
@layer page {
  #add-item,
  .public-x[data-tone="#fff"] {
    color: var(--color-text);
    border-radius: var(--radius-md) var(--radius-md) 0 0;
    font-weight: var(--font-weight-medium);
    z-index: var(--z-dialog);
    content: "#abc { } ;";
    background: url(#mask);
  }

  .public-x__cell {
    z-index: 1;
    font-weight: inherit;
    border-start-start-radius: 0;
  }

  @media screen and (max-width: 48rem), screen and (max-width: 64rem) and (pointer: coarse) {
    @media (min-width: 40rem) {
      .public-x { gap: 0; }
    }
  }

  @media (hover: hover) and (prefers-reduced-motion: reduce) {
    .public-x:hover { opacity: 1 }
  }
}

@media print {
  .public-x { display: none; }
}
CSS
# 正例同时核对退出码与输出：扫描器若打印诊断却仍以 0 退出，只看退出码会让回归静默通过。
allowed_output=$(printf '%s\0' "$fixture/web/shared/style/base.css" "$fixture/web/public/allowed.css" |
	perl ci/checks/web-css.pl 2>&1) || fail "合法夹具被拒绝：$allowed_output"
[[ "$allowed_output" == 'Web 样式门禁通过' ]] || fail "合法夹具输出不符：$allowed_output"

cat >"$fixture/web/public/forbidden.css" <<'CSS'
.public-outside { color: var(--color-text); }
@media (hover: hover) {
  .public-outside:hover { color: var(--color-text); }
}
@layer page {
  @media screen and (max-width: 34rem) {
    .public-x { gap: 0; }
  }
  .public-y {
    z-index: 5;
    border-radius: 4px;
    font-weight: 600;
    color: #fff;
    --public-tone: #000;
    outline-color: var(--public-ring, #123);
  }
}
CSS
cat >"$fixture/web/shared/style/forbidden-base.css" <<'CSS'
@layer foundation {
  :root { --color-text: #1b1f24; }
}
CSS
printf '@layer foundation {\n  body { color: #000; }\n}\n' >"$fixture/web/shared/style/base-literal.css"
# 字符串里的 /* 不开启注释；布尔语境特性与大写 at-rule 名照常核对。
printf '%s\n' '@layer page {' '  .public-s::before { content: "/*"; }' '  .public-t { z-index: 99; } /* 尾注释 */' \
	'  @MEDIA (hover) { .public-u { gap: 0; } }' '}' >"$fixture/web/public/forbidden-syntax.css"
mkdir -p "$fixture/other/web/shared/style"
printf '@layer foundation {\n  body { color: #000; }\n}\n' >"$fixture/other/web/shared/style/base.css"

status=0
diagnostic=$(printf '%s\0' "$fixture/web/public/forbidden.css" "$fixture/web/shared/style/forbidden-base.css" \
	"$fixture/other/web/shared/style/base.css" "$fixture/web/public/forbidden-syntax.css" \
	"$fixture/web/shared/style/base-literal.css" |
	perl ci/checks/web-css.pl 2>&1) || status=$?
((status == 1)) || fail "违规夹具退出码 $status（预期 1）：$diagnostic"
for expected in \
	"forbidden.css:1: .public-outside" \
	"forbidden.css:2: @media (hover: hover)" \
	"forbidden.css:6: @media screen and (max-width: 34rem) → (max-width: 34rem)" \
	"forbidden.css:10: z-index: 5" \
	"forbidden.css:11: border-radius: 4px" \
	"forbidden.css:12: font-weight: 600" \
	"forbidden.css:13: color: #fff" \
	"forbidden.css:14: --public-tone: #000" \
	"forbidden.css:15: outline-color: var(--public-ring, #123)" \
	"forbidden-base.css:2: --color-text: #1b1f24" \
	"other/web/shared/style/base.css:2: color: #000" \
	"base-literal.css:2: color: #000" \
	"forbidden-syntax.css:3: z-index: 99" \
	"forbidden-syntax.css:4: @media (hover) → (hover)"; do
	expect_has "$diagnostic" "$expected" "缺少诊断「$expected」：$diagnostic"
done
for header in '规则必须写在 @layer 块内' '媒体查询只能使用约定断点' 'z-index 只能取' '圆角只能取' '字重只能取' '十六进制颜色只能写在'; do
	expect_has "$diagnostic" "$header" "缺少诊断表头「$header」：$diagnostic"
done
count=$(printf '%s\n' "$diagnostic" | grep -c '^  ' || true)
((count == 14)) || fail "诊断条数 $count（预期 14）：$diagnostic"
printf '%s\n' 'Web 样式门禁回归通过'
