//! `[ST-P1-1]` 资产冲突门对寄售 `consignment_disposition`（`schema_version=2`）与寄售 `settlement`
//! 载荷的闭集识别与阻断回归，以及 `[ST-P1-8]` `TRUSTED_OBLIGATION_EQUALITY` 剥离 000135 新增列的验证。

use auction_storage::{asset_conflict_gate_passes, trusted_obligation_equality_sql};
use serde_json::json;
use sqlx::{AssertSqlSafe, PgConnection, PgPool, Row};
use uuid::Uuid;

use super::super::contracts::fixture::{CONTRACT, OBLIGATION_1, seed_main_custody};
use super::super::deposit::support::{
    ACCEPTED, DECIDE, DECISION, DELIVERY, SESSION, WORK, succeeds,
};
use super::super::ledger136::fixture::{
    PAY_DELIVERY, PAY_ROUND, original_dispatch_sql, seed_purchased,
};
use crate::support::TestDatabase;

fn uuid(text: &str) -> Uuid {
    text.parse().expect("夹具 UUID")
}

async fn set_time_zone(conn: &mut PgConnection, zone: &str) {
    sqlx::query(AssertSqlSafe(format!("SET TimeZone = '{zone}'")))
        .execute(&mut *conn)
        .await
        .expect("切换时区");
}

fn disposition_payload(
    operation: &str,
    external_mid: &str,
    decision_id: &str,
    work_id: &str,
    with_retry: bool,
) -> serde_json::Value {
    let mut payload = json!({
        "schema_version": 2,
        "operation": operation,
        "world": "main",
        "external_mail_id": external_mid,
        "mail_key": {
            "bot_uid": "12345",
            "world_id": "main",
            "external_mid": external_mid
        },
        "decision_id": decision_id,
        "work_id": work_id,
        "template": format!("consignment_{operation}"),
        "result_code": null,
        "body": "",
        "user_key_user_id": null,
        "credits": 0,
        "cod": 0,
        "attachment_ids": [],
        "expected_manifest": {
            "attachments": [
                { "canonical_eid": "888001" }
            ]
        },
        "expected_return": if operation == "return" {
            json!({ "items": [{ "canonical_eid": "888002" }] })
        } else {
            serde_json::Value::Null
        }
    });
    if with_retry {
        payload["retry_at"] = json!("2026-01-01T04:00:00Z");
    }
    payload
}

async fn update_take_disposition_payload(pool: &PgPool) {
    let payload = disposition_payload("take", "555", DECISION, WORK, false);
    sqlx::query(
        "UPDATE public.deliveries
         SET status = 'prepared', payload = $2::jsonb
         WHERE id = $1::uuid",
    )
    .bind(DELIVERY)
    .bind(payload.to_string())
    .execute(pool)
    .await
    .expect("写入寄售处置投递载荷");
}

async fn insert_return_disposition(pool: &PgPool) {
    let obs = "85000000-0000-4000-8000-000000000556";
    let init_dec = "86000000-0000-4000-8000-000000000556";
    let dec = "87000000-0000-4000-8000-000000000556";
    let dec_cmd = "84000000-0000-5000-8000-000000000556";
    let deliv = "89000000-0000-4000-8000-000000000556";
    let deliv_cmd = "89100000-0000-4000-8000-000000000556";
    let work = "88000000-0000-4000-8000-000000000556";
    let payload = disposition_payload("return", "556", dec, work, true);
    let _ = DECIDE;
    let sql = format!(
        "INSERT INTO public.consignment_commands
            (command_id, schema_version, actor_kind, actor_ref, operation, request_target,
             request_digest, target_kind, target_bot_uid, target_world_id, target_external_mid,
             listing_id, result_status, result_code, result_body, created_at)
         VALUES ('{dec_cmd}', 2, 'worker', 'fake-worker', 'decide_envelope', '12345|main|556',
                 decode(repeat('71', 32), 'hex'), 'mail_key', '12345', 'main', '556', NULL,
                 200, 'ok', '{{\"schema_version\":2,\"operation\":\"decide_envelope\",
                    \"disposition\":\"return_decided\",\"command_id\":\"{dec_cmd}\",
                    \"decision_id\":\"{dec}\",\"return_work_id\":\"{work}\",
                    \"return_delivery_id\":\"{deliv}\"}}', '{ACCEPTED}');
         INSERT INTO public.mail_originals
            (bot_uid, world_id, external_mid, first_session_id, received_minute_raw,
             received_timezone, first_seen_at, season_window_id)
         VALUES ('12345', 'main', '556', '{SESSION}', '2026-01-01T03:00', 'UTC',
                 '{ACCEPTED}', NULL);
         INSERT INTO public.mail_envelope_observations
            (id, bot_uid, world_id, external_mid, remote_observation_id, session_id,
             mailbox_key, quarantine_id, quarantine_version, observed_at, parser_version,
             evidence_ref, subject_digest, body_digest, manifest_digest, sender, recipient,
             returnable, takeable, credits, cod, raw_count, manifest, derived_facts,
             season_window_id)
         VALUES ('{obs}', '12345', 'main', '556', 'obs-2', '{SESSION}',
                 'fake-mailbox', NULL, NULL, '{ACCEPTED}', 'parser-v1', NULL,
                 decode(repeat('66', 32), 'hex'), decode(repeat('67', 32), 'hex'),
                 decode(repeat('68', 32), 'hex'), 'FakeSellerOne', 'FakeBot',
                 true, true, 0, 0, 1,
                 '[{{\"ordinal\":1,\"kind\":\"equipment\",\"name\":\"Fake Gear\",
                    \"raw_eid\":\"888002\",\"canonical_eid\":\"888002\",
                    \"protected_ref\":\"83000000-0000-0000-0000-000000000001\"}}]'::jsonb,
                 '{{\"subject_is_consign\":true,\"sender_identity\":\"verified\",
                   \"list_detail_consistent\":true,\"duplicate_raw_eid\":false,
                   \"canonical_alias_ambiguous\":false,\"unknown_attachment\":false,
                   \"system_rts\":false,\"legacy_auction_owner\":null,
                   \"received_minute_raw\":\"2026-01-01T03:00\",
                   \"asset_count\":1,
                   \"items\":[{{\"ordinal\":1,\"world\":\"main\",\"tradeable\":true,
                               \"history_ok\":true}}]}}'::jsonb,
                 NULL);
         INSERT INTO public.mail_initial_decisions
            (bot_uid, world_id, external_mid, id, observation_id, command_id, kind,
             quarantine_id, decided_at)
         VALUES ('12345', 'main', '556', '{init_dec}', '{obs}', '{dec_cmd}', 'return_decided',
                 NULL, '{ACCEPTED}');
         INSERT INTO public.mail_final_dispositions
            (bot_uid, world_id, external_mid, id, kind, source_observation_id, command_id,
             decided_at)
         VALUES ('12345', 'main', '556', '{dec}', 'return_decided', '{obs}', '{dec_cmd}',
                 '{ACCEPTED}');
         INSERT INTO public.deliveries
            (id, command_id, request_digest, origin_kind, origin_id, recipient, payload,
             status, fencing_version, attempt_count, created_at, updated_at)
         VALUES ('{deliv}', '{deliv_cmd}', decode(repeat('6a', 32), 'hex'),
                 'consignment_disposition', 'consignment:{dec}:{work}', 'FakeBot',
                 '{payload}'::jsonb, 'prepared', 0, 0, '{ACCEPTED}', '{ACCEPTED}');
         INSERT INTO public.mail_disposition_work
            (id, bot_uid, world_id, external_mid, decision_id, notice_id, action,
             delivery_id, expected_observation_id, manifest_digest, created_at)
         VALUES ('{work}', '12345', 'main', '556', '{dec}', NULL, 'return',
                 '{deliv}', '{obs}', decode(repeat('68', 32), 'hex'), '{ACCEPTED}');",
        payload = payload
    );
    succeeds(pool, &sql).await;
}

#[tokio::test]
async fn postgres_consignment_funding_asset_conflict_gate_handles_consignment_payloads() {
    // 1) consignment_disposition (schema_version=2) take / return 与 retry_at：
    //    无关装备放行，冲突装备阻断，非法载荷或缺失工单失败关闭。
    let database = TestDatabase::create().await.expect("克隆模板库");
    let owner = database.maintenance_store().await.expect("维护账号");
    let runtime = database.store().await.expect("运行账号");
    let pool = owner.postgres_pool();
    seed_main_custody(pool).await;

    update_take_disposition_payload(pool).await;
    assert!(
        asset_conflict_gate_passes(&runtime, "424242").await.expect("门禁查询"),
        "take(v2) 无关装备不得锁死拍卖门"
    );
    assert!(
        !asset_conflict_gate_passes(&runtime, "888001").await.expect("门禁查询"),
        "take(v2) 命中附件 EID 时必须阻断"
    );

    insert_return_disposition(pool).await;
    assert!(
        asset_conflict_gate_passes(&runtime, "424242").await.expect("门禁查询"),
        "return(v2)+retry_at 无关装备不得锁死拍卖门"
    );
    assert!(
        !asset_conflict_gate_passes(&runtime, "888002").await.expect("门禁查询"),
        "return(v2) 命中 expected_return EID 时必须阻断"
    );

    // 篡改顶层未白名单字段必须失败关闭。
    sqlx::query(
        "UPDATE public.deliveries
         SET payload = payload || '{\"unexpected\":1}'::jsonb
         WHERE id = $1::uuid",
    )
    .bind(DELIVERY)
    .execute(pool)
    .await
    .expect("注入未知键");
    assert!(
        !asset_conflict_gate_passes(&runtime, "424242").await.expect("门禁查询"),
        "未知键必须失败关闭"
    );

    // 2) 寄售 origin_kind = 'settlement'（无 schema_version，含与不含 frozen）：
    //    无关装备放行，命中 canonical_eid 时阻断，篡改 schema_version=2 失败关闭。
    let sale_db = TestDatabase::create().await.expect("克隆模板库");
    let sale_owner = sale_db.maintenance_store().await.expect("维护账号");
    let sale_runtime = sale_db.store().await.expect("运行账号");
    let sale_pool = sale_owner.postgres_pool();
    seed_purchased(sale_pool).await;
    // 把 seed_main_custody 遗留的取件夹具投递补齐为合法 v2 载荷，使库内仅剩待测寄售 settlement 载荷主导测试结果。
    update_take_disposition_payload(sale_pool).await;
    succeeds(sale_pool, &original_dispatch_sql()).await;

    let (canonical_eid, world): (String, String) = sqlx::query_as(
        "SELECT cc.canonical_eid, cof.dispatch_world
         FROM public.settlement_obligations co
         JOIN public.consignment_contracts cc ON cc.contract_id = co.contract_id
         JOIN public.settlement_obligation_fulfillments cof ON cof.obligation_id = co.id
         WHERE co.id = $1::uuid",
    )
    .bind(OBLIGATION_1)
    .fetch_one(sale_pool)
    .await
    .expect("读取合同与履约世界");

    let base_payload = json!({
        "operation": "send",
        "world": world,
        "template": "consignment_equipment_cod",
        "subject": "fake subject",
        "credits": 0,
        "cod": 101,
        "equipment_ids": [canonical_eid],
        "round_ref": PAY_ROUND,
        "identity_digest": "d1".repeat(32),
    });
    sqlx::query("UPDATE public.deliveries SET payload = $2::jsonb WHERE id = $1::uuid")
        .bind(PAY_DELIVERY)
        .bind(base_payload.to_string())
        .execute(sale_pool)
        .await
        .expect("写入寄售 settlement 载荷");
    assert!(
        asset_conflict_gate_passes(&sale_runtime, "424242").await.expect("门禁查询"),
        "寄售 settlement（无 frozen）无关装备不得阻断拍卖"
    );

    let mut with_frozen = base_payload.clone();
    with_frozen["frozen"] = json!({
        "rights_holder_identity": "FakeSellerTwo",
        "bot_uid": "12345",
        "body_digest": "d1".repeat(32),
        "d0": "2026-01-01T00:00:00Z"
    });
    sqlx::query("UPDATE public.deliveries SET payload = $2::jsonb WHERE id = $1::uuid")
        .bind(PAY_DELIVERY)
        .bind(with_frozen.to_string())
        .execute(sale_pool)
        .await
        .expect("写入带 frozen 寄售载荷");
    assert!(
        asset_conflict_gate_passes(&sale_runtime, "424242").await.expect("门禁查询"),
        "寄售 settlement（带 frozen）无关装备不得阻断拍卖"
    );
    assert!(
        !asset_conflict_gate_passes(&sale_runtime, &canonical_eid).await.expect("门禁查询"),
        "寄售 settlement 命中标 EID 时必须阻断"
    );

    let mut tampered = with_frozen;
    tampered["schema_version"] = json!(2);
    sqlx::query("UPDATE public.deliveries SET payload = $2::jsonb WHERE id = $1::uuid")
        .bind(PAY_DELIVERY)
        .bind(tampered.to_string())
        .execute(sale_pool)
        .await
        .expect("篡改寄售 settlement schema_version");
    assert!(
        !asset_conflict_gate_passes(&sale_runtime, "424242").await.expect("门禁查询"),
        "非法寄售 settlement 载荷必须失败关闭"
    );
    let _ = CONTRACT;
}

#[tokio::test]
async fn postgres_legacy_self_proof_strips_000135_columns_and_rejects_tampering() {
    let database = TestDatabase::create().await.expect("克隆模板库");
    let owner = database.maintenance_store().await.expect("维护账号");
    let pool = owner.postgres_pool();
    seed_purchased(pool).await;

    let mut conn = pool.acquire().await.expect("获取连接");
    set_time_zone(&mut conn, "UTC").await;
    // 真实 public.settlement_obligations 行带 contract_id / contract_kind / custody_equipment_id（000135 新增列），
    // 而 000135 之前的历史快照缺少这三个键；等值比对剥离两侧后在任意时区均应严格匹配。
    sqlx::query(
        "CREATE TEMP TABLE snapshot_r (
             obligation_id uuid NOT NULL,
             original_snapshot jsonb NOT NULL
         )",
    )
    .execute(&mut *conn)
    .await
    .expect("创建临时快照表");
    sqlx::query(
        "INSERT INTO snapshot_r (obligation_id, original_snapshot)
         SELECT o.id,
                jsonb_build_object(
                    'obligation',
                    to_jsonb(o) - 'contract_id' - 'contract_kind' - 'custody_equipment_id'
                )
         FROM public.settlement_obligations o
         WHERE o.id = $1",
    )
    .bind(uuid(OBLIGATION_1))
    .execute(&mut *conn)
    .await
    .expect("写入缺少 000135 三列的历史义务快照");

    let sql = format!(
        "SELECT ({equality}) IS TRUE AS trusted
         FROM public.settlement_obligations o
         JOIN snapshot_r r ON r.obligation_id = o.id",
        equality = trusted_obligation_equality_sql()
    );
    for zone in ["UTC", "Asia/Tokyo", "America/Los_Angeles"] {
        set_time_zone(&mut conn, zone).await;
        let trusted: bool = sqlx::query(AssertSqlSafe(sql.clone()))
            .fetch_one(&mut *conn)
            .await
            .expect("求值义务快照等值")
            .get(0);
        assert!(trusted, "时区 {zone} 下剥离 000135 三列后必须匹配");
    }

    // 反例：篡改快照金额或义务类型必须立刻判假。
    sqlx::query(
        "UPDATE snapshot_r
         SET original_snapshot = jsonb_set(original_snapshot, '{obligation,amount}', '999999'::jsonb)",
    )
    .execute(&mut *conn)
    .await
    .expect("篡改金额");
    let tampered_amount: bool =
        sqlx::query(AssertSqlSafe(sql)).fetch_one(&mut *conn).await.expect("求值篡改快照").get(0);
    assert!(!tampered_amount, "篡改金额必须被等值证明拒绝");
}
