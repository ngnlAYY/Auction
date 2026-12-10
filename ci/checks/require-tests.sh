#!/usr/bin/env bash
# 包装 cargo test 一类调用：命令成功但 libtest 合计通过 0 个用例时失败。
# 过滤器改名或模块挪动后，libtest 对 0 个匹配仍以 0 退出，分片会静默变空；这里把它变成失败。
# 用法：require-tests.sh -- <命令…>
# 不吞被包装命令的退出码与输出：stdout 经 tee 原样透传，stderr 不合并；命令非 0 时原样返回其退出码。

set -euo pipefail

if [[ ${1:-} != -- || $# -lt 2 ]]; then
	printf '用法：require-tests.sh -- <命令…>\n' >&2
	exit 2
fi
shift

output_file=$(mktemp)
trap 'rm -f -- "$output_file"' EXIT

status=0
"$@" | tee "$output_file" || status=${PIPESTATUS[0]}
if ((status != 0)); then
	exit "$status"
fi

# 对全部目标的 “test result: … N passed” 求和；容忍 ANSI 颜色转义。
# 没有任何 test result 行同样按 0 处理（失败关闭）。
total=$(sed -e $'s/\x1b\\[[0-9;]*m//g' "$output_file" | awk '
/test result:/ {
	if (match($0, /[0-9]+ passed/)) sum += substr($0, RSTART, RLENGTH - 7)
}
END { print sum + 0 }')

if ((total == 0)); then
	printf '分片没有运行任何测试用例（过滤器可能已失效）：%s\n' "$*" >&2
	exit 1
fi
