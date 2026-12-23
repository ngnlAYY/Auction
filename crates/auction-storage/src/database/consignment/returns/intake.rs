//! 退件接管的锁内读取：原发送来源、既有接管、终局槽与同轮同腿占用。
//!
//! 全部读取都在调用方已持有的接管事务内执行（命令 → 买家用户 → 规范实物 → K 之后），结果只喂给
//! 领域 `decide_acquire_return`；本模块不做业务取舍：定位不到来源返回空，逐项证明只做相等比较并
//! 如实填真假，读不出即为假，由领域判定隔离。

use auction_domain::consignment::OriginalMailKey;
use auction_domain::consignment::dispatch::AttemptKey;
use auction_domain::consignment::returns::{
    ExistingIntake, FrozenSendAssets, KFinalDisposition, ReturnIntakeFacts, ReturnLeg,
    ReturnedAssets, RtsOrigin, RtsSourceProof, returned_manifest_matches,
};
use auction_time::Timestamp;
use serde_json::Value;
use sha2::{Digest, Sha256};
use sqlx::{PgConnection, Row};
use uuid::Uuid;

use crate::database::consignment::commands::errors::WriteError;
use crate::database::mail::originals::identity::{MailKeyColumns, parse_world};
use crate::database::mail::originals::invariant_decoding;
use crate::database::mail::originals::observations::StoredObservation;

/// 系统退件主题在原主题前加的前缀。
///
/// 依据推断：取拍卖结算退件线上样本的字面写法，寄售没有真实退件样本。解析对前缀按 ASCII
/// 不区分大小写识别，这里按字面比对；线上写法不同时主题证明不成立、只隔离，不会误接管。
const RETURNED_SUBJECT_PREFIX: &str = "[RTS] ";

/// 如何定位被退回的那一轮。
#[derive(Debug, Clone, Copy)]
pub(crate) enum RoundLocator {
    /// 应用层从 RTS 主题证明的原义务与原轮。
    ByObligationRound { obligation_id: Uuid, round: u32 },
    /// 隔离解除：只有 RTS 正文末行的派发引用（轮 ID）。
    ByRoundId(Uuid),
}

/// 锁内读出的来源，连同该轮冻结的 Credits（现金腿的阻断金额）。
pub(super) struct OriginRead {
    pub(super) origin: RtsOrigin,
    /// RTS 清单符合退件期望（装备集合等于原发送且非空、Credits 相等、COD 为 0）时才有值；
    /// 它就是 Take 工作要冻结的清单摘要。
    pub(super) observed_manifest_digest: Option<[u8; 32]>,
}

/// 已落库的接管行。
#[derive(Debug, Clone)]
pub(super) struct IntakeRow {
    pub(super) intake_id: Uuid,
    pub(super) key: OriginalMailKey,
    pub(super) decision_id: Uuid,
    pub(super) take_work_id: Uuid,
    pub(super) take_delivery_id: Uuid,
    pub(super) facts: ReturnIntakeFacts,
}

/// 接管行的全部列；拼接成字面量 SQL，避免动态字符串。
macro_rules! intake_select {
    ($tail:literal) => {
        concat!(
            "SELECT id, bot_uid, world_id, external_mid, decision_id, contract_id, obligation_id,
                original_round, original_delivery_id, original_fence, sent_mid, leg,
                rts_observation_id, rts_returned_at, manifest_digest, session_id, take_work_id,
                take_delivery_id
             FROM public.consignment_return_intakes ",
            $tail
        )
    };
}

fn digest(bytes: &[u8], reason: &'static str) -> Result<[u8; 32], WriteError> {
    <[u8; 32]>::try_from(bytes).map_err(invariant_decoding(reason))
}

fn row_to_intake(row: &sqlx::postgres::PgRow) -> Result<IntakeRow, WriteError> {
    let world: String = row.try_get("world_id")?;
    let key = OriginalMailKey::new(
        &row.try_get::<String, _>("bot_uid")?,
        parse_world(&world)?,
        &row.try_get::<String, _>("external_mid")?,
    )
    .map_err(invariant_decoding("consignment_intake_mail_key"))?;
    let leg: String = row.try_get("leg")?;
    let facts = ReturnIntakeFacts {
        k: key.clone(),
        contract_id: row.try_get("contract_id")?,
        obligation_id: row.try_get("obligation_id")?,
        original_round: u32::try_from(row.try_get::<i32, _>("original_round")?)?,
        original_attempt: AttemptKey {
            delivery_id: row.try_get("original_delivery_id")?,
            fence: u64::try_from(row.try_get::<i64, _>("original_fence")?)?,
        },
        sent_mid: row.try_get("sent_mid")?,
        rts_observation_id: row.try_get("rts_observation_id")?,
        rts_returned_at: row.try_get::<Timestamp, _>("rts_returned_at")?,
        leg: ReturnLeg::parse(&leg).map_err(invariant_decoding("consignment_intake_leg"))?,
        frozen_manifest_digest: digest(
            row.try_get::<&[u8], _>("manifest_digest")?,
            "consignment_intake_manifest",
        )?,
        session_id: row.try_get("session_id")?,
    };
    Ok(IntakeRow {
        intake_id: row.try_get("id")?,
        key,
        decision_id: row.try_get("decision_id")?,
        take_work_id: row.try_get("take_work_id")?,
        take_delivery_id: row.try_get("take_delivery_id")?,
        facts,
    })
}

/// 按 K 读接管；不加锁（调用方已持 K 的会话锁）。
pub(super) async fn load_intake_by_key(
    connection: &mut PgConnection,
    key: &OriginalMailKey,
) -> Result<Option<IntakeRow>, WriteError> {
    let columns = MailKeyColumns::from_key(key);
    let row =
        sqlx::query(intake_select!("WHERE bot_uid = $1 AND world_id = $2 AND external_mid = $3"))
            .bind(columns.bot_uid)
            .bind(columns.world_id)
            .bind(columns.external_mid)
            .fetch_optional(&mut *connection)
            .await?;
    row.as_ref().map(row_to_intake).transpose()
}

/// 按 ID 读接管；接管行只追加且运行账号对它没有 UPDATE 权限，不能加行锁，一致性由 K 的会话锁保证。
pub(super) async fn load_intake(
    connection: &mut PgConnection,
    intake_id: Uuid,
) -> Result<Option<IntakeRow>, WriteError> {
    let row = sqlx::query(intake_select!("WHERE id = $1"))
        .bind(intake_id)
        .fetch_optional(&mut *connection)
        .await?;
    row.as_ref().map(row_to_intake).transpose()
}

/// 接管行转领域的既有接管。
pub(super) fn existing_of(row: &IntakeRow) -> ExistingIntake {
    ExistingIntake {
        contract_id: row.facts.contract_id,
        obligation_id: row.facts.obligation_id,
        original_round: row.facts.original_round,
        original_attempt: row.facts.original_attempt,
        sent_mid: row.facts.sent_mid.clone(),
        leg: row.facts.leg,
        frozen_manifest_digest: row.facts.frozen_manifest_digest,
    }
}

/// 该 K 在终局槽里的结论。
pub(super) async fn k_final(
    connection: &mut PgConnection,
    key: &OriginalMailKey,
) -> Result<KFinalDisposition, WriteError> {
    let columns = MailKeyColumns::from_key(key);
    let kind: Option<String> = sqlx::query_scalar(
        "SELECT kind FROM public.mail_final_dispositions
         WHERE bot_uid = $1 AND world_id = $2 AND external_mid = $3",
    )
    .bind(columns.bot_uid)
    .bind(columns.world_id)
    .bind(columns.external_mid)
    .fetch_optional(&mut *connection)
    .await?;
    Ok(match kind.as_deref() {
        None => KFinalDisposition::None,
        Some("acquire_return") => KFinalDisposition::AcquireReturn,
        Some(_) => KFinalDisposition::Other,
    })
}

/// 同轮同腿已被另一个 K 接管（`UNIQUE(合同, 义务, 原轮, 腿)` 的软前置，唯一键兜底）。
pub(super) async fn same_leg_other_k(
    connection: &mut PgConnection,
    origin: &RtsOrigin,
    key: &OriginalMailKey,
) -> Result<Option<(Uuid, OriginalMailKey)>, WriteError> {
    let columns = MailKeyColumns::from_key(key);
    let row = sqlx::query(
        "SELECT id, bot_uid, world_id, external_mid FROM public.consignment_return_intakes
         WHERE contract_id = $1 AND obligation_id = $2 AND original_round = $3 AND leg = $4
           AND NOT (bot_uid = $5 AND world_id = $6 AND external_mid = $7)",
    )
    .bind(origin.contract_id)
    .bind(origin.obligation_id)
    .bind(i32::try_from(origin.original_round)?)
    .bind(origin.leg.as_str())
    .bind(columns.bot_uid)
    .bind(columns.world_id)
    .bind(columns.external_mid)
    .fetch_optional(&mut *connection)
    .await?;
    row.map(|row| {
        let world: String = row.try_get("world_id")?;
        let other = OriginalMailKey::new(
            &row.try_get::<String, _>("bot_uid")?,
            parse_world(&world)?,
            &row.try_get::<String, _>("external_mid")?,
        )
        .map_err(invariant_decoding("consignment_intake_mail_key"))?;
        Ok((row.try_get("id")?, other))
    })
    .transpose()
}

fn leg_of_attempt(value: &str) -> Option<ReturnLeg> {
    // 寄售的 isekai 载体派发只寄 1 Credit（COD P+1、无附件），被退回的是载体本金，不是装备：
    // `carrier` 尝试映射为现金本金腿 `CashPrincipal`，Take 起写同事务开该 UID 的 opening 阻断，消费时
    // 经 `return_cash_in_tx` 回补原 carrier 并记 `rts_principal`。
    // 映射成装备腿会漏掉阻断与回补，失败方向是资金责任悬空（不变量 4、6）。
    match value {
        "original" => Some(ReturnLeg::Original),
        "carrier" => Some(ReturnLeg::CashPrincipal),
        "cash_payout" => Some(ReturnLeg::CashPayout),
        "cash_refund" => Some(ReturnLeg::CashRefund),
        _ => None,
    }
}

/// 由派发轮、唯一的 Sent 绑定与冻结尝试得出 RTS 的来源。
///
/// 只在“定位不到轮”“该轮投递在 K 的世界不是恰一条 Sent 绑定”“发送尝试的腿读不出”时返回空
/// （来源不明）；其余证明项逐项填入 [`RtsSourceProof`]，由领域决定哪些必须为真。
///
/// 保护不变量 4、6：RTS 只有在原发送的合同、义务、轮、Sent MID、腿与冻结身份全部由本地持久
/// 事实指认时才有来源；清单摘要只在 RTS 清单符合退件期望时才作为“已验证”交给领域（它同时是
/// Take 工作的冻结清单）。领取带 COD 的邮件会让 Bot 付款，COD 不为 0 的退件永远拿不到摘要。
pub(super) async fn read_origin(
    connection: &mut PgConnection,
    locator: RoundLocator,
    key: &OriginalMailKey,
    observation: &StoredObservation,
) -> Result<Option<OriginRead>, WriteError> {
    let round = match locator {
        RoundLocator::ByObligationRound { obligation_id, round } => sqlx::query(
            "SELECT contract_id, obligation_id, round, round_id, delivery_id, bot_uid, world_id,
                    subject, body_digest
             FROM public.consignment_dispatch_rounds WHERE obligation_id = $1 AND round = $2",
        )
        .bind(obligation_id)
        .bind(i32::try_from(round)?)
        .fetch_optional(&mut *connection)
        .await?,
        RoundLocator::ByRoundId(round_id) => sqlx::query(
            "SELECT contract_id, obligation_id, round, round_id, delivery_id, bot_uid, world_id,
                    subject, body_digest
             FROM public.consignment_dispatch_rounds WHERE round_id = $1",
        )
        .bind(round_id)
        .fetch_optional(&mut *connection)
        .await?,
    };
    let Some(round) = round else { return Ok(None) };
    let delivery_id: Uuid = round.try_get("delivery_id")?;
    let bindings = sqlx::query(
        "SELECT binding.external_mail_id, binding.fencing_version, attempt.sending_at,
                attempt.expectation
         FROM public.delivery_sent_bindings AS binding
         JOIN public.delivery_send_attempts AS attempt
           ON attempt.delivery_id = binding.delivery_id
          AND attempt.fencing_version = binding.fencing_version
         WHERE binding.delivery_id = $1 AND binding.world_id = $2",
    )
    .bind(delivery_id)
    .bind(key.world().as_str())
    .fetch_all(&mut *connection)
    .await?;
    // 同一轮投递在该世界恰有一个已绑定的 Sent MID，才能指认“被退回的是哪一封”。
    let [binding] = bindings.as_slice() else { return Ok(None) };
    let fence = u64::try_from(binding.try_get::<i64, _>("fencing_version")?)?;
    let leg: Option<String> = sqlx::query_scalar(
        "SELECT leg FROM public.consignment_dispatch_attempts
         WHERE delivery_id = $1 AND fence = $2",
    )
    .bind(delivery_id)
    .bind(i64::try_from(fence)?)
    .fetch_optional(&mut *connection)
    .await?;
    let Some(leg) = leg.as_deref().and_then(leg_of_attempt) else { return Ok(None) };
    let expectation: Value = binding.try_get("expectation")?;
    let session_name = session_player_name(connection, key, observation.session_id).await?;
    let source_proof = source_proof(&round, &expectation, observation, session_name.as_deref())?;
    let manifest_matches = returned_manifest_matches(
        &FrozenSendAssets {
            credits: expectation.get("credits").and_then(Value::as_i64),
            cod: expectation.get("cod").and_then(Value::as_i64),
            equipment_ids: expectation
                .get("equipment_ids")
                .and_then(Value::as_array)
                .and_then(|ids| ids.iter().map(Value::as_str).collect::<Option<Vec<&str>>>()),
        },
        &ReturnedAssets {
            credits: observation.credits,
            cod: observation.cod,
            item_eids: observation.items.iter().map(|item| item.canonical_eid.as_deref()).collect(),
        },
    );
    let world: String = round.try_get("world_id")?;
    Ok(Some(OriginRead {
        origin: RtsOrigin {
            contract_id: round.try_get("contract_id")?,
            obligation_id: round.try_get("obligation_id")?,
            original_round: u32::try_from(round.try_get::<i32, _>("round")?)?,
            original_attempt: AttemptKey { delivery_id, fence },
            bot_uid: round.try_get("bot_uid")?,
            world: parse_world(&world)?,
            sent_mid: binding.try_get("external_mail_id")?,
            sent_at: binding.try_get::<Timestamp, _>("sending_at")?,
            leg,
            frozen_manifest_digest: observation.manifest_digest,
            session_id: observation.session_id,
            source_proof,
        },
        observed_manifest_digest: manifest_matches.then_some(observation.manifest_digest),
    }))
}

/// 观察所属证据会话的 Bot 显示名；会话行必须属于 K 的 Bot 与世界，读不出为空。
async fn session_player_name(
    connection: &mut PgConnection,
    key: &OriginalMailKey,
    session_id: Uuid,
) -> Result<Option<String>, WriteError> {
    Ok(sqlx::query_scalar(
        "SELECT player_name FROM public.mail_evidence_sessions
         WHERE id = $1 AND bot_uid = $2 AND world_id = $3",
    )
    .bind(session_id)
    .bind(key.authenticated_bot_uid())
    .bind(key.world().as_str())
    .fetch_optional(&mut *connection)
    .await?)
}

/// 逐项比对“这封 RTS 就是本轮寄出的那一封”的内容证明；只做字节相等比较，不做归一。
///
/// 两边都来自同一次渲染：轮冻结的主题与正文摘要、发送尝试冻结的收件人；观察一侧是解析器从
/// 系统退件拆出的派发引用、退回方与原正文摘要。任何一项读不出即为假（不变量 6）。
fn source_proof(
    round: &sqlx::postgres::PgRow,
    expectation: &Value,
    observation: &StoredObservation,
    session_name: Option<&str>,
) -> Result<RtsSourceProof, WriteError> {
    let round_id: Uuid = round.try_get("round_id")?;
    let subject: String = round.try_get("subject")?;
    let body_digest: &[u8] = round.try_get("body_digest")?;
    let evidence = &observation.legacy_return_evidence;
    let mut expected_subject = Sha256::new();
    expected_subject.update(RETURNED_SUBJECT_PREFIX.as_bytes());
    expected_subject.update(subject.as_bytes());
    let expected_subject: [u8; 32] = expected_subject.finalize().into();
    let frozen_recipient = expectation.get("recipient").and_then(Value::as_str);
    Ok(RtsSourceProof {
        // `Uuid` 的文本形是规范小写连字符形；引用缺失、非规范或指向别的轮都不相等。
        reference_matches: evidence.dispatch_reference.as_deref()
            == Some(round_id.to_string().as_str()),
        recipient_matches: frozen_recipient.is_some()
            && evidence.returned_from.as_deref() == frozen_recipient,
        body_matches: evidence.body_digest.is_some_and(|digest| digest.as_slice() == body_digest),
        subject_matches: observation.subject_digest == expected_subject,
        recipient_is_bot: session_name.is_some()
            && observation.recipient.as_deref() == session_name,
        observation_takeable: observation.takeable == Some(true)
            && observation.list_detail_consistent
            && !observation.unknown_attachment
            && !observation.duplicate_raw_eid
            && !observation.canonical_alias_ambiguous,
    })
}
