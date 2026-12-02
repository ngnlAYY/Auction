#!/usr/bin/env bash
# 验证 SQL 时钟门禁的字面量边界、退出码与行号。

set -euo pipefail
cd "$(dirname "$0")/../.."
fixture=$(mktemp -d)
trap 'rm -rf -- "$fixture"' EXIT

cat >"$fixture/allowed.rs" <<'RUST'
// "SELECT clock_timestamp(), clock_timestamp()"
/* 注释 /* 嵌套注释 */ "SELECT clock_timestamp(), clock_timestamp()" */
const UPDATE: &str = "WITH sql_clock AS MATERIALIZED (SELECT clock_timestamp() AS at)
    UPDATE example SET a = (SELECT at FROM sql_clock), b = (SELECT at FROM sql_clock)";
const RAW: &str = r##"SELECT transaction_timestamp(), '带 " 和 "# 的文本'"##;
const QUOTE: char = '"';
const NON_CLOCK: &str = "SELECT custom_now(), custom_clock_timestamp()";
const STABLE: &str = "SELECT now(), now(), transaction_timestamp(),
    transaction_timestamp(), statement_timestamp(), statement_timestamp()";
const MIXED: &str = r#"SELECT clock_timestamp(), now(), now(),
    transaction_timestamp(), statement_timestamp(), CURRENT_TIMESTAMP"#;
RUST
cat >"$fixture/allowed.rs" <<'RUST'
// "SELECT clock_timestamp(), clock_timestamp()"
/* 注释 /* 嵌套注释 */ "SELECT clock_timestamp(), clock_timestamp()" */
const UPDATE: &str = "WITH sql_clock AS MATERIALIZED (SELECT clock_timestamp() AS at)
    UPDATE example SET a = (SELECT at FROM sql_clock), b = (SELECT at FROM sql_clock)";
const RAW: &str = r##"SELECT transaction_timestamp(), '带 " 和 "# 的文本'"##;
const QUOTE: char = '"';
const NON_CLOCK: &str = "SELECT custom_now(), custom_clock_timestamp()";
const STABLE: &str = "SELECT now(), now(), transaction_timestamp(),
    transaction_timestamp(), statement_timestamp(), statement_timestamp()";
const MIXED: &str = r#"SELECT clock_timestamp(), now(), now(),
    transaction_timestamp(), statement_timestamp(), CURRENT_TIMESTAMP"#;
RUST
# 正例必须同时核对退出码与输出：扫描器若打印诊断却仍以 0 退出，或输出多余噪声，
# 只看退出码会让回归静默通过。
allowed_output=$(printf '%s\0' "$fixture/allowed.rs" | perl ci/checks/sql-clock.pl 2>&1) ||
	{ printf 'SQL 时钟门禁回归失败，合法夹具被拒绝：%s\n' "$allowed_output" >&2; exit 1; }
[[ "$allowed_output" == 'SQL 时钟门禁通过' ]] ||
	{ printf 'SQL 时钟门禁回归失败，合法夹具输出不符：%s\n' "$allowed_output" >&2; exit 1; }

cat >"$fixture/forbidden.rs" <<'RUST'
const ORDINARY: &str = "SELECT clock_timestamp(), clock_timestamp()";
const RAW: &str = r#"SELECT clock_timestamp(),
    pg_catalog.clock_timestamp ()"#;
const MULTILINE: &str = "SELECT statement_timestamp(), clock_timestamp(),
    CLOCK_TIMESTAMP (
    )";
const RAW_TRAILING_HASH: &str = r##"SELECT clock_timestamp(), "x", clock_timestamp()"###;
RUST
status=0
diagnostic=$(printf '%s\0' "$fixture/forbidden.rs" | perl ci/checks/sql-clock.pl 2>&1) || status=$?
expected=$(printf '%s\n' "$fixture/forbidden.rs:"{1,2,4,7})
# 不按固定行数剥掉表头：只取属于夹具文件的行，表头丢失/换行时由下面的显式断言发现，
# 也不会把真实诊断误删。失败输出同时给出退出码与实际/期望值。
actual=$(printf '%s\n' "$diagnostic" | grep -F "$fixture/forbidden.rs:" || true)
if [[ $status -ne 1 || $actual != "$expected" ]] ||
	[[ $diagnostic != *'每个 SQL 字面量只允许调用一次 clock_timestamp()'* ]]; then
	printf '%s\n' 'SQL 时钟门禁回归失败，退出码、诊断表头或行号不匹配。' \
		"退出码：$status（预期 1）" "实际：$actual" "预期：$expected" "$diagnostic" >&2
	exit 1
fi
printf '%s\n' 'SQL 时钟门禁回归通过'
