#!/usr/bin/env bash
# 混合门禁退出码回归：cargo 门禁与其他门禁一起选中时，任一 cargo 门禁失败都必须让 check.sh
# 非零退出。cargo 用导出的 shell 函数替身，不编译任何代码。

set -euo pipefail
cd "$(dirname "$0")/../.."

SELFTEST_LABEL='门禁退出码自测失败'
# shellcheck source=ci/checks/selftest.sh
source ci/checks/selftest.sh

export failing=""
cargo() { [[ $1 != "$failing" ]]; }
export -f cargo

# 全部替身成功时必须通过，下面的失败断言才能归因于替身。
output=$(bash ci/checks/check.sh check lint rustdoc repository 2>&1) || fail "全部通过时应返回 0：$output"
# 被判失败的项都不是末项。
for pair in check:check lint:clippy; do
	failing=${pair#*:}
	if bash ci/checks/check.sh "${pair%:*}" rustdoc repository >/dev/null 2>&1; then
		fail "${pair%:*} 失败被吞掉"
	fi
done
