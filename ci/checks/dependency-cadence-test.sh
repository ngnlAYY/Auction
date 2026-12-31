#!/usr/bin/env bash
# dependency-cadence.pl 的日期逻辑回归：退出码契约（0/1）、UTC 日期回滚、周一至周五窗口、
# 冻结区间、逾期与提醒边界。全部离线，只读取临时日历，不联网、不修改仓库文件。

set -euo pipefail
cd "$(dirname "$0")/../.."

script=ci/checks/dependency-cadence.pl
# 允许显式指定解释器（例如本地用系统 Perl）；缺省仍用 PATH 上的 perl。
perl_bin=${PERL:-perl}
fixture=$(mktemp -d)
trap 'rm -rf -- "$fixture"' EXIT
calendar=$fixture/calendar.json
status=0
out=''
err=''

fail() {
	printf 'dependency-cadence 自测失败：%s\n' "$1" >&2
	exit 1
}

write_calendar() { cat >"$calendar"; }

run() {
	status=0
	out=$("$perl_bin" "$script" --today "$1" --file "$calendar" 2>"$fixture/stderr") || status=$?
	err=$(cat "$fixture/stderr")
}

expect_pass() {
	local name=$1 today=$2 stdout_text=$3 stderr_text=${4-}
	run "$today"
	[[ $status -eq 0 ]] || fail "$name：预期通过，实际退出码 $status（$err）"
	[[ $out == *"$stdout_text"* ]] || fail "$name：stdout 缺少 '$stdout_text'（$out）"
	if [[ -n $stderr_text ]]; then
		[[ $err == *"$stderr_text"* ]] || fail "$name：stderr 缺少 '$stderr_text'（$err）"
	fi
}

expect_fail() {
	local name=$1 today=$2 stderr_text=$3
	run "$today"
	[[ $status -eq 1 ]] || fail "$name：预期退出码 1，实际 $status（$out$err）"
	[[ $err == *"$stderr_text"* ]] || fail "$name：stderr 缺少 '$stderr_text'（$err）"
}

# 2027 年各季度第二个周一：01-11、04-12、07-12、10-11；窗口为周一至周五。
write_calendar <<'JSON'
{
  "version": 1,
  "lead_days": 14,
  "blocked_ranges": [
    { "name": "春节冻结", "starts_on": "2027-02-01", "ends_on": "2027-02-28" }
  ],
  "windows": [
    { "id": "2027-Q1", "status": "completed", "starts_on": "2027-01-11", "ends_on": "2027-01-15" },
    { "id": "2027-Q2", "status": "scheduled", "starts_on": "2027-04-12", "ends_on": "2027-04-16" }
  ]
}
JSON
# 摘要表格列出全部窗口，只有“下一次窗口”行反映选择结果。
expect_pass '有效日历且距离窗口较远' 2026-12-01 '下一次窗口：2027-Q2'

# 恰好提前 14 天：只输出 warning，不改变退出码。
expect_pass '恰好提前 14 天' 2027-03-29 '下一次窗口' '将在 14 天后开始'
# 窗口进行中：同样只输出 warning。
expect_pass '窗口进行中' 2027-04-12 '下一次窗口' '正在进行'

write_calendar <<'JSON'
{
JSON
expect_fail '无效 JSON' 2026-12-01 '不是有效 JSON 对象'

write_calendar <<'JSON'
{
  "version": 1,
  "lead_days": 14,
  "blocked_ranges": [],
  "windows": [
    { "id": "2027-Q1", "status": "completed", "starts_on": "2027-02-30", "ends_on": "2027-03-05" },
    { "id": "2027-Q2", "status": "scheduled", "starts_on": "2027-04-12", "ends_on": "2027-04-16" }
  ]
}
JSON
expect_fail '2 月 30 日回滚' 2026-12-01 '的日期必须是 UTC 日期'

write_calendar <<'JSON'
{
  "version": 1,
  "lead_days": 14,
  "blocked_ranges": [],
  "windows": [
    { "id": "2027-Q1", "status": "completed", "starts_on": "2027-01-12", "ends_on": "2027-01-16" },
    { "id": "2027-Q2", "status": "scheduled", "starts_on": "2027-04-12", "ends_on": "2027-04-16" }
  ]
}
JSON
expect_fail '窗口不是从周一开始' 2026-12-01 '必须从周一开始'

write_calendar <<'JSON'
{
  "version": 1,
  "lead_days": 14,
  "blocked_ranges": [],
  "windows": [
    { "id": "2027-Q1", "status": "completed", "starts_on": "2027-01-11", "ends_on": "2027-01-17" },
    { "id": "2027-Q2", "status": "scheduled", "starts_on": "2027-04-12", "ends_on": "2027-04-16" }
  ]
}
JSON
expect_fail '六天窗口' 2026-12-01 '共 5 个工作日'

write_calendar <<'JSON'
{
  "version": 1,
  "lead_days": 14,
  "blocked_ranges": [
    { "name": "四月冻结", "starts_on": "2027-04-01", "ends_on": "2027-04-30" }
  ],
  "windows": [
    { "id": "2027-Q1", "status": "completed", "starts_on": "2027-01-11", "ends_on": "2027-01-15" },
    { "id": "2027-Q2", "status": "scheduled", "starts_on": "2027-04-12", "ends_on": "2027-04-16" }
  ]
}
JSON
expect_fail '窗口与冻结区间重叠' 2026-12-01 '重叠'

write_calendar <<'JSON'
{
  "version": 1,
  "lead_days": 14,
  "blocked_ranges": [],
  "windows": [
    { "id": "2027-Q1", "status": "scheduled", "starts_on": "2027-01-11", "ends_on": "2027-01-15" },
    { "id": "2027-Q2", "status": "scheduled", "starts_on": "2027-04-12", "ends_on": "2027-04-16" }
  ]
}
JSON
expect_fail '窗口已逾期但仍为 scheduled' 2027-02-01 '已逾期'

write_calendar <<'JSON'
{
  "version": 1,
  "lead_days": 14,
  "blocked_ranges": [],
  "windows": [
    { "id": "2027-Q1", "status": "completed", "starts_on": "2027-01-11", "ends_on": "2027-01-15" },
    { "id": "2027-Q2", "status": "completed", "starts_on": "2027-04-12", "ends_on": "2027-04-16" }
  ]
}
JSON
expect_fail '没有下一次窗口' 2027-05-01 '缺少下一次升级窗口'

write_calendar <<'JSON'
{
  "version": 1,
  "lead_days": 14,
  "blocked_ranges": [],
  "windows": [
    { "id": "2027-Q1", "status": "completed", "starts_on": "2027-01-11", "ends_on": "2027-01-15" },
    { "id": "2027-Q3", "status": "scheduled", "starts_on": "2027-07-12", "ends_on": "2027-07-16" }
  ]
}
JSON
expect_fail '季度不连续' 2026-12-01 '必须按季度连续'

expect_fail '--today 不是 UTC 日期' 2026-2-3 '必须是 UTC 日期 YYYY-MM-DD'

printf 'dependency-cadence 自测通过\n'
