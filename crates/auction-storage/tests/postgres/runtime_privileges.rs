//! 验收：服务进程以运行账号连接时不能执行 DDL、`TRUNCATE`，也不能改写只追加表。
//!
//! 运行账号权限由迁移 081/097 的 `apply_auction_runtime_privileges` 授予：全部表只读，写入面逐表
//! 显式授权，只追加表只授予 `INSERT`。表 owner 天然拥有 DDL 与 `TRUNCATE`，无法靠 REVOKE 收口，
//! 因此服务必须以非 owner 的运行账号连接。这里断言权限层（SQLSTATE `42501`）先于只追加触发器拒绝。
//! 入口见 `mise run test-db`。

use std::collections::BTreeSet;

use auction_storage::{DatabaseStore, apply_runtime_privileges};

use crate::support;
use crate::support::query_ext::{FetchExt, RunExt};

/// 迁移以触发器保护的只追加表（抽样覆盖竞价、审计、结算、资金、投递证明、开关事实、通知模板修订、
/// 结算退件证据以及 000155 收口的 12 张只追加命令/资金分录与收据表）。
const APPEND_ONLY_TABLES: [&str; 26] = [
    "audit_records",
    "bids",
    "auction_settlements",
    "lot_settlements",
    "compensation_ledger",
    "delivery_dispositions",
    "delivery_sent_confirmations",
    "runtime_switch_events",
    "mail_template_events",
    "settlement_return_evidence",
    "user_blacklist_history",
    "credential_admin_commands",
    "delivery_admin_commands",
    "forum_sync_admin_commands",
    "mail_admin_commands",
    "mail_commands",
    "rules_admin_commands",
    "settlement_funding_commands",
    "settlement_internal_commands",
    "settlement_recovery_commands",
    "user_mail_commands",
    "settlement_funding_entries",
    "settlement_funding_receipts",
    "settlement_funding_collection_reserves",
    "feedback_submissions",
    "feedback_dispositions",
];

const INSUFFICIENT_PRIVILEGE: &str = "42501";

/// 授权链上的全部入口：公开入口与逐版改名得到的前驱；都必须只允许 owner 执行。
const RUNTIME_PRIVILEGE_FUNCTIONS: [&str; 18] = [
    "public.apply_auction_runtime_privileges()",
    "public.apply_auction_runtime_privileges_000117()",
    "public.apply_auction_runtime_privileges_000122()",
    "public.apply_auction_runtime_privileges_000132()",
    "public.apply_auction_runtime_privileges_000134()",
    "public.apply_auction_runtime_privileges_000135()",
    "public.apply_auction_runtime_privileges_000136()",
    "public.apply_auction_runtime_privileges_000137()",
    "public.apply_auction_runtime_privileges_000143()",
    "public.apply_auction_runtime_privileges_000153()",
    "public.apply_auction_runtime_privileges_000155()",
    "public.apply_auction_runtime_privileges_000156()",
    "public.apply_auction_runtime_privileges_000157()",
    "public.apply_auction_runtime_privileges_000161()",
    "public.apply_auction_runtime_privileges_000163()",
    "public.apply_auction_runtime_privileges_000165()",
    "public.apply_auction_runtime_privileges_000172()",
    "public.apply_auction_runtime_privileges_000175()",
];

/// 执行一条语句并返回数据库错误码；成功返回 `None`。
async fn sqlstate(store: &DatabaseStore, sql: &str) -> Option<String> {
    match sqlx::query(sqlx::AssertSqlSafe(sql.to_owned())).execute(store.postgres_pool()).await {
        Ok(_) => None,
        Err(error) => {
            Some(error.as_database_error().and_then(sqlx::error::DatabaseError::code).map_or_else(
                || format!("non-database error: {error}"),
                std::borrow::Cow::into_owned,
            ))
        }
    }
}

async fn first_column(store: &DatabaseStore, table: &str) -> String {
    sqlx::query_scalar(
        "SELECT column_name::text FROM information_schema.columns
         WHERE table_schema = 'public' AND table_name = $1
         ORDER BY ordinal_position LIMIT 1",
    )
    .bind(table)
    .one(store.postgres_pool(), "读取表的首列")
    .await
}

/// 指定角色是否持有函数的 EXECUTE 权限。
async fn function_executable(store: &DatabaseStore, role: &str, function: &str) -> bool {
    sqlx::query_scalar(
        "SELECT pg_catalog.has_function_privilege($1, $2::pg_catalog.regprocedure, 'EXECUTE')",
    )
    .bind(role)
    .bind(function)
    .one(store.postgres_pool(), "读取角色函数执行授权")
    .await
}

/// PUBLIC 是否直接持有函数的 EXECUTE 权限；默认 ACL 也按 `acldefault` 展开后判断。
async fn public_executable(store: &DatabaseStore, function: &str) -> bool {
    sqlx::query_scalar(
        "SELECT EXISTS (
             SELECT 1
             FROM pg_catalog.pg_proc AS procedure
             CROSS JOIN LATERAL pg_catalog.aclexplode(COALESCE(
                 procedure.proacl,
                 pg_catalog.acldefault('f'::\"char\", procedure.proowner)
             )) AS acl
             WHERE procedure.oid = $1::pg_catalog.regprocedure
               AND acl.grantee = 0
               AND acl.privilege_type = 'EXECUTE'
         )",
    )
    .bind(function)
    .one(store.postgres_pool(), "读取 PUBLIC 函数执行授权")
    .await
}

/// 把授权链全部函数的 ACL 置回 `--no-privileges` 恢复后的默认状态，并显式授给运行账号。
async fn restore_default_function_acls(store: &DatabaseStore) {
    for function in RUNTIME_PRIVILEGE_FUNCTIONS {
        let statement = format!("GRANT EXECUTE ON FUNCTION {function} TO PUBLIC, auction_runtime");
        sqlx::query(sqlx::AssertSqlSafe(statement))
            .run(store.postgres_pool(), "恢复默认函数 ACL")
            .await;
    }
}

/// 迁移目标 schema（`public`）里全部函数、表、视图、序列与列的显式授权项，每项一行
/// `对象种类 对象名 受权者 权限[ WITH GRANT OPTION]`；默认 ACL 按 `acldefault` 展开，对象 owner 记作
/// `OWNER`，与迁移账号的角色名无关。不比较授权者：恢复与迁移都由 owner 授出。
async fn acl_snapshot(store: &DatabaseStore) -> BTreeSet<String> {
    sqlx::query_scalar(
        "SELECT acl_entry.object_kind || ' ' || acl_entry.object_name || ' '
                || CASE WHEN acl_entry.grantee = acl_entry.owner_oid THEN 'OWNER'
                        WHEN acl_entry.grantee = 0 THEN 'PUBLIC'
                        ELSE acl_entry.grantee::pg_catalog.regrole::text END
                || ' ' || acl_entry.privilege_type
                || CASE WHEN acl_entry.is_grantable THEN ' WITH GRANT OPTION' ELSE '' END
         FROM (
             SELECT 'function' AS object_kind,
                    procedure.oid::pg_catalog.regprocedure::text AS object_name,
                    procedure.proowner AS owner_oid, entry.grantee, entry.privilege_type,
                    entry.is_grantable
             FROM pg_catalog.pg_proc AS procedure
             CROSS JOIN LATERAL pg_catalog.aclexplode(COALESCE(
                 procedure.proacl, pg_catalog.acldefault('f'::\"char\", procedure.proowner)
             )) AS entry
             WHERE procedure.pronamespace = 'public'::pg_catalog.regnamespace
             UNION ALL
             SELECT CASE WHEN relation.relkind = 'S' THEN 'sequence' ELSE 'relation' END,
                    relation.oid::pg_catalog.regclass::text, relation.relowner, entry.grantee,
                    entry.privilege_type, entry.is_grantable
             FROM pg_catalog.pg_class AS relation
             CROSS JOIN LATERAL pg_catalog.aclexplode(COALESCE(
                 relation.relacl,
                 pg_catalog.acldefault(
                     CASE WHEN relation.relkind = 'S' THEN 's'::\"char\" ELSE 'r'::\"char\" END,
                     relation.relowner
                 )
             )) AS entry
             WHERE relation.relnamespace = 'public'::pg_catalog.regnamespace
               AND relation.relkind IN ('r', 'p', 'v', 'm', 'S', 'f')
             UNION ALL
             SELECT 'column',
                    relation.oid::pg_catalog.regclass::text || '.'
                        || pg_catalog.quote_ident(attribute.attname),
                    relation.relowner, entry.grantee, entry.privilege_type, entry.is_grantable
             FROM pg_catalog.pg_attribute AS attribute
             JOIN pg_catalog.pg_class AS relation ON relation.oid = attribute.attrelid
             CROSS JOIN LATERAL pg_catalog.aclexplode(attribute.attacl) AS entry
             WHERE relation.relnamespace = 'public'::pg_catalog.regnamespace
               AND attribute.attnum > 0 AND NOT attribute.attisdropped
         ) AS acl_entry",
    )
    .all(store.postgres_pool(), "读取 public 对象 ACL")
    .await
    .into_iter()
    .collect()
}

/// 把 `public` 全部函数、表、视图与序列的 ACL 置成 `--no-owner --no-privileges` 恢复后的样子：
/// 收回 owner 以外所有受权者（含 PUBLIC 与列级授权）的权限，再按 `acldefault` 补回 owner 的全部权限与
/// 函数的 PUBLIC EXECUTE。属主不变，与以迁移 owner 执行的 `backup restore` 一致。
async fn reset_acls_as_restored(store: &DatabaseStore) {
    sqlx::raw_sql(
        "DO $reset$
         DECLARE
             target record;
             grantee_name text;
         BEGIN
             FOR target IN
                 SELECT procedure.oid::pg_catalog.regprocedure::text AS object_name,
                        procedure.proowner AS owner_oid,
                        COALESCE(procedure.proacl,
                                 pg_catalog.acldefault('f'::\"char\", procedure.proowner)) AS acl
                 FROM pg_catalog.pg_proc AS procedure
                 WHERE procedure.pronamespace = 'public'::pg_catalog.regnamespace
             LOOP
                 FOR grantee_name IN
                     SELECT DISTINCT CASE WHEN entry.grantee = 0 THEN 'PUBLIC'
                                          ELSE pg_catalog.quote_ident(role.rolname) END
                     FROM pg_catalog.aclexplode(target.acl) AS entry
                     LEFT JOIN pg_catalog.pg_roles AS role ON role.oid = entry.grantee
                     WHERE entry.grantee <> target.owner_oid
                 LOOP
                     EXECUTE format('REVOKE ALL ON FUNCTION %s FROM %s',
                                    target.object_name, grantee_name);
                 END LOOP;
                 EXECUTE format('GRANT ALL ON FUNCTION %s TO %I, PUBLIC',
                                target.object_name, target.owner_oid::pg_catalog.regrole);
             END LOOP;

             FOR target IN
                 SELECT relation.oid AS relation_oid,
                        relation.oid::pg_catalog.regclass::text AS object_name,
                        CASE WHEN relation.relkind = 'S' THEN 'SEQUENCE' ELSE 'TABLE' END
                            AS object_kind,
                        relation.relowner AS owner_oid,
                        COALESCE(relation.relacl, pg_catalog.acldefault(
                            CASE WHEN relation.relkind = 'S' THEN 's'::\"char\"
                                 ELSE 'r'::\"char\" END,
                            relation.relowner
                        )) AS acl
                 FROM pg_catalog.pg_class AS relation
                 WHERE relation.relnamespace = 'public'::pg_catalog.regnamespace
                   AND relation.relkind IN ('r', 'p', 'v', 'm', 'S', 'f')
             LOOP
                 FOR grantee_name IN
                     SELECT DISTINCT CASE WHEN granted.grantee = 0 THEN 'PUBLIC'
                                          ELSE pg_catalog.quote_ident(role.rolname) END
                     FROM (
                         SELECT entry.grantee FROM pg_catalog.aclexplode(target.acl) AS entry
                         UNION
                         SELECT entry.grantee
                         FROM pg_catalog.pg_attribute AS attribute
                         CROSS JOIN LATERAL pg_catalog.aclexplode(attribute.attacl) AS entry
                         WHERE attribute.attrelid = target.relation_oid
                           AND attribute.attnum > 0 AND NOT attribute.attisdropped
                     ) AS granted
                     LEFT JOIN pg_catalog.pg_roles AS role ON role.oid = granted.grantee
                     WHERE granted.grantee <> target.owner_oid
                 LOOP
                     EXECUTE format('REVOKE ALL ON %s %s FROM %s',
                                    target.object_kind, target.object_name, grantee_name);
                 END LOOP;
                 EXECUTE format('GRANT ALL ON %s %s TO %I', target.object_kind,
                                target.object_name, target.owner_oid::pg_catalog.regrole);
             END LOOP;
         END
         $reset$",
    )
    .execute(store.postgres_pool())
    .await
    .expect("把 public 对象 ACL 置成恢复后的默认状态");
}

#[tokio::test]
async fn postgres_runtime_account_cannot_run_ddl_truncate_or_rewrite_append_only_tables() {
    let (database, runtime) = support::TestDatabase::runtime().await;
    let maintenance = database.maintenance_store().await.expect("以维护账号连接");

    // 前提：被测连接确实是 auction_runtime 的非超级用户成员，而不是 owner。
    let (superuser, member, owns_tables): (bool, bool, bool) = sqlx::query_as(
        "SELECT r.rolsuper,
                pg_has_role(current_user, 'auction_runtime', 'MEMBER'),
                EXISTS (SELECT 1 FROM pg_tables
                        WHERE schemaname = 'public' AND tableowner = current_user)
         FROM pg_roles r WHERE r.rolname = current_user",
    )
    .one(runtime.postgres_pool(), "读取当前角色")
    .await;
    assert!(!superuser && member && !owns_tables, "被测连接必须是非 owner 的运行账号成员");

    // DDL：建表、改表、建索引、删表都在权限层被拒绝。
    for sql in [
        "CREATE TABLE public.w99_runtime_probe (id integer)",
        "ALTER TABLE public.audit_records ADD COLUMN w99_runtime_probe integer",
        "CREATE INDEX w99_runtime_probe ON public.bids (lot_id)",
        "DROP TABLE public.audit_records",
    ] {
        assert_eq!(sqlstate(&runtime, sql).await.as_deref(), Some(INSUFFICIENT_PRIVILEGE), "{sql}");
    }

    for table in APPEND_ONLY_TABLES {
        let column = first_column(&runtime, table).await;
        for sql in [
            format!("TRUNCATE public.{table}"),
            format!("UPDATE public.{table} SET {column} = {column} WHERE false"),
            format!("DELETE FROM public.{table} WHERE false"),
        ] {
            assert_eq!(
                sqlstate(&runtime, &sql).await.as_deref(),
                Some(INSUFFICIENT_PRIVILEGE),
                "{sql}"
            );
        }
    }

    // 对照：同一库上维护账号可以执行 DDL，说明拒绝来自运行账号的权限而不是语句本身。
    assert_eq!(
        sqlstate(&maintenance, "CREATE TABLE public.w99_runtime_probe (id integer)").await,
        None
    );
    assert_eq!(sqlstate(&maintenance, "DROP TABLE public.w99_runtime_probe").await, None);
}

#[tokio::test]
async fn postgres_runtime_privileges_replay_closes_entire_function_chain() {
    let (database, runtime) = support::TestDatabase::runtime().await;
    let maintenance = database.maintenance_store().await.expect("以维护账号连接");

    // 模拟 `--no-privileges` 恢复：全部授权链函数回到 PUBLIC 可执行，运行账号也能直接执行。
    restore_default_function_acls(&maintenance).await;
    for function in RUNTIME_PRIVILEGE_FUNCTIONS {
        assert!(public_executable(&maintenance, function).await, "{function} 应处于默认 ACL");
        assert!(
            function_executable(&maintenance, "auction_runtime", function).await,
            "恢复后 auction_runtime 应能执行 {function}"
        );
    }

    apply_runtime_privileges(maintenance.postgres_pool()).await.expect("重放运行账号授权函数");

    // 逻辑备份以运行账号执行 pg_dump：任何一张表或序列读不到都会让整次备份失败，授权重放后也必须全部可读。
    let unreadable: Vec<String> = sqlx::query_scalar(
        "SELECT c.relname::text
         FROM pg_catalog.pg_class AS c
         JOIN pg_catalog.pg_namespace AS n ON n.oid = c.relnamespace
         WHERE n.nspname = 'public' AND c.relkind IN ('r', 'p', 'S')
           AND NOT CASE WHEN c.relkind = 'S'
                   THEN pg_catalog.has_sequence_privilege('auction_runtime', c.oid, 'SELECT')
                   ELSE pg_catalog.has_table_privilege('auction_runtime', c.oid, 'SELECT') END
         ORDER BY c.relname",
    )
    .all(maintenance.postgres_pool(), "读取运行账号不可读的表与序列")
    .await;
    assert!(unreadable.is_empty(), "运行账号读不到：{unreadable:?}");

    for function in RUNTIME_PRIVILEGE_FUNCTIONS {
        assert!(!public_executable(&maintenance, function).await, "PUBLIC 不得执行 {function}");
        assert!(
            !function_executable(&maintenance, "auction_runtime", function).await,
            "auction_runtime 不得执行 {function}"
        );
        let statement = format!("SELECT {function}");
        assert_eq!(
            sqlstate(&runtime, &statement).await.as_deref(),
            Some(INSUFFICIENT_PRIVILEGE),
            "{statement}"
        );
    }
}

#[tokio::test]
async fn postgres_runtime_privileges_replay_keeps_funding_source_write_limits() {
    let (database, runtime) = support::TestDatabase::runtime().await;
    let maintenance = database.maintenance_store().await.expect("以维护账号连接");

    restore_default_function_acls(&maintenance).await;
    apply_runtime_privileges(maintenance.postgres_pool()).await.expect("重放运行账号授权函数");

    let table_update: bool = sqlx::query_scalar(
        "SELECT pg_catalog.has_table_privilege(
             'auction_runtime', 'public.settlement_funding_sources', 'UPDATE'
         )",
    )
    .one(maintenance.postgres_pool(), "读取来源表 UPDATE 授权")
    .await;
    assert!(!table_update, "运行账号不得拥有 settlement_funding_sources 整表 UPDATE");

    let issued_amount_update: bool = sqlx::query_scalar(
        "SELECT pg_catalog.has_column_privilege(
             'auction_runtime', 'public.settlement_funding_sources', 'issued_amount', 'UPDATE'
         )",
    )
    .one(maintenance.postgres_pool(), "读取 issued_amount 列 UPDATE 授权")
    .await;
    assert!(!issued_amount_update, "运行账号不得改写 issued_amount");

    assert_eq!(
        sqlstate(
            &runtime,
            "UPDATE public.settlement_funding_sources SET issued_amount = issued_amount WHERE false"
        )
        .await
        .as_deref(),
        Some(INSUFFICIENT_PRIVILEGE)
    );
}

/// 授权重放必须把 `--no-privileges` 恢复后的库带回迁移后的完整 ACL：函数、表、视图、序列与列的每一项
/// 显式授权都由 `apply_auction_runtime_privileges()` 重建，迁移里只写在授权函数之外的 REVOKE/GRANT 会在
/// 这里以差异列出。
#[tokio::test]
async fn postgres_runtime_privileges_replay_rebuilds_every_migrated_acl() {
    let (_database, owner) = support::TestDatabase::owner().await;
    let migrated = acl_snapshot(&owner).await;

    reset_acls_as_restored(&owner).await;
    // 前提：模拟确实回到了恢复后的默认 ACL：没有列级授权，表与序列只剩 owner，函数只剩 owner 与 PUBLIC。
    let restored = acl_snapshot(&owner).await;
    let unexpected: Vec<&String> = restored
        .iter()
        .filter(|entry| {
            let mut fields = entry.split(' ');
            let (kind, grantee) = (fields.next(), fields.nth(1));
            kind == Some("column")
                || !(grantee == Some("OWNER")
                    || (kind == Some("function") && grantee == Some("PUBLIC")))
        })
        .collect();
    assert!(unexpected.is_empty(), "模拟恢复后仍有非默认授权：{unexpected:?}");
    assert_ne!(restored, migrated, "模拟恢复应改变迁移后的 ACL");

    apply_runtime_privileges(owner.postgres_pool()).await.expect("重放运行账号授权函数");

    let replayed = acl_snapshot(&owner).await;
    let missing: Vec<&String> = migrated.difference(&replayed).collect();
    let extra: Vec<&String> = replayed.difference(&migrated).collect();
    assert!(
        missing.is_empty() && extra.is_empty(),
        "授权重放后的 ACL 与迁移后不一致\n缺少：{missing:#?}\n多出：{extra:#?}"
    );
}

#[tokio::test]
async fn postgres_000155_append_only_triggers_reject_owner_mutation_and_allow_credential_delete() {
    let (_database, maintenance) = support::TestDatabase::owner().await;

    // 即使作为表 owner，12 张新增只追加表的 TRUNCATE（含 CASCADE）也会被语句级触发器（55000）拒绝。
    for table in &APPEND_ONLY_TABLES[11..23] {
        let statement = format!("TRUNCATE public.{table} CASCADE");
        assert_eq!(
            sqlstate(&maintenance, &statement).await.as_deref(),
            Some("55000"),
            "{statement}"
        );
    }

    // 构造父 credential_keys 与子 credential_admin_commands，验证直接 UPDATE/DELETE 被拒绝，
    // 但删除父 credential_keys 引发的 ON DELETE SET NULL 外键动作可以正常执行。
    let key_id = uuid::Uuid::new_v4();
    let command_id = uuid::Uuid::new_v4();
    let digest = vec![7u8; 32];
    sqlx::query(
        "INSERT INTO public.credential_keys (
             id, credential_kind, scope, label, ciphertext, nonce, encryption_key_id, fingerprint
         ) VALUES ($1, 'mail_cookie', 'default', 'test-label', $2, $3, 'k1', 'fp-1')",
    )
    .bind(key_id)
    .bind(&[1u8, 2, 3][..])
    .bind(&[4u8; 12][..])
    .run(maintenance.postgres_pool(), "插入测试 credential_keys")
    .await;

    sqlx::query(
        "INSERT INTO public.credential_admin_commands (
             command_id, command_kind, request_digest, credential_id, result_payload
         ) VALUES ($1, 'import', $2, $3, '{}'::jsonb)",
    )
    .bind(command_id)
    .bind(&digest)
    .bind(key_id)
    .run(maintenance.postgres_pool(), "插入测试 credential_admin_commands")
    .await;

    assert_eq!(
        sqlstate(
            &maintenance,
            &format!("UPDATE public.credential_admin_commands SET credential_id = NULL WHERE command_id = '{command_id}'")
        )
        .await
        .as_deref(),
        Some("55000")
    );
    assert_eq!(
        sqlstate(
            &maintenance,
            &format!(
                "DELETE FROM public.credential_admin_commands WHERE command_id = '{command_id}'"
            )
        )
        .await
        .as_deref(),
        Some("55000")
    );

    // 删除父 credential_keys，验证 ON DELETE SET NULL 合法通过且子行 credential_id 置为 NULL。
    sqlx::query("DELETE FROM public.credential_keys WHERE id = $1")
        .bind(key_id)
        .run(
            maintenance.postgres_pool(),
            "删除父 credential_keys 应触发 ON DELETE SET NULL 并被放行",
        )
        .await;

    let after_credential_id: Option<uuid::Uuid> = sqlx::query_scalar(
        "SELECT credential_id FROM public.credential_admin_commands WHERE command_id = $1",
    )
    .bind(command_id)
    .one(maintenance.postgres_pool(), "查询置空后的 credential_id")
    .await;
    assert_eq!(after_credential_id, None);

    // 置空后的子行依然禁止直接 UPDATE/DELETE。
    assert_eq!(
        sqlstate(
            &maintenance,
            &format!("UPDATE public.credential_admin_commands SET command_kind = 'import' WHERE command_id = '{command_id}'")
        )
        .await
        .as_deref(),
        Some("55000")
    );
}

#[tokio::test]
async fn postgres_000155_append_only_and_frozen_tables_reject_owner_truncate() {
    let (_database, maintenance) = support::TestDatabase::owner().await;

    let protected_tables = [
        "auction_settlements",
        "audit_records",
        "bid_proxy_authorization_transitions",
        "bids",
        "compensation_ledger",
        "compensation_pool_reversals",
        "delivery_dispositions",
        "delivery_external_quarantines",
        "delivery_send_attempts",
        "delivery_sent_bindings",
        "delivery_sent_confirmations",
        "delivery_take_attempts",
        "lot_settlements",
        "operations_alert_acknowledgements",
        "realtime_events",
        "settlement_equipment_losses",
        "settlement_legacy_bot_seller_claims",
        "settlement_legacy_self_reconciliations",
        "settlement_pools",
        "settlement_recovery_return_consumptions",
        "user_blacklist_history",
    ];
    for table in protected_tables {
        let statement = format!("TRUNCATE public.{table} CASCADE");
        assert_eq!(
            sqlstate(&maintenance, &statement).await.as_deref(),
            Some("55000"),
            "{statement} 即使以 owner 执行也必须被 BEFORE TRUNCATE 触发器拒绝"
        );
    }
}

// 运行账号写权限清单与目录的漂移校验：`ci/checks/runtime-privileges.manifest` 是静态门禁
// `runtime-grants` 的依据，只含表名与写权限；再生成办法见 `docs/development.md`。

const MANIFEST: &str = include_str!("../../../../ci/checks/runtime-privileges.manifest");

type PrivilegeRow = (String, bool, Vec<String>, bool, Vec<String>, bool);

/// 把一张表的权限渲染为清单格式：INSERT、UPDATE（表级写名称、仅列级写 `名称(列|列)`）、
/// DELETE，全无写 `-`。
fn render_row(row: &PrivilegeRow) -> String {
    let (table, insert, insert_columns, update, update_columns, delete) = row;
    let mut privileges = Vec::new();
    if *insert {
        privileges.push("INSERT".to_owned());
    } else if !insert_columns.is_empty() {
        privileges.push(format!("INSERT({})", insert_columns.join("|")));
    }
    if *update {
        privileges.push("UPDATE".to_owned());
    } else if !update_columns.is_empty() {
        privileges.push(format!("UPDATE({})", update_columns.join("|")));
    }
    if *delete {
        privileges.push("DELETE".to_owned());
    }
    let privileges = if privileges.is_empty() { "-".to_owned() } else { privileges.join(",") };
    format!("{table} {privileges}")
}

fn manifest_lines() -> Vec<&'static str> {
    MANIFEST.lines().filter(|line| !line.is_empty() && !line.starts_with('#')).collect()
}

/// 清单必须与迁移后目录里运行账号的写权限逐表一致，保护「静态门禁依据真实权限」。
#[tokio::test]
async fn postgres_runtime_privilege_manifest_matches_catalog() {
    let (_database, store) = support::TestDatabase::runtime().await;
    let rows: Vec<PrivilegeRow> = sqlx::query_as(
        "SELECT c.relname::text,
                has_table_privilege('auction_runtime', c.oid, 'INSERT'),
                ARRAY(SELECT a.attname::text FROM pg_attribute a
                      WHERE a.attrelid = c.oid AND a.attnum > 0 AND NOT a.attisdropped
                        AND has_column_privilege('auction_runtime', c.oid, a.attnum, 'INSERT')
                      ORDER BY a.attname),
                has_table_privilege('auction_runtime', c.oid, 'UPDATE'),
                ARRAY(SELECT a.attname::text FROM pg_attribute a
                      WHERE a.attrelid = c.oid AND a.attnum > 0 AND NOT a.attisdropped
                        AND has_column_privilege('auction_runtime', c.oid, a.attnum, 'UPDATE')
                      ORDER BY a.attname),
                has_table_privilege('auction_runtime', c.oid, 'DELETE')
         FROM pg_class c
         JOIN pg_namespace n ON n.oid = c.relnamespace
         WHERE n.nspname = 'public' AND c.relkind IN ('r', 'p')
         ORDER BY c.relname",
    )
    .all(store.postgres_pool(), "读取运行账号写权限目录")
    .await;
    let actual: Vec<String> = rows.iter().map(render_row).collect();
    let expected = manifest_lines();
    assert!(
        actual.iter().map(String::as_str).eq(expected.iter().copied()),
        "运行账号权限清单与数据库目录不一致；请把下面的内容整体替换到清单的非注释行：\n{}",
        actual.join("\n")
    );
}

/// 行锁只需任一列的 UPDATE 权限：列级授权的表可加锁，只追加表报 42501。
/// 这是 `runtime-grants` 门禁「表级或任一列级 UPDATE」判据的实机依据。
#[tokio::test]
async fn postgres_row_lock_needs_only_column_level_update() {
    let (_database, store) = support::TestDatabase::runtime().await;
    let column_only = manifest_lines()
        .into_iter()
        .find(|line| line.contains("UPDATE("))
        .and_then(|line| line.split(' ').next())
        .expect("清单里应有只含列级 UPDATE 的表");
    let locked = sqlstate(&store, &format!("SELECT 1 FROM {column_only} FOR UPDATE")).await;
    assert_eq!(locked, None, "列级 UPDATE 的表 {column_only} 应允许行锁");
    let append_only = sqlstate(&store, "SELECT 1 FROM audit_records FOR UPDATE").await;
    assert_eq!(append_only.as_deref(), Some(INSUFFICIENT_PRIVILEGE));
}
