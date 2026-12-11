# 门禁自测共享夹具：调用方先设 SELFTEST_LABEL（失败信息前缀），再 source 本文件。
# 提供 fail（输出失败并退出）与 selftest_fixture（建临时目录到 $fixture，退出时清理）。

fail() {
	printf '%s：%s\n' "$SELFTEST_LABEL" "$1" >&2
	exit 1
}

selftest_fixture() {
	fixture=$(mktemp -d)
	trap 'rm -rf -- "$fixture"' EXIT
}

# must_fail 变量名 失败信息 命令…：命令应以非零退出；其合并输出存入调用方的变量。
must_fail() {
	local -n must_fail_out=$1
	local must_fail_msg=$2
	shift 2
	if must_fail_out=$("$@" 2>&1); then
		fail "$must_fail_msg"
	fi
}

# expect_has 文本 子串 失败信息：文本应包含子串（按字面匹配）。
expect_has() {
	[[ "$1" == *"$2"* ]] || fail "$3"
}
