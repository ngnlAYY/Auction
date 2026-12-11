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
