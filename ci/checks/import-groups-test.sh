#!/usr/bin/env bash
# 验证导入分组门禁的块边界：块尾之后条目的注释、跨行属性与函数体内的 use，并核对行号。

set -euo pipefail
cd "$(dirname "$0")/../.."

SELFTEST_LABEL='导入分组门禁回归失败'
# shellcheck source=ci/checks/selftest.sh
source ci/checks/selftest.sh
selftest_fixture

run_gate() {
	printf '%s\0' "$@" | perl ci/checks/import-groups.pl
}

# 函数体内的 use 不检查；块内含注释时整块不检查。
cat >"$fixture/allowed.rs" <<'RUST'
use std::fmt;

#[cfg(any(
    unix,
    windows
))]
use serde::Serialize;

use crate::x::Y;

/// 条目说明。
pub fn local() {
    let value = 1;

    use crate::x::Z;
    use std::mem;
}

mod commented {
    use std::fmt;
    // 说明这条导入。
    use crate::x::Y;
}
RUST
allowed_output=$(run_gate "$fixture/allowed.rs" 2>&1) || fail "合法夹具被拒绝：$allowed_output"
[[ -z "$allowed_output" ]] || fail "合法夹具应无输出：$allowed_output"

# 紧随其后的条目带文档注释，不能让整个导入块跳过检查。
cat >"$fixture/trailing_comment.rs" <<'RUST'
use std::fmt;
use crate::x::Y;

/// 条目说明。
pub struct Documented;
RUST
# 跨行属性属于它修饰的 use，不结束导入块。
cat >"$fixture/multiline_attribute.rs" <<'RUST'
use std::fmt;
#[cfg(any(
    unix,
    windows
))]
use crate::x::Y;
RUST
for name in trailing_comment multiline_attribute; do
	must_fail diagnostic "$name 应被拒绝" run_gate "$fixture/$name.rs"
	expect_has "$diagnostic" "$fixture/$name.rs:1: 不同分组之间需要恰好一个空行" "$name 诊断不符：$diagnostic"
done
printf '%s\n' '导入分组门禁回归通过'
