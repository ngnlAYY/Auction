//! 合同与义务的读取：把持久行还原为领域合同与义务图，供图写入的重放比对。
//!
//! 本模块只做普通 SELECT，不加锁；锁由调用方事务负责。

use auction_domain::consignment::{
    ConsignmentContract, ConsignmentContractCore, ConsignmentContractKind, ConsignmentObligation,
    ConsignmentObligationGraph, FeeBps, ListingPrice, ListingQuote, ListingVersion,
    SaleFundingFreeze, SaleTerms, WithdrawalTerms, build_consignment_obligations,
};
use auction_domain::{
    CommandId, ConsignmentContractId, SettlementAmount, SettlementId, SettlementObligationKind,
    SettlementObligationState, SettlementWorld, UserId,
};
use sqlx::postgres::PgRow;
use sqlx::{PgConnection, Row};
use uuid::Uuid;

use super::policy::{PolicyColumns, parse_funding_mode};

/// 加载来源失败的两类：读库或解码出错，与来源事实损坏。
#[derive(Debug)]
pub(in crate::database::consignment) enum SourceLoadError {
    Execution(sqlx::Error),
    Corrupt,
}

impl From<sqlx::Error> for SourceLoadError {
    fn from(error: sqlx::Error) -> Self {
        Self::Execution(error)
    }
}

/// 领域校验失败即来源损坏；只记录固定原因与领域错误文本（不含身份与金额）。
fn corrupt_with<E: std::fmt::Display>(reason: &'static str) -> impl FnOnce(E) -> SourceLoadError {
    move |error| {
        tracing::warn!(%error, reason, "寄售合同来源校验失败");
        SourceLoadError::Corrupt
    }
}

/// carrier、卖款与退款在 main 派发，其余在义务世界；与图写入的初始履约行同一规则。
pub(super) const fn dispatch_world_for(
    kind: SettlementObligationKind,
    world: SettlementWorld,
) -> SettlementWorld {
    match kind {
        SettlementObligationKind::WinnerPaymentCarrierCod
        | SettlementObligationKind::SellerPayout
        | SettlementObligationKind::BuyerRefund => SettlementWorld::Main,
        _ => world,
    }
}

macro_rules! obligation_select {
    () => {
        "SELECT o.id, o.world_id, o.obligation_kind, o.business_state,
        o.state_version, o.policy_version, o.recipient_user_id, o.recipient_game_identity,
        o.amount, o.carrier_credit, o.prerequisite_obligation_id, o.contract_id,
        o.contract_kind, o.custody_equipment_id
    FROM public.settlement_obligations AS o"
    };
}

fn obligation_from_row(row: &PgRow) -> Result<ConsignmentObligation, SourceLoadError> {
    let contract_id: Option<Uuid> = row.try_get("contract_id")?;
    let contract_kind: Option<String> = row.try_get("contract_kind")?;
    let custody_equipment_id: Option<Uuid> = row.try_get("custody_equipment_id")?;
    let (Some(contract_id), Some(contract_kind), Some(custody_equipment_id)) =
        (contract_id, contract_kind, custody_equipment_id)
    else {
        return Err(SourceLoadError::Corrupt);
    };
    let world: String = row.try_get("world_id")?;
    let kind: String = row.try_get("obligation_kind")?;
    let state: String = row.try_get("business_state")?;
    let recipient_identity: Option<String> = row.try_get("recipient_game_identity")?;
    let (Some(world), Some(kind), Some(state), Some(contract_kind)) = (
        SettlementWorld::from_name(&world),
        SettlementObligationKind::from_name(&kind),
        SettlementObligationState::from_name(&state),
        ConsignmentContractKind::parse(&contract_kind),
    ) else {
        return Err(SourceLoadError::Corrupt);
    };
    let state_version: i64 = row.try_get("state_version")?;
    let policy_version: i32 = row.try_get("policy_version")?;
    let amount: i64 = row.try_get("amount")?;
    let carrier_credit: i64 = row.try_get("carrier_credit")?;
    let (Ok(state_version), Ok(policy_version), Ok(amount), Ok(carrier_credit)) = (
        u64::try_from(state_version),
        u32::try_from(policy_version),
        SettlementAmount::new(amount),
        u32::try_from(carrier_credit),
    ) else {
        return Err(SourceLoadError::Corrupt);
    };
    Ok(ConsignmentObligation {
        id: SettlementId::from_uuid(row.try_get("id")?),
        contract_id: ConsignmentContractId::from_uuid(contract_id),
        contract_kind,
        world,
        kind,
        state,
        state_version,
        policy_version,
        recipient_user_id: row
            .try_get::<Option<Uuid>, _>("recipient_user_id")?
            .map(UserId::from_uuid),
        recipient_game_identity: recipient_identity.unwrap_or_default(),
        amount,
        carrier_credit,
        custody_equipment_id,
        prerequisite_id: row
            .try_get::<Option<Uuid>, _>("prerequisite_obligation_id")?
            .map(SettlementId::from_uuid),
    })
}

/// 按 ID 读取单条义务；行缺失是读库错误，名称或数值损坏是来源损坏。
pub(in crate::database::consignment) async fn load_obligation(
    conn: &mut PgConnection,
    obligation_id: Uuid,
) -> Result<ConsignmentObligation, SourceLoadError> {
    let row = sqlx::query(concat!(obligation_select!(), " WHERE o.id = $1"))
        .bind(obligation_id)
        .fetch_one(conn)
        .await?;
    obligation_from_row(&row)
}

/// 读取合同头与对应子项，还原为领域合同；合同或子项缺失返回 `Ok(None)`。
pub(super) async fn load_contract(
    conn: &mut PgConnection,
    contract_id: Uuid,
) -> Result<Option<ConsignmentContract>, SourceLoadError> {
    let Some(head) = sqlx::query(
        "SELECT kind, origin_command_id, listing_id, position_id, generation, equipment_id,
                world_id, canonical_eid, season_window_id, seller_user_id,
                frozen_seller_identity, created_at
         FROM public.consignment_contracts WHERE contract_id = $1",
    )
    .bind(contract_id)
    .fetch_optional(&mut *conn)
    .await?
    else {
        return Ok(None);
    };
    let kind: String = head.try_get("kind")?;
    let world: String = head.try_get("world_id")?;
    let generation: i64 = head.try_get("generation")?;
    let (Some(kind), Some(world), Ok(generation)) = (
        ConsignmentContractKind::parse(&kind),
        SettlementWorld::from_name(&world),
        u64::try_from(generation),
    ) else {
        return Err(SourceLoadError::Corrupt);
    };
    let core = ConsignmentContractCore {
        contract_id: ConsignmentContractId::from_uuid(contract_id),
        origin_command_id: CommandId::from_uuid(head.try_get("origin_command_id")?),
        listing_id: head.try_get("listing_id")?,
        position_id: head.try_get("position_id")?,
        generation,
        custody_equipment_id: head.try_get("equipment_id")?,
        world,
        canonical_eid: head.try_get("canonical_eid")?,
        season_window_id: head.try_get("season_window_id")?,
        seller_user_id: UserId::from_uuid(head.try_get("seller_user_id")?),
        frozen_seller_identity: head.try_get("frozen_seller_identity")?,
        created_at: head.try_get("created_at")?,
    };
    let contract = match kind {
        ConsignmentContractKind::Sale => {
            let Some(terms) = load_sale_terms(conn, contract_id).await? else {
                return Ok(None);
            };
            ConsignmentContract::Sale { core, terms }
        }
        ConsignmentContractKind::Withdrawal => {
            let Some(terms) = load_withdrawal_terms(conn, contract_id).await? else {
                return Ok(None);
            };
            ConsignmentContract::Withdrawal { core, terms }
        }
    };
    contract.validate().map_err(corrupt_with("contract_terms"))?;
    Ok(Some(contract))
}

async fn load_sale_terms(
    conn: &mut PgConnection,
    contract_id: Uuid,
) -> Result<Option<SaleTerms>, SourceLoadError> {
    let Some(row) = sqlx::query(
        "SELECT buyer_user_id, frozen_buyer_identity, listing_version, price, fee, seller_amount,
                pricing_version, fee_bps, payment_deadline_days, payment_deadline_at,
                reminder_limit, cod_return_limit, isekai_refusal_limit,
                isekai_refusal_window_days, funding_uid, funding_mode, funding_boundary_at,
                funding_boundary_source_id, funding_account_version
         FROM public.consignment_sales WHERE contract_id = $1",
    )
    .bind(contract_id)
    .fetch_optional(&mut *conn)
    .await?
    else {
        return Ok(None);
    };
    let listing_version: i64 = row.try_get("listing_version")?;
    let price: i64 = row.try_get("price")?;
    let fee_bps: i16 = row.try_get("fee_bps")?;
    let pricing_version: i16 = row.try_get("pricing_version")?;
    let funding_mode: String = row.try_get("funding_mode")?;
    let (Some(listing_version), Ok(price), Ok(fee_bps), Ok(pricing_version), Some(mode)) = (
        u64::try_from(listing_version).ok().and_then(|value| ListingVersion::new(value).ok()),
        ListingPrice::new(price),
        FeeBps::new(i64::from(fee_bps)),
        u16::try_from(pricing_version),
        parse_funding_mode(&funding_mode),
    ) else {
        return Err(SourceLoadError::Corrupt);
    };
    let policy = PolicyColumns {
        payment_deadline_days: row.try_get("payment_deadline_days")?,
        reminder_limit: row.try_get("reminder_limit")?,
        cod_return_limit: row.try_get("cod_return_limit")?,
        isekai_refusal_limit: row.try_get("isekai_refusal_limit")?,
        isekai_refusal_window_days: row.try_get("isekai_refusal_window_days")?,
    }
    .into_policy()
    .ok_or(SourceLoadError::Corrupt)?;
    Ok(Some(SaleTerms {
        buyer_user_id: UserId::from_uuid(row.try_get("buyer_user_id")?),
        frozen_buyer_identity: row.try_get("frozen_buyer_identity")?,
        listing_version,
        price,
        fee_bps,
        quote: ListingQuote {
            fee: row.try_get("fee")?,
            seller_amount: row.try_get("seller_amount")?,
        },
        pricing_version,
        payment_deadline_at: row.try_get("payment_deadline_at")?,
        policy,
        funding: SaleFundingFreeze {
            uid: row.try_get("funding_uid")?,
            mode,
            boundary_at: row.try_get("funding_boundary_at")?,
            boundary_source_id: row.try_get("funding_boundary_source_id")?,
            account_version: row.try_get("funding_account_version")?,
        },
    }))
}

async fn load_withdrawal_terms(
    conn: &mut PgConnection,
    contract_id: Uuid,
) -> Result<Option<WithdrawalTerms>, SourceLoadError> {
    let Some(row) = sqlx::query(
        "SELECT intent_id, predecessor_contract_id
         FROM public.consignment_withdrawals WHERE contract_id = $1",
    )
    .bind(contract_id)
    .fetch_optional(&mut *conn)
    .await?
    else {
        return Ok(None);
    };
    Ok(Some(WithdrawalTerms {
        intent_id: row.try_get("intent_id")?,
        predecessor_contract_id: row
            .try_get::<Option<Uuid>, _>("predecessor_contract_id")?
            .map(ConsignmentContractId::from_uuid),
    }))
}

/// 合同的全部义务，按义务 ID 排序；调用方按需重排。
pub(super) async fn load_obligations(
    conn: &mut PgConnection,
    contract_id: Uuid,
) -> Result<Vec<ConsignmentObligation>, SourceLoadError> {
    let rows =
        sqlx::query(concat!(obligation_select!(), " WHERE o.contract_id = $1 ORDER BY o.id"))
            .bind(contract_id)
            .fetch_all(&mut *conn)
            .await?;
    rows.iter().map(obligation_from_row).collect()
}

/// 状态与状态版本随履约推进而变化，不属于合同冻结事实；比较前统一到参照值。
pub(super) fn with_reference_progress(
    actual: &ConsignmentObligation,
    reference: &ConsignmentObligation,
) -> ConsignmentObligation {
    ConsignmentObligation {
        state: reference.state,
        state_version: reference.state_version,
        ..actual.clone()
    }
}

/// 读取并还原已存图，按合同重建顺序排列；缺合同、缺义务或多义务都返回 `Ok(None)` 由调用方判定。
pub(super) async fn load_graph(
    conn: &mut PgConnection,
    contract_id: Uuid,
) -> Result<Option<ConsignmentObligationGraph>, SourceLoadError> {
    let Some(contract) = load_contract(conn, contract_id).await? else {
        return Ok(None);
    };
    let expected = build_consignment_obligations(&contract).map_err(corrupt_with("graph_shape"))?;
    let stored = load_obligations(conn, contract_id).await?;
    let obligations = expected
        .obligations
        .iter()
        .filter_map(|reference| {
            stored
                .iter()
                .find(|actual| actual.id == reference.id)
                .map(|actual| with_reference_progress(actual, reference))
        })
        .collect::<Vec<_>>();
    if obligations.len() != stored.len() || obligations.len() != expected.obligations.len() {
        return Ok(None);
    }
    Ok(Some(ConsignmentObligationGraph { contract, obligations }))
}
