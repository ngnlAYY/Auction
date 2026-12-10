//! 以 position 为目标的取回权利：position 离开代管后，续办与读取按实时状态失败关闭，
//! 权利版本只在终态惰性追加，暂离代管不追加、回库后原版本照常可用；补刷入口收敛存量。

use auction_application::consignment::{ClaimRightCommand, RightsStore, RightsStoreError};
use auction_application::core::RequestHash;
use auction_domain::CommandId;
use auction_domain::consignment::rights::{
    RightAction, RightLocator, SessionDigest, locator_digest, session_digest,
};
use uuid::Uuid;

use super::fixture::{Rig, SeededRight, browser, challenge_command, verify_command};

const IP: &str = "198.51.100.7";

/// 在共享夹具的 position 上登记一项 withdraw_held 权利（版本 1，active，动作 withdraw_held）。
async fn seed_position_right(rig: &Rig, n: u8) -> SeededRight {
    let right_id = Uuid::from_u128(0x7c11_0000_0000_4000_8000_0000_0000_0000 + u128::from(n));
    let locator = RightLocator::from_entropy([n; 32]);
    let command: Uuid = sqlx::query_scalar(
        "SELECT command_id FROM public.consignment_commands ORDER BY created_at, command_id LIMIT 1",
    )
    .fetch_one(&rig.pool)
    .await
    .expect("夹具应提供一条命令");
    let position: Uuid =
        sqlx::query_scalar("SELECT id FROM public.consignment_custody_positions LIMIT 1")
            .fetch_one(&rig.pool)
            .await
            .expect("夹具应提供一个 position");
    let beneficiary: Uuid =
        sqlx::query_scalar("SELECT seller_user_id FROM public.consignment_custody_positions")
            .fetch_one(&rig.pool)
            .await
            .expect("position 卖家");
    sqlx::query(
        "INSERT INTO public.consignment_rights
            (right_id, locator_digest, beneficiary_user_id, frozen_identity, world_id, kind,
             contract_id, position_id, created_command_id, created_at)
         VALUES ($1, $2, $3, $4, 'main', 'withdraw_held', NULL, $5, $6, '2026-01-03T00:00:00Z')",
    )
    .bind(right_id)
    .bind(locator_digest(&locator).as_bytes().as_slice())
    .bind(beneficiary)
    .bind(super::fixture::IDENTITY)
    .bind(position)
    .bind(command)
    .execute(&rig.pool)
    .await
    .expect("登记权利");
    sqlx::query(
        "INSERT INTO public.consignment_right_states (right_id, version, state, allowed_actions, occurred_at)
         VALUES ($1, 1, 'active', ARRAY['withdraw_held'], '2026-01-03T00:00:00Z')",
    )
    .bind(right_id)
    .execute(&rig.pool)
    .await
    .expect("登记权利状态");
    SeededRight { right_id, locator }
}

/// 直接改写 position 状态：状态机触发器只放行有事件与季窗依据的迁移，这里在同一事务里
/// 临时停用它，只为构造「position 已离开代管」的事实。
async fn leave_custody(rig: &Rig, state: &str) {
    let mut transaction = rig.pool.begin().await.expect("开启事务");
    sqlx::query(
        "ALTER TABLE public.consignment_custody_positions DISABLE TRIGGER c4_position_transition",
    )
    .execute(&mut *transaction)
    .await
    .expect("停用触发器");
    sqlx::query(
        "UPDATE public.consignment_custody_positions SET state = $1, version = version + 1",
    )
    .bind(state)
    .execute(&mut *transaction)
    .await
    .expect("改写 position 状态");
    transaction.commit().await.expect("提交");
}

async fn latest_state(rig: &Rig, right: &SeededRight) -> (i64, String) {
    sqlx::query_as(
        "SELECT version, state FROM public.consignment_right_states
         WHERE right_id = $1 ORDER BY version DESC LIMIT 1",
    )
    .bind(right.right_id)
    .fetch_one(&rig.pool)
    .await
    .expect("最新权利状态")
}

fn claim(right: &SeededRight, session: SessionDigest, version: u64) -> ClaimRightCommand {
    let command_id = Uuid::new_v4();
    ClaimRightCommand {
        command_id: CommandId::from_uuid(command_id),
        right_id: right.right_id,
        session,
        browser: browser(7),
        expected_version: version,
        action: RightAction::WithdrawHeld,
        request_hash: RequestHash::new([9; 32]),
    }
}

#[tokio::test]
async fn postgres_consignment_withdraw_held_follows_the_position_state() {
    let rig = Rig::new().await;
    let right = seed_position_right(&rig, 1).await;
    let issued =
        rig.store.challenge(challenge_command(Uuid::new_v4(), 7, IP, &right)).await.expect("发码");
    let code = rig.open_code(issued.challenge_id).await;
    let granted = rig
        .store
        .verify(verify_command(Uuid::new_v4(), 7, issued.challenge_id, code))
        .await
        .expect("核验");
    let session = session_digest(&granted.session_token);
    // 对照：仍在代管时，动作可见且续办照常受理。
    let view = rig.store.current(session, browser(7)).await.expect("读取").expect("有会话");
    assert_eq!(view.allowed_actions, vec![RightAction::WithdrawHeld]);
    let accepted = rig.store.claim(claim(&right, session, 1)).await.expect("在代管时受理");
    assert_eq!(accepted.right_version, 1);

    // 反例：position 离开代管后，读取动作为空；续办按既有码拒绝，同事务追加 expired 版本与拒绝回执。
    leave_custody(&rig, "season_ended").await;
    let view = rig.store.current(session, browser(7)).await.expect("读取").expect("有会话");
    assert!(view.allowed_actions.is_empty());
    let rejections = rig
        .count("SELECT count(*) FROM public.consignment_commands WHERE result_status >= 400")
        .await;
    assert_eq!(
        rig.store.claim(claim(&right, session, 1)).await.err(),
        Some(RightsStoreError::StaleVersion)
    );
    assert_eq!(latest_state(&rig, &right).await, (2, "expired".to_owned()));
    assert_eq!(
        rig.count("SELECT count(*) FROM public.consignment_commands WHERE result_status >= 400")
            .await,
        rejections + 1
    );
    assert_eq!(
        rig.store.claim(claim(&right, session, 2)).await.err(),
        Some(RightsStoreError::RightExpired)
    );
}

#[tokio::test]
async fn postgres_consignment_withdraw_held_reopens_when_the_position_returns_to_custody() {
    let rig = Rig::new().await;
    let right = seed_position_right(&rig, 3).await;
    let issued =
        rig.store.challenge(challenge_command(Uuid::new_v4(), 7, IP, &right)).await.expect("发码");
    let code = rig.open_code(issued.challenge_id).await;
    let granted = rig
        .store
        .verify(verify_command(Uuid::new_v4(), 7, issued.challenge_id, code))
        .await
        .expect("核验");
    let session = session_digest(&granted.session_token);

    // 反例：被订单占用（committed）还会回库，读取动作为空、续办按既有码拒绝，但不追加版本。
    leave_custody(&rig, "committed").await;
    let view = rig.store.current(session, browser(7)).await.expect("读取").expect("有会话");
    assert!(view.allowed_actions.is_empty());
    assert_eq!(view.right_version, 1);
    assert_eq!(
        rig.store.claim(claim(&right, session, 1)).await.err(),
        Some(RightsStoreError::ActionNotAllowed)
    );
    assert_eq!(latest_state(&rig, &right).await, (1, "active".to_owned()));
    assert_eq!(rig.store.refresh_position_rights(10).await.expect("补刷"), 0);

    // 正例：回库后原版本的动作重新可见，续办照常受理。
    leave_custody(&rig, "in_custody").await;
    let view = rig.store.current(session, browser(7)).await.expect("读取").expect("有会话");
    assert_eq!(view.allowed_actions, vec![RightAction::WithdrawHeld]);
    let accepted = rig.store.claim(claim(&right, session, 1)).await.expect("回库后受理");
    assert_eq!(accepted.right_version, 1);
}

#[tokio::test]
async fn postgres_consignment_refresh_position_rights_appends_terminal_versions_once() {
    let rig = Rig::new().await;
    let right = seed_position_right(&rig, 2).await;
    // 对照：仍在代管时补刷不追加。
    assert_eq!(rig.store.refresh_position_rights(10).await.expect("补刷"), 0);
    assert_eq!(latest_state(&rig, &right).await, (1, "active".to_owned()));
    leave_custody(&rig, "handed_over").await;
    assert_eq!(rig.store.refresh_position_rights(10).await.expect("补刷"), 1);
    assert_eq!(latest_state(&rig, &right).await, (2, "fulfilled".to_owned()));
    assert_eq!(rig.store.refresh_position_rights(10).await.expect("重复补刷"), 0);
}
