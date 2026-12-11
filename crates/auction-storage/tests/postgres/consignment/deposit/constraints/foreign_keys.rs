//! 000134 新表的单列与复合外键最小违反行；世界外键由同表 CHECK 先拦截。

use super::support::{Case, cases, updates};
use crate::support::fixtures::assert_constraint;
use crate::support::query_ext::FetchExt;

pub fn cases() -> Vec<Case> {
    cases![
        updates(
            "23503",
            "consignment_custody_assets",
            "equipment_id='85000000-0000-0000-0000-000000000001'",
            &[
                (
                    "c4_asset_auction_equipment_fk",
                    "auction_equipment_id='deadbeef-0000-4000-8000-000000000001'",
                ),
                (
                    "c4_asset_observation_fk",
                    "first_observation_id='deadbeef-0000-4000-8000-000000000002'",
                ),
            ],
        ),
        updates(
            "23503",
            "mail_disposition_attempts",
            "id='9a000000-0000-4000-8000-000000000001'",
            &[
                (
                    "c4_attempt_credential_fk",
                    "credential_id='deadbeef-0000-4000-8000-000000000003'",
                ),
                ("c4_attempt_session_fk", "session_id='deadbeef-0000-4000-8000-000000000005'"),
            ],
        ),
        updates(
            "23503",
            "consignment_equipment_claims",
            "world_id='main' AND canonical_eid='42'",
            &[(
                "c4_claim_reservation_fk",
                "reservation_id='deadbeef-0000-4000-8000-000000000007', position_id=NULL",
            )],
        ),
        updates(
            "23503",
            "mail_observation_conflicts",
            "observation_id='84000000-0000-0000-0000-000000000001'",
            &[(
                "c4_conflict_observation_fk",
                "observation_id='deadbeef-0000-4000-8000-000000000008'",
            )],
        ),
        updates(
            "23503",
            "consignment_custody_controls",
            "id='a0000000-0000-4000-8000-000000000001'",
            &[
                ("c4_control_command_fk", "command_id='deadbeef-0000-4000-8000-000000000009'"),
                ("c4_control_position_fk", "position_id='deadbeef-0000-4000-8000-00000000000a'"),
                (
                    "c4_control_predecessor_fk",
                    "predecessor_id='deadbeef-0000-4000-8000-00000000000b' WHERE id='a2000000-0000-4000-8000-000000000001'",
                ),
            ],
        ),
        updates(
            "23503",
            "consignment_custody_events",
            "position_id='89000000-0000-0000-0000-000000000001' AND version=2",
            &[
                (
                    "c4_custody_event_command_fk",
                    "command_id='deadbeef-0000-4000-8000-00000000000c'",
                ),
                (
                    "c4_custody_event_listing_fk",
                    "listing_id='deadbeef-0000-4000-8000-00000000000d'",
                ),
                (
                    "c4_custody_event_position_fk",
                    "position_id='deadbeef-0000-4000-8000-00000000000e'",
                ),
            ],
        ),
        updates(
            "23503",
            "mail_final_dispositions",
            "id='87000000-0000-0000-0000-000000000001'",
            &[("c4_final_command_fk", "command_id='deadbeef-0000-4000-8000-00000000000f'")],
        ),
        updates(
            "23503",
            "consignment_disposition_generations",
            "position_id='89000000-0000-0000-0000-000000000001' AND generation=1",
            &[
                (
                    "c4_generation_command_fk",
                    "created_command_id='deadbeef-0000-4000-8000-000000000010'",
                ),
                ("c4_generation_position_fk", "position_id='deadbeef-0000-4000-8000-000000000011'"),
            ],
        ),
        updates(
            "23503",
            "settlement_recovery_return_handoffs",
            "id='b9000000-0000-4000-8000-000000000001'",
            &[
                ("c4_handoff_mail_fk", "return_mail_id='deadbeef-0000-4000-8000-000000000012'"),
                (
                    "c4_handoff_obligation_fk",
                    "obligation_id='deadbeef-0000-4000-8000-000000000013'",
                ),
                ("c4_handoff_recovery_fk", "recovery_id='deadbeef-0000-4000-8000-000000000014'"),
            ],
        ),
        updates(
            "23503",
            "mail_initial_decisions",
            "id='86000000-0000-0000-0000-000000000001'",
            &[("c4_initial_command_fk", "command_id='deadbeef-0000-4000-8000-000000000015'")],
        ),
        updates(
            "23503",
            "consignment_deposit_items",
            "id='88000000-0000-0000-0000-000000000001'",
            &[("c4_item_credential_fk", "credential_ref='deadbeef-0000-4000-8000-000000000017'")],
        ),
        updates(
            "23503",
            "mail_original_links",
            "inbound_id='8e000000-0000-0000-0000-000000000001'",
            &[("c4_link_inbound_fk", "inbound_id='deadbeef-0000-4000-8000-000000000019'")],
        ),
        updates(
            "23503",
            "consignment_season_notices",
            "id='a4000000-0000-4000-8000-000000000001'",
            &[
                ("c4_notice_command_fk", "command_id='deadbeef-0000-4000-8000-00000000001a'"),
                ("c4_notice_season_fk", "season_window_id='deadbeef-0000-4000-8000-00000000001b'"),
            ],
        ),
        updates(
            "23503",
            "mail_disposition_proofs",
            "id='9b000000-0000-4000-8000-000000000001'",
            &[
                ("c4_proof_decision_fk", "decision_id='deadbeef-0000-4000-8000-00000000001c'"),
                (
                    "c4_proof_observation_fk",
                    "observation_id='deadbeef-0000-4000-8000-00000000001d'",
                ),
                ("c4_proof_work_fk", "work_id='deadbeef-0000-4000-8000-00000000001e'"),
            ],
        ),
        updates(
            "23503",
            "mail_quarantine_rechecks",
            "id='93000000-0000-0000-0000-000000000001'",
            &[
                ("c4_recheck_command_fk", "command_id='deadbeef-0000-4000-8000-00000000001f'"),
                (
                    "c4_recheck_quarantine_fk",
                    "quarantine_id='deadbeef-0000-4000-8000-000000000020'",
                ),
            ],
        ),
        updates(
            "23503",
            "mail_quarantine_releases",
            "id='9f000000-0000-4000-8000-000000000001'",
            &[("c4_release_command_fk", "command_id='deadbeef-0000-4000-8000-000000000021'")],
        ),
        updates(
            "23503",
            "consignment_deposit_reservations",
            "id='82000000-0000-0000-0000-000000000001'",
            &[("c4_res_last_command_fk", "last_command_id='deadbeef-0000-4000-8000-000000000022'")],
        ),
        updates(
            "23503",
            "consignment_reservation_secrets",
            "reservation_id='82000000-0000-0000-0000-000000000001'",
            &[(
                "c4_res_secret_reservation_fk",
                "reservation_id='deadbeef-0000-4000-8000-000000000024'",
            )],
        ),
        updates(
            "23503",
            "mail_evidence_sessions",
            "id='81000000-0000-0000-0000-000000000001'",
            &[("c4_session_credential_fk", "credential_id='deadbeef-0000-4000-8000-000000000025'")],
        ),
        updates(
            "23503",
            "mail_disposition_write_starts",
            "work_id='8c000000-0000-0000-0000-000000000001'",
            &[
                ("c4_start_command_fk", "command_id='deadbeef-0000-4000-8000-000000000026'"),
                ("c4_start_decision_fk", "decision_id='deadbeef-0000-4000-8000-000000000027'"),
            ],
        ),
        updates(
            "23503",
            "mail_disposition_work",
            "id='8c000000-0000-0000-0000-000000000001'",
            &[
                ("c4_work_delivery_fk", "delivery_id='deadbeef-0000-4000-8000-00000000002a'"),
                (
                    "c4_work_notice_fk",
                    "action='send', bot_uid=NULL, world_id=NULL, external_mid=NULL, decision_id=NULL, notice_id='deadbeef-0000-4000-8000-00000000002b', expected_observation_id=NULL, manifest_digest=NULL",
                ),
            ],
        ),
    ]
}

pub const EXCEPTIONS: &[(&str, &str)] = &[
    (
        "c4_start_delivery_fk",
        "不可达：改 start.delivery_id 同时破坏 c4_start_attempt_fk（含 delivery_id），而 attempt 的 delivery 又由 c4_attempt_delivery_fk 绑定到存在的 deliveries；无 proof 子行时仍是 attempt 外键先拦截",
    ),
    (
        "c4_start_work_fk",
        "不可达：改 start.work_id 同时破坏 c4_start_attempt_fk（含 work_id）；有 proof 子行时 c4_proof_start_fk 也会先拦截",
    ),
    (
        "c4_res_seller_fk",
        "恢复后的 c4_res_listing_fk 已包含 seller_user_id；不存在的卖家必先违反 listing 外键（名称在前）",
    ),
    (
        "c4_item_seller_fk",
        "恢复后的 c4_item_listing_fk 已包含 seller_user_id；不存在的卖家必先违反 listing 外键（名称在前）",
    ),
    (
        "c4_attempt_delivery_fk",
        "attempt 是 write_starts 复合外键的父行；改 delivery_id 先触发 c4_start_attempt_fk",
    ),
    (
        "c4_attempt_work_fk",
        "attempt 是 write_starts 复合外键的父行；改 work_id 先触发 c4_start_attempt_fk",
    ),
    ("c4_asset_world_fk", "world_id CHECK 只允许 main/isekai，FK 无法单独触发"),
    ("c4_claim_world_fk", "c4_claim_world_ck 先限制 world_id 闭集"),
    (
        "c4_final_world_fk",
        "不可达：非法 world 的终局必同时违反同 K 观察外键 c4_final_observation_fk（观察的 world CHECK 只允许 main/isekai），后者名称在前",
    ),
    ("c4_handoff_world_fk", "world_id 与资产复合 FK/CHECK 绑定，非法世界无法单独触发"),
    ("c4_initial_world_fk", "同表 world_id 参与首决定/观察绑定，非法世界先被 CHECK 拦截"),
    ("c4_item_world_fk", "item 的 world_id 由观察/预约/资产复合 FK 绑定，非法值先被复合 FK 拦截"),
    ("c4_link_world_fk", "link 的 world_id 由文本 CHECK 闭集限制"),
    ("c4_observation_world_fk", "observation 的 world_id 由文本 CHECK 闭集限制"),
    ("c4_original_world_fk", "original 的 world_id 由文本 CHECK 闭集限制"),
    ("c4_quarantine_world_fk", "quarantine 的 world_id 由文本 CHECK 闭集限制"),
    ("c4_readiness_world_fk", "readiness 的 world_id 由文本 CHECK 闭集限制"),
    ("c4_release_world_fk", "release 的 world_id 由文本 CHECK 闭集限制"),
    ("c4_res_world_fk", "reservation 的 world_id 由文本 CHECK 闭集限制"),
    ("c4_season_world_fk", "season 的 world_id CHECK 固定为 isekai"),
    ("c4_session_world_fk", "session 的 world_id 由文本 CHECK 闭集限制"),
];

fn rejected_command(command_id: &str) -> String {
    format!(
        "INSERT INTO public.consignment_commands
            (command_id, schema_version, actor_kind, actor_ref, operation, request_target,
             request_digest, result_status, result_code, result_body, created_at,
             target_kind, target_season_id, target_calendar_version)
         VALUES ('{command_id}', 2, 'worker', 'test-worker', 'season_notice',
                 '2026-isekai-1', decode(repeat('5c', 32), 'hex'), 409,
                 'stale_version',
                 '{{\"schema_version\":2,\"operation\":\"season_notice\",
                    \"disposition\":\"rejected\",\"command_id\":\"{command_id}\",
                    \"code\":\"stale_version\"}}',
                 transaction_timestamp(), 'season', '2026-isekai-1',
                 decode(repeat('5d', 32), 'hex'));"
    )
}

fn custody_event(command_id: &str, version: i64, proof_id: &str) -> String {
    format!(
        "INSERT INTO public.consignment_custody_events
            (position_id, version, command_id, event_kind, from_state, to_state, proof_id,
             listing_id, listing_version, occurred_at)
         VALUES ('89000000-0000-0000-0000-000000000001', {version}, '{command_id}',
                 'reconcile', 'in_custody', 'reconcile', '{proof_id}',
                 '20000000-0000-0000-0000-000000000001', 4, transaction_timestamp());"
    )
}

#[tokio::test]
async fn postgres_command_foreign_keys_are_checked_at_commit() {
    use sqlx::PgPool;

    use super::support::seed_graph;
    use crate::support::TestDatabase;

    let (_database, owner) = TestDatabase::owner().await;
    let pool: PgPool = owner.postgres_pool().clone();
    seed_graph(&pool).await;

    let command = "deadbeef-0000-5000-8000-000000000031";
    let proof = "9b000000-0000-4000-8000-000000000001";
    super::super::support::execute(
        &pool,
        &format!("{} {}", custody_event(command, 3, proof), rejected_command(command)),
    )
    .await
    .expect("子事实先写、命令行后写应提交成功");

    let missing = "deadbeef-0000-5000-8000-000000000033";
    let missing_proof = "9b000000-0000-4000-8000-000000000001";
    let error = super::super::support::execute(&pool, &custody_event(missing, 4, missing_proof))
        .await
        .expect_err("缺少命令行必须在提交时失败");
    assert_constraint(&error, "23503", "c4_custody_event_command_fk");
    let remaining: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM public.consignment_custody_events WHERE command_id=$1",
    )
    .bind(uuid::Uuid::parse_str(missing).expect("命令 UUID"))
    .one(&pool, "读取回滚后的通知")
    .await;
    assert_eq!(remaining, 0, "失败提交不能留下子事实");
}
