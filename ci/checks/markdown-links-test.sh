#!/usr/bin/env bash
# 验证 Markdown 链接门禁的掩码、锚点与表格判断，并核对诊断行号。

set -euo pipefail
cd "$(dirname "$0")/../.."

SELFTEST_LABEL='Markdown 链接门禁回归失败'
# shellcheck source=ci/checks/selftest.sh
source ci/checks/selftest.sh
selftest_fixture

run_gate() {
	printf '%s\0' "$1" | perl ci/checks/markdown-links.pl
}

# 注释、代码与 <pre>（大小写均可）里的链接不检查；引号里的 > 不截断锚点标签；空行后的正文不属于表格。
cat >"$fixture/allowed.md" <<'MD'
# 标题

<!-- [注释](missing.md) -->
`[行内代码](missing.md)`

<PRE>
[预格式](missing.md)
</PRE>

<a title="a > b" id="real"></a>[锚点](#real)

| 名称 | |
| --- | --- |
| 甲 | |

表格后的正文。
MD
allowed_output=$(run_gate "$fixture/allowed.md" 2>&1) || fail "合法夹具被拒绝：$allowed_output"

# 用例：名称、期望行号、诊断子串；正文从标准输入读取。
expect_rejected() {
	local name=$1 line=$2 expected=$3 diagnostic
	cat >"$fixture/$name.md"
	must_fail diagnostic "$name 应被拒绝" run_gate "$fixture/$name.md"
	expect_has "$diagnostic" "$fixture/$name.md:$line: " "$name 行号不符（预期 $line）：$diagnostic"
	expect_has "$diagnostic" "$expected" "$name 诊断不符：$diagnostic"
}

# 代码里的注释与 <pre> 起始符只是文本，不能吞掉后面的正文。
expect_rejected inline-comment 3 'missing.md' <<'MD'
用 `<!--` 开始注释。

[断链](missing.md)
MD
expect_rejected fenced-pre 5 'missing.md' <<'MD'
```html
<pre>
```

[断链](missing.md) </pre>
MD
expect_rejected badge 1 'missing.svg' <<'MD'
[![徽章](missing.svg)](https://example.invalid/)
MD
expect_rejected attribute-text 1 '锚点不存在' <<'MD'
<a title=" id=fake "></a>[锚点](#fake)
MD
expect_rejected quoted-table 4 '表格行之后紧跟非表格文本' <<'MD'
> | 甲 | 乙 |
> | --- | --- |
> | 1 | 2 |
> 紧跟的正文
MD
expect_rejected single-column 4 '表格行之后紧跟非表格文本' <<'MD'
| 甲 |
| --- |
| 1 |
紧跟的正文
MD
expect_rejected empty-header-cell 4 '表格行之后紧跟非表格文本' <<'MD'
| 名称 ||
| --- | --- |
| 甲 | 乙 |
紧跟的正文
MD
printf '%s\n' 'Markdown 链接门禁回归通过'
