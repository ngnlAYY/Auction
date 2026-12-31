#!/usr/bin/env bash
# 验证运行账号权限门禁的作用域、放行与失败关闭，同时核对退出码、输出与行号。

set -euo pipefail
cd "$(dirname "$0")/../.."
# shellcheck source=ci/checks/selftest.sh
source ci/checks/selftest.sh
selftest_fixture

cat >"$fixture/manifest" <<'TXT'
# 夹具清单
a_log INSERT
b_state INSERT,UPDATE,DELETE
c_cols INSERT,UPDATE(x|y)
d_ins INSERT(p|q)
TXT
printf '%s\t%s\n' "$fixture/allowed_macro.rs" '夹具：含 concat! 片段' >"$fixture/allow"

cat >"$fixture/allowed.rs" <<'RUST'
// "SELECT 1 FROM a_log FOR UPDATE"
const TABLE_LOCK: &str = "SELECT id FROM b_state WHERE id = $1 FOR UPDATE";
const COLUMN_LOCK: &str = "SELECT id FROM c_cols WHERE id = $1 FOR UPDATE";
const OF_LOCK: &str = "SELECT b.id FROM b_state b JOIN a_log l ON l.id = b.id FOR UPDATE OF b";
const EXISTS_LOCK: &str = "SELECT id FROM b_state s
    WHERE EXISTS (SELECT 1 FROM a_log l WHERE l.id = s.id) FOR UPDATE";
const UPSERT: &str = "INSERT INTO b_state (id) VALUES ($1) ON CONFLICT (id) DO UPDATE SET id = $1";
const CASCADE: &str = "CREATE TABLE t (a int REFERENCES b_state ON UPDATE CASCADE)";
const INSERT_ONLY: &str = "INSERT INTO a_log (id) VALUES ($1) ON CONFLICT DO NOTHING";
const COLUMN_INSERT: &str = "INSERT INTO d_ins (p) VALUES ($1)";
const RAW: &str = r#"SELECT 1 FROM b_state FOR UPDATE"#;
const CTE: &str = "WITH moved AS (SELECT 1) SELECT * FROM moved FOR UPDATE";
const CHAR: char = '"'; // FOR UPDATE 在注释里
const DELETE_OK: &str = "DELETE FROM b_state WHERE id = $1";
const CTE_INSERT: &str = "WITH n AS (INSERT INTO a_log (id) VALUES ($1) RETURNING id)
    INSERT INTO b_state (id) SELECT id FROM n ON CONFLICT (id) DO UPDATE SET id = 1";
RUST
cat >"$fixture/allowed_macro.rs" <<'RUST'
const TAIL: &str = " FOR UPDATE";
RUST
allowed_output=$(printf '%s\0' "$fixture/allowed.rs" "$fixture/allowed_macro.rs" |
	perl ci/checks/runtime-grants.pl "$fixture/manifest" "$fixture/allow" 2>&1) ||
	{ printf '运行账号权限门禁回归失败，合法夹具被拒绝：%s\n' "$allowed_output" >&2; exit 1; }
[[ "$allowed_output" == '运行账号权限门禁通过' ]] ||
	{ printf '运行账号权限门禁回归失败，合法夹具输出不符：%s\n' "$allowed_output" >&2; exit 1; }

cat >"$fixture/forbidden.rs" <<'RUST'
const L1: &str = "SELECT 1 FROM a_log FOR UPDATE";
const L2: &str = "SELECT 1 FROM a_log FOR NO KEY UPDATE";
const L3: &str = "SELECT 1 FROM a_log FOR SHARE";
const L4: &str = "SELECT 1 FROM a_log FOR KEY SHARE";
const L5: &str = "SELECT 1 FROM b_state b JOIN a_log l ON l.id = b.id FOR UPDATE";
const L6: &str = "WITH x AS (SELECT 1 FROM a_log FOR UPDATE) SELECT * FROM x";
const L7: &str = "UPDATE public.a_log SET id = 1";
const L8: &str = "DELETE FROM a_log WHERE id = 1";
const L9: &str = "INSERT INTO a_log (id) VALUES (1) ON CONFLICT (id) DO UPDATE SET id = 2";
const L10: &str = "SELECT 1 FROM a_log, b_state FOR UPDATE OF a_log";
const L11: &str = "INSERT INTO nope (id) VALUES (1)
    ; DELETE FROM c_cols";
const L12: &str = "SELECT 1 FROM d_ins FOR SHARE; UPDATE d_ins SET p = 1";
const L13: &str = " FOR UPDATE";
const L14: &str = " WHERE a.id = $1 FOR UPDATE OF a";
const L15: &str = " FROM b_state) SELECT 1 FROM a_log AS a FOR UPDATE OF a";
RUST
status=0
diagnostic=$(printf '%s\0' "$fixture/forbidden.rs" |
	perl ci/checks/runtime-grants.pl "$fixture/manifest" "$fixture/allow" 2>&1) || status=$?
expected=$(printf '%s\n' \
	"$fixture/forbidden.rs:1 a_log 行锁" "$fixture/forbidden.rs:2 a_log 行锁" \
	"$fixture/forbidden.rs:3 a_log 行锁" "$fixture/forbidden.rs:4 a_log 行锁" \
	"$fixture/forbidden.rs:5 a_log 行锁" "$fixture/forbidden.rs:6 a_log 行锁" \
	"$fixture/forbidden.rs:7 a_log UPDATE" "$fixture/forbidden.rs:8 a_log DELETE" \
	"$fixture/forbidden.rs:9 a_log ON CONFLICT DO UPDATE" "$fixture/forbidden.rs:10 a_log 行锁" \
	"$fixture/forbidden.rs:11 c_cols DELETE" "$fixture/forbidden.rs:13 d_ins 行锁" \
	"$fixture/forbidden.rs:13 d_ins UPDATE" "$fixture/forbidden.rs:14 ? 行锁无法解析表" "$fixture/forbidden.rs:15 ? 行锁无法解析表" \
	"$fixture/forbidden.rs:16 a_log 行锁" |
	sort)
actual=$(printf '%s\n' "$diagnostic" | grep -F "$fixture/forbidden.rs:" | sort || true)
if [[ $status -ne 1 || $actual != "$expected" ]] ||
	[[ $diagnostic != *'运行账号没有这些权限'* ]]; then
	printf '%s\n' '运行账号权限门禁回归失败，退出码、诊断表头或行号不匹配。' \
		"退出码：$status（预期 1）" "实际：" "$actual" "预期：" "$expected" "$diagnostic" >&2
	exit 1
fi

# 放行文件只豁免无法解析的字面量：同文件里对只追加表的行锁仍须报错。
cat >"$fixture/allowed_macro.rs" <<'RUST'
const TAIL: &str = " FOR UPDATE";
const LOCK: &str = "SELECT 1 FROM a_log FOR UPDATE";
RUST
status=0
diagnostic=$(printf '%s\0' "$fixture/allowed_macro.rs" |
	perl ci/checks/runtime-grants.pl "$fixture/manifest" "$fixture/allow" 2>&1) || status=$?
if [[ $status -ne 1 || $diagnostic != *"$fixture/allowed_macro.rs:2 a_log 行锁"* ||
	$diagnostic == *"allowed_macro.rs:1 "* ]]; then
	printf '%s\n' '运行账号权限门禁回归失败，放行文件不应豁免可解析的行锁。' \
		"退出码：$status（预期 1）" "$diagnostic" >&2
	exit 1
fi

# 放行项过期：文件里已没有无法解析的字面量。
printf 'const OK: &str = "SELECT 1 FROM b_state FOR UPDATE";\n' >"$fixture/allowed_macro.rs"
status=0
diagnostic=$(printf '%s\0' "$fixture/allowed_macro.rs" |
	perl ci/checks/runtime-grants.pl "$fixture/manifest" "$fixture/allow" 2>&1) || status=$?
if [[ $status -ne 1 || $diagnostic != *'放行项已过期'* ]]; then
	printf '%s\n' '运行账号权限门禁回归失败，过期放行项没有报错。' \
		"退出码：$status（预期 1）" "$diagnostic" >&2
	exit 1
fi
printf '%s\n' '运行账号权限门禁回归通过'
