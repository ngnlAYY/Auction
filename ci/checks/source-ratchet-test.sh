#!/usr/bin/env bash
# 验证 ci/checks/source-ratchet.pl：当前计数等于基线通过；高于基线失败；低于基线同样失败并提示下调。
# 基线由 --counts 的当前计数生成并写入临时文件，经 SOURCE_RATCHET_BASELINE（仅供自测）指向它，不改动仓库基线。
# 函数长度项另用临时目录里的最小夹具仓库核对口径：超出量、不计的行与生产范围。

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

# 函数长度项：上限取自键名，夹具随上限变化，不写死数字。
fn_key=$(sed -n 's/^\(all:fn_lines_over_[0-9][0-9]*\) .*/\1/p' "$work/counts")
[[ -n $fn_key ]] || fail '当前计数缺少函数长度项'
limit=${fn_key##*_}
repo=$PWD
fixture="$work/fixture"
# 脚本要求六层与四个服务装配根都有源码，各放一个只有模块说明的文件。
for layer in jobs application http storage integrations; do
	mkdir -p "$fixture/crates/auction-$layer/src"
	printf '//! 夹具。\n' >"$fixture/crates/auction-$layer/src/lib.rs"
done
for app in server worker admin-api public-api; do
	mkdir -p "$fixture/apps/auction-$app/src"
	printf '//! 夹具。\n' >"$fixture/apps/auction-$app/src/main.rs"
done
# 输出一个代码行数恰为 $2 的函数 $1：签名、初值、返回与闭合花括号 4 行，另有 1 行多行字符串的起始、
# 1 行结束；注释行、空行与字符串正文（含未配对的花括号）不计。
long_function() {
	local name=$1 lines=$2 index
	printf 'fn %s(input: [u8; 2]) -> usize {\n' "$name"
	printf '    // 注释行不计 {\n\n'
	printf '    let text = "\n        字符串正文不计 {\n    ";\n'
	printf '    let mut total = usize::from(input[0]);\n'
	for ((index = 0; index < lines - 6; index++)); do
		printf '    total += 1;\n'
	done
	printf '    total + text.len()\n}\n'
}
{
	printf '//! 夹具。\n'
	# 没有函数体的声明不计。
	printf 'trait Declared {\n    fn declared(&self) -> usize;\n}\n'
	long_function at_limit "$limit"
	long_function over_limit "$((limit + 3))"
	# 内联测试模块之后不属于生产范围。
	printf '#[cfg(test)]\nmod tests {\n'
	long_function in_inline_tests "$((limit + 50))"
	printf '}\n'
} >"$fixture/crates/auction-jobs/src/long.rs"
# 测试文件整个不计。
long_function in_test_file "$((limit + 50))" >"$fixture/crates/auction-jobs/src/long_tests.rs"
fixture_ratchet() {
	(cd "$fixture" && rg --files --null apps/*/src crates/*/src -g '*.rs' |
		perl "$repo/ci/checks/source-ratchet.pl" "$@")
}
output=$(fixture_ratchet --counts) || fail "夹具仓库无法取得计数：$output"
grep -qx -- "$fn_key 3" <<<"$output" || fail "函数长度项应为 3（只有 over_limit 超出 3 行）：$output"
output=$(fixture_ratchet --long-functions) || fail "夹具仓库无法列出超长函数：$output"
over_line=$(grep -n '^fn over_limit' "$fixture/crates/auction-jobs/src/long.rs" | cut -d: -f1)
expected=$(printf '%s\tcrates/auction-jobs/src/long.rs:%s\tover_limit' "$((limit + 3))" "$over_line")
[[ $output == "$expected" ]] || fail "超长函数清单应只有 over_limit：$output"
# 文件名只是以 tests 结尾的生产模块仍要统计。
long_function in_contests "$((limit + 2))" >"$fixture/crates/auction-jobs/src/contests.rs"
output=$(fixture_ratchet --counts) || fail "夹具仓库无法取得计数：$output"
grep -qx -- "$fn_key 5" <<<"$output" || fail "contests.rs 应计入函数长度项：$output"

printf '源码计数棘轮自测通过\n'
