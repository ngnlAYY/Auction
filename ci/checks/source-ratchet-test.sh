#!/usr/bin/env bash
# 验证 ci/checks/source-ratchet.pl：当前计数等于基线通过；高于基线失败；低于基线同样失败并提示下调。
# 基线由 --counts 的当前计数生成并写入临时文件，经 SOURCE_RATCHET_BASELINE（仅供自测）指向它，不改动仓库基线。

set -euo pipefail
cd "$(dirname "$0")/../.."

fail() {
	printf '源码计数棘轮自测失败：%s\n' "$1" >&2
	exit 1
}

work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
# 与 check.sh 的 check_source_ratchet 相同，源码清单经标准输入传入。
ratchet() {
	rg --files --null apps/*/src crates/*/src -g '*.rs' -g '!**/tests/**' -g '!**/target/**' |
		perl ci/checks/source-ratchet.pl "$@"
}
ratchet --counts >"$work/counts" || fail '无法取得当前计数'

run_with() {
	SOURCE_RATCHET_BASELINE="$1" ratchet 2>&1
}

output=$(run_with "$work/counts") || fail "计数等于基线应通过：$output"

# 第一项基线 +1：当前低于基线，必须失败并提示下调。
awk 'NR == 1 { $2 += 1 } { print }' "$work/counts" >"$work/lower"
status=0
output=$(run_with "$work/lower") || status=$?
((status == 1)) || fail "当前低于基线应以 1 失败，实际 $status：$output"
[[ $output == *'计数棘轮低于基线'* && $output == *下调为* ]] || fail "低于基线缺少下调提示：$output"

# 取一个当前计数大于 0 的项基线 -1：当前高于基线，必须失败；全部为 0 时无法构造，跳过该例。
if awk '$2 > 0 { found = 1 } END { exit !found }' "$work/counts"; then
	awk '!done && $2 > 0 { $2 -= 1; done = 1 } { print }' "$work/counts" >"$work/higher"
	status=0
	output=$(run_with "$work/higher") || status=$?
	((status == 1)) || fail "当前高于基线应以 1 失败，实际 $status：$output"
	[[ $output == *'计数棘轮超出基线'* ]] || fail "高于基线缺少诊断：$output"
fi

printf '源码计数棘轮自测通过\n'
