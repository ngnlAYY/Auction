#!/usr/bin/env bash
# 验证 ci/checks/require-tests.sh：合计大于 0 通过、合计为 0 失败、多目标求和、
# 无 test result 行失败、颜色转义容忍，以及被包装命令失败时透传退出码与输出。
# 全部使用假的 libtest 输出，不运行 cargo、不连接数据库。

set -euo pipefail
cd "$(dirname "$0")/../.."

SELFTEST_LABEL='require-tests 自测失败'
# shellcheck source=ci/checks/selftest.sh
source ci/checks/selftest.sh

wrapper=ci/checks/require-tests.sh
result_line() { printf 'test result: ok. %s passed; 0 failed; 0 ignored; 0 measured; 0 filtered out\n' "$1"; }

output=$(bash "$wrapper" -- bash -c "$(declare -f result_line); result_line 3" 2>&1) ||
	fail "合计 3 应通过：$output"
[[ $output == *'3 passed'* ]] || fail "通过时应透传命令输出：$output"

output=$(bash "$wrapper" -- bash -c "$(declare -f result_line); result_line 0; result_line 2; result_line 0" 2>&1) ||
	fail "多目标求和为 2 应通过：$output"

status=0
output=$(bash "$wrapper" -- bash -c "$(declare -f result_line); result_line 0; result_line 0" 2>&1) || status=$?
((status == 1)) || fail "合计 0 应以 1 失败，实际 $status"
[[ $output == *'没有运行任何测试用例'* ]] || fail "合计 0 缺少中文诊断：$output"

status=0
output=$(bash "$wrapper" -- bash -c 'echo no tests here' 2>&1) || status=$?
((status == 1)) || fail "无 test result 行应以 1 失败，实际 $status"

output=$(bash "$wrapper" -- bash -c 'printf "\033[32mtest result: ok. 4 passed; 0 failed\033[0m\n"' 2>&1) ||
	fail "带颜色转义的行应通过：$output"

status=0
output=$(bash "$wrapper" -- bash -c 'echo 命令输出; exit 7' 2>&1) || status=$?
((status == 7)) || fail "被包装命令失败应透传退出码 7，实际 $status"
[[ $output == *命令输出* ]] || fail "命令失败时应透传输出：$output"

printf 'require-tests 自测通过\n'
