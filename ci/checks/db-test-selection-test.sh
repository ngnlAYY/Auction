#!/usr/bin/env bash
# 验证数据库用例选择门禁的路径推导、属性匹配、退出码与行号。

set -euo pipefail
cd "$(dirname "$0")/../.."
# shellcheck source=ci/checks/selftest.sh
source ci/checks/selftest.sh
selftest_fixture
root="$fixture/crates/auction-storage/tests"
mkdir -p "$root/postgres/support" "$root/postgres/consignment" "$root/postgres/nested" \
	"$root/postgres_audit"

cat >"$root/postgres/allowed.rs" <<'RUST'
#[tokio::test]
async fn postgres_named_case() {}

#[tokio::test(flavor = "multi_thread")]
async fn postgres_with_arguments() {}

#[tokio::test]
#[ignore = "热点基准"]
async fn perf_case() {}

// #[tokio::test]
// async fn commented_out() {}
const TEXT: &str = "#[test] fn in_string() {}";

#[cfg(test)]
fn helper_without_test_attribute() {}
RUST
cat >"$root/postgres/consignment/mod.rs" <<'RUST'
#[tokio::test]
async fn postgres_in_consignment() {}
RUST
cat >"$root/postgres/nested/postgres_group.rs" <<'RUST'
#[test]
fn module_path_carries_prefix() {}
RUST
cat >"$root/postgres/support/mod.rs" <<'RUST'
#[tokio::test]
async fn support_helper_is_skipped() {}
RUST
cat >"$root/postgres_audit/main.rs" <<'RUST'
#[tokio::test]
async fn postgres_audit_case() {}
RUST
allowed_output=$(find "$root" -name '*.rs' -print0 | perl ci/checks/db-test-selection.pl 2>&1) ||
	{ printf '数据库用例选择门禁回归失败，合法夹具被拒绝：%s\n' "$allowed_output" >&2; exit 1; }
[[ "$allowed_output" == '数据库用例选择门禁通过' ]] ||
	{ printf '数据库用例选择门禁回归失败，合法夹具输出不符：%s\n' "$allowed_output" >&2; exit 1; }

status=0
diagnostic=$(find "$root/postgres" -name '*.rs' -print0 | perl ci/checks/db-test-selection.pl 2>&1) || status=$?
[[ $status -ne 0 && $diagnostic == *'tests/postgres_audit 下未找到测试源码'* ]] ||
	{ printf '数据库用例选择门禁回归失败，缺失目标目录未失败关闭：%s\n' "$diagnostic" >&2; exit 1; }

cat >"$root/postgres/forbidden.rs" <<'RUST'
#[tokio::test]
async fn plain_name() {}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn plain_with_arguments() {}

#[test]
fn plain_sync() {}
RUST
cat >"$root/postgres/nested/plain.rs" <<'RUST'
#[tokio::test]
async fn nested_plain() {}
RUST
# 只靠 consignment:: 被选中的用例在不带分片参数的全量里不会运行，同样拒绝。
cat >"$root/postgres/consignment/plain.rs" <<'RUST'
#[tokio::test]
async fn consignment_plain() {}
RUST
mkdir -p "$root/postgres_audit/consignment"
cat >"$root/postgres_audit/consignment/mod.rs" <<'RUST'
#[tokio::test]
async fn audit_consignment_not_selected() {}
RUST
status=0
diagnostic=$(find "$root" -name '*.rs' -print0 | perl ci/checks/db-test-selection.pl 2>&1) || status=$?
expected=$(printf '%s\n' \
	"$root/postgres/forbidden.rs:2 plain_name" \
	"$root/postgres/forbidden.rs:5 plain_with_arguments" \
	"$root/postgres/forbidden.rs:8 plain_sync" \
	"$root/postgres/nested/plain.rs:2 nested_plain" \
	"$root/postgres/consignment/plain.rs:2 consignment_plain" \
	"$root/postgres_audit/consignment/mod.rs:2 audit_consignment_not_selected" | sort)
actual=$(printf '%s\n' "$diagnostic" | grep -F "$root/" | sort || true)
if [[ $status -ne 1 || $actual != "$expected" ]] || [[ $diagnostic != *'不会被 mise run test-db'* ]]; then
	printf '%s\n' '数据库用例选择门禁回归失败，退出码、诊断表头或行号不匹配。' \
		"退出码：$status（预期 1）" "实际：" "$actual" "预期：" "$expected" "$diagnostic" >&2
	exit 1
fi
printf '%s\n' '数据库用例选择门禁回归通过'
