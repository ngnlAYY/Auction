//! 现状用例：按线上真实退件形状核对接管门（RT1 修好冻结主题之后仍然成立的限制）。
//!
//! 线上事实（docs/guide/mail-flows.md“收件轮询”“结算退件”）：系统退件沿用原邮件的 MID；main 装备
//! COD 的退件 COD 为 0。现有夹具让 RTS 的 MID 与 Sent MID 不同、原件腿 RTS 的 COD 等于成交价，
//! 两条都不是线上形状。本文件锁定的是**未解决的限制**而不是期望行为：真实形状在接管阶段就被隔离，
//! 不建 intake、不建 Take 工作。RT2 放开接管门时把这里的断言翻转为正例；不得为让它们通过而改
//! 接管逻辑。
//!
//! 对照组里“带 COD 的合成形状被接管”的 Take 工作不会真的付款：网关写前预检对原信 COD 不为 0 的
//! Take 一律拒绝（集成层用例 `rt1_take_with_cod_is_refused_before_post`）。

use std::sync::Arc;

use auction_application::consignment::{ConsignmentError, DepositBusinessRejection};
use sqlx::PgPool;

use super::super::deposit::support::succeeds;
use super::super::ledger136::fixture::PAY_MID;
use super::fixture::{Rts, original_facts, seed_original_rts, service};
use crate::support::TestDatabase;
use crate::support::query_ext::FetchExt;

async fn intake_and_work(pool: &PgPool) -> (i64, i64) {
    let intake: i64 = sqlx::query_scalar("SELECT count(*) FROM public.consignment_return_intakes")
        .one(pool, "读取 intake 数")
        .await;
    // 只数接管终局名下的工作：夹具里寄件原信自己的 Take 工作不算。
    let work: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM public.mail_disposition_work AS w
         JOIN public.mail_final_dispositions AS f ON f.id = w.decision_id
         WHERE f.kind = 'acquire_return'",
    )
    .one(pool, "读取工作数")
    .await;
    (intake, work)
}

fn rejection(error: &ConsignmentError) -> Option<DepositBusinessRejection> {
    match error {
        ConsignmentError::Deposit(rejection) => Some(*rejection),
        _ => None,
    }
}

/// 门一：RTS 的 MID 等于原发送的 Sent MID（线上形状）时，其余事实全部一致也只隔离。
#[tokio::test]
async fn postgres_rt1_same_mid_rts_is_quarantined_before_any_take_work() {
    let (database, owner) = TestDatabase::owner().await;
    let store = Arc::new(database.store().await.expect("运行账号"));
    let pool = owner.postgres_pool();
    // 600 + 8401 = 9001 = PAY_MID；COD 取夹具的“与冻结身份一致”值，排除门二的干扰。
    let rts = Rts { n: 8401 };
    assert_eq!(rts.mid(), PAY_MID, "RTS 与原发送同 MID");
    seed_original_rts(pool, rts).await;

    let error = service(&store).acquire(original_facts(rts)).await.expect_err("同 MID 不接管");
    assert_eq!(rejection(&error), Some(DepositBusinessRejection::EvidenceUnproven));
    assert_eq!(intake_and_work(pool).await, (0, 0), "零 intake、零 Take 工作");
}

/// 门二：main 原件腿原发送 COD 为成交价，真实退件 COD 为 0，清单比对不符只隔离；
/// 对照组（COD 等于成交价的合成形状）才被接管。
#[tokio::test]
async fn postgres_rt1_zero_cod_main_original_rts_is_quarantined_and_only_cod_bearing_shape_acquires()
 {
    let (database, owner) = TestDatabase::owner().await;
    let store = Arc::new(database.store().await.expect("运行账号"));
    let pool = owner.postgres_pool();
    seed_original_rts(pool, Rts { n: 1 }).await;
    let service = service(&store);

    succeeds(pool, &Rts { n: 2 }.sql(0, 0)).await;
    let error =
        service.acquire(original_facts(Rts { n: 2 })).await.expect_err("COD 0 的退件不接管");
    assert_eq!(rejection(&error), Some(DepositBusinessRejection::EvidenceUnproven));
    assert_eq!(intake_and_work(pool).await, (0, 0), "零 intake、零 Take 工作");

    // 对照：带 COD（等于成交价）的合成形状被接管并建 Take 工作；它在网关写前预检被拒，零 POST。
    service.acquire(original_facts(Rts { n: 1 })).await.expect("带 COD 的形状被接管");
    assert_eq!(intake_and_work(pool).await, (1, 1));
    let cod: i64 = sqlx::query_scalar(
        "SELECT (d.payload -> 'expected_manifest' ->> 'cod')::bigint
         FROM public.mail_disposition_work AS w
         JOIN public.deliveries AS d ON d.id = w.delivery_id
         JOIN public.mail_final_dispositions AS f ON f.id = w.decision_id
         WHERE f.kind = 'acquire_return'",
    )
    .one(pool, "读取冻结 COD")
    .await;
    assert!(cod > 0, "Take 工作冻结了非零 COD");
}
