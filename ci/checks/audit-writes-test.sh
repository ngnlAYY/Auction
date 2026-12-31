#!/usr/bin/env bash
# 验证审计写入失败分类门禁的语句边界：分类调用必须落在写入所在的同一执行语句内。

set -euo pipefail
cd "$(dirname "$0")/../.."
SELFTEST_LABEL='审计写入门禁回归失败'
# shellcheck source=ci/checks/selftest.sh
source ci/checks/selftest.sh
selftest_fixture

cat >"$fixture/allowed.rs" <<'RUST'
async fn direct() {
    sqlx::query("INSERT INTO public.audit_records (id) VALUES ($1)")
        .bind(Row { id })
        .execute(&mut *tx)
        .await
        .record_audit_failure()?;
}

async fn matched() {
    match sqlx::query("INSERT INTO audit_records (id) VALUES (1)")
        .execute(&mut *tx)
        .await
        .record_audit_failure()
    {
        Ok(_) => {}
        Err(error) => return Err(error),
    }
}

async fn selected() {
    sqlx::query(if flag { "INSERT INTO audit_records VALUES (1)" } else { "SELECT 1" })
        .execute(&mut *tx)
        .await
        .record_audit_failure()?;
}

async fn nested() {
    sqlx::query(concat!("INSERT INTO audit_records (id) ", "VALUES ($1)"))
        .bind(Row { id })
        .execute(&mut *tx)
        .await
        .record_audit_failure()?;
}
RUST
printf '%s\0' "$fixture/allowed.rs" | perl ci/checks/audit-writes.pl >/dev/null ||
	fail '合法夹具被拒绝'

cat >"$fixture/forbidden.rs" <<'RUST'
async fn unclassified() {
    match sqlx::query("INSERT INTO audit_records (id) VALUES (1)")
        .execute(&mut *tx)
        .await
    {
        Ok(_) => {}
        Err(error) => return Err(error),
    }
    let connection = pool.acquire().await.record_audit_failure()?;
}

async fn classified_only_inside_a_branch() {
    match sqlx::query("INSERT INTO audit_records (id) VALUES (1)")
        .execute(&mut *tx)
        .await
    {
        Ok(_) => other().await.record_audit_failure()?,
        Err(error) => return Err(error),
    }
}
RUST
must_fail diagnostic '块表达式借用后继语句的分类调用却放行' \
	perl ci/checks/audit-writes.pl < <(printf '%s\0' "$fixture/forbidden.rs")
expect_has "$diagnostic" "$fixture/forbidden.rs:2" '诊断缺少文件与行号'
expect_has "$diagnostic" "$fixture/forbidden.rs:13" '分支内的分类调用被当成本次写入的分类'

printf '%s\n' '审计写入门禁回归通过'
