//! 命令账本 `consignment_commands` 的唯一读写原语：读行、身份比较、单条 INSERT、回执正文与
//! 各账本模块共用的仲裁结果类型。
//!
//! 保护不变量 1、3、6、8：同命令 ID 同请求回放首次回执，异请求冲突且不写账本；账本只追加。
//! 操作者、目标与审计取值由各命令族给出，本模块不推导。

use std::borrow::Cow;

use auction_application::consignment::{ConsignmentError, DepositBusinessRejection};
use auction_domain::consignment::OriginalMailKey;
use auction_time::Timestamp;
use serde_json::{Value, json};
use sqlx::postgres::PgRow;
use sqlx::{PgConnection, Row};
use subtle::ConstantTimeEq;
use uuid::Uuid;

use crate::database::audit_record::{AuditRow, AuditTime, insert_audit};
use crate::database::consignment::commands::errors::WriteError;
use crate::database::consignment::commands::ledger::StoredReceipt;

/// 账本行的目标列。
pub(crate) struct JournalTarget<'a> {
    /// v1 命令没有类型化目标。
    pub(crate) kind: Option<&'a str>,
    pub(crate) request_target: Cow<'a, str>,
    pub(crate) id: Option<Uuid>,
    pub(crate) mail_key: Option<&'a OriginalMailKey>,
    /// 季历标识与冻结版本。
    pub(crate) season: Option<(&'a str, &'a [u8])>,
}

impl<'a> JournalTarget<'a> {
    /// v1 目标：只有 `request_target`。
    pub(crate) fn untyped(request_target: String) -> Self {
        Self {
            kind: None,
            request_target: request_target.into(),
            id: None,
            mail_key: None,
            season: None,
        }
    }

    pub(crate) fn by_id(kind: &'a str, id: Uuid) -> Self {
        Self {
            kind: Some(kind),
            request_target: id.to_string().into(),
            id: Some(id),
            mail_key: None,
            season: None,
        }
    }

    pub(crate) fn mail_key(key: &'a OriginalMailKey) -> Self {
        let request_target = format!(
            "{}|{}|{}",
            key.authenticated_bot_uid(),
            key.world().as_str(),
            key.external_mid()
        );
        Self {
            kind: Some("mail_key"),
            request_target: request_target.into(),
            id: None,
            mail_key: Some(key),
            season: None,
        }
    }

    pub(crate) fn season(season_id: &'a str, calendar_version: &'a [u8]) -> Self {
        Self {
            kind: Some("season"),
            request_target: season_id.into(),
            id: None,
            mail_key: None,
            season: Some((season_id, calendar_version)),
        }
    }
}

/// 一条命令在账本里的身份；仲裁与追加共用一份。
pub(crate) struct JournalIdentity<'a> {
    pub(crate) command_id: Uuid,
    pub(crate) actor_kind: &'a str,
    pub(crate) actor_ref: Cow<'a, str>,
    pub(crate) operation: &'a str,
    pub(crate) target: JournalTarget<'a>,
    pub(crate) digest: [u8; 32],
}

/// 账本行里身份以外的回执列。
pub(crate) struct JournalReceipt<'a> {
    pub(crate) schema_version: i16,
    pub(crate) replay_key_id: Option<Uuid>,
    pub(crate) listing_id: Option<Uuid>,
    pub(crate) status: i16,
    pub(crate) code: &'a str,
    pub(crate) body: &'a Value,
    /// `None` 取事务开始时刻。
    pub(crate) created_at: Option<Timestamp>,
}

/// 按命令 ID 读出账本行；`None` 为首次出现。
pub(crate) async fn read_row(
    connection: &mut PgConnection,
    command_id: Uuid,
) -> Result<Option<PgRow>, sqlx::Error> {
    sqlx::query(
        "SELECT schema_version, actor_kind, actor_ref, operation, request_target,
                request_digest, target_kind, target_id, target_bot_uid, target_world_id,
                target_external_mid, target_season_id, target_calendar_version,
                result_status, result_code, result_body
         FROM public.consignment_commands WHERE command_id = $1",
    )
    .bind(command_id)
    .fetch_optional(connection)
    .await
}

/// 账本行的 actor、操作与目标列是否与本次命令一致；不含结构版本与摘要。
pub(crate) fn same_actor_and_target(
    row: &PgRow,
    identity: &JournalIdentity<'_>,
) -> Result<bool, sqlx::Error> {
    let target = &identity.target;
    let mail = target.mail_key;
    Ok(row.try_get::<&str, _>("actor_kind")? == identity.actor_kind
        && row.try_get::<&str, _>("actor_ref")? == identity.actor_ref
        && row.try_get::<&str, _>("operation")? == identity.operation
        && row.try_get::<&str, _>("request_target")? == target.request_target
        && row.try_get::<Option<&str>, _>("target_kind")? == target.kind
        && row.try_get::<Option<Uuid>, _>("target_id")? == target.id
        && row.try_get::<Option<&str>, _>("target_bot_uid")?
            == mail.map(OriginalMailKey::authenticated_bot_uid)
        && row.try_get::<Option<&str>, _>("target_world_id")?
            == mail.map(|key| key.world().as_str())
        && row.try_get::<Option<&str>, _>("target_external_mid")?
            == mail.map(OriginalMailKey::external_mid)
        && row.try_get::<Option<&str>, _>("target_season_id")?
            == target.season.map(|(season_id, _)| season_id)
        && row.try_get::<Option<&[u8]>, _>("target_calendar_version")?
            == target.season.map(|(_, calendar_version)| calendar_version))
}

/// 账本行里的首次回执。
pub(crate) fn stored_receipt(row: &PgRow) -> Result<StoredReceipt, sqlx::Error> {
    Ok(StoredReceipt {
        status: row.try_get("result_status")?,
        code: row.try_get("result_code")?,
        body: row.try_get("result_body")?,
    })
}

/// 账本行与 v2 命令是否同一请求：结构版本、身份列与常量时间比较的摘要。
pub(crate) fn same_request(
    row: &PgRow,
    identity: &JournalIdentity<'_>,
) -> Result<bool, sqlx::Error> {
    let digest: &[u8] = row.try_get("request_digest")?;
    Ok(row.try_get::<i16, _>("schema_version")? == 2
        && same_actor_and_target(row, identity)?
        && digest.len() == 32
        && bool::from(digest.ct_eq(identity.digest.as_slice())))
}

/// 不变量 1：`None` 为首次；同请求返回首次回执，身份或摘要不同返回 `CommandIdConflict`。
pub(crate) async fn replay_row(
    connection: &mut PgConnection,
    identity: &JournalIdentity<'_>,
) -> Result<Option<StoredReceipt>, WriteError> {
    let Some(row) = read_row(connection, identity.command_id).await? else {
        return Ok(None);
    };
    if !same_request(&row, identity)? {
        return Err(ConsignmentError::CommandIdConflict.into());
    }
    Ok(Some(stored_receipt(&row)?))
}

/// 全部账本行的唯一 INSERT。
pub(crate) async fn insert_command(
    connection: &mut PgConnection,
    identity: &JournalIdentity<'_>,
    receipt: JournalReceipt<'_>,
) -> Result<(), sqlx::Error> {
    let target = &identity.target;
    let mail = target.mail_key;
    sqlx::query(
        "INSERT INTO public.consignment_commands
            (command_id, schema_version, actor_kind, actor_ref, operation, request_target,
             request_digest, replay_key_id, listing_id, target_kind, target_id, target_bot_uid,
             target_world_id, target_external_mid, target_season_id, target_calendar_version,
             result_status, result_code, result_body, created_at)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16,
                 $17, $18, $19, COALESCE($20::timestamptz, transaction_timestamp()))",
    )
    .bind(identity.command_id)
    .bind(receipt.schema_version)
    .bind(identity.actor_kind)
    .bind(identity.actor_ref.as_ref())
    .bind(identity.operation)
    .bind(target.request_target.as_ref())
    .bind(identity.digest.as_slice())
    .bind(receipt.replay_key_id)
    .bind(receipt.listing_id)
    .bind(target.kind)
    .bind(target.id)
    .bind(mail.map(OriginalMailKey::authenticated_bot_uid))
    .bind(mail.map(|key| key.world().as_str()))
    .bind(mail.map(OriginalMailKey::external_mid))
    .bind(target.season.map(|(season_id, _)| season_id))
    .bind(target.season.map(|(_, calendar_version)| calendar_version))
    .bind(receipt.status)
    .bind(receipt.code)
    .bind(receipt.body)
    .bind(receipt.created_at)
    .execute(connection)
    .await?;
    Ok(())
}

/// v2 回执公共头：结构版本、操作、处置与命令 ID；`fields` 是该操作的其余字段。
pub(crate) fn receipt_body(
    operation: &str,
    command_id: Uuid,
    disposition: &str,
    fields: Value,
) -> Value {
    let mut body = json!({
        "schema_version": 2,
        "operation": operation,
        "disposition": disposition,
        "command_id": command_id.to_string(),
    });
    if let (Some(target), Value::Object(extra)) = (body.as_object_mut(), fields) {
        target.extend(extra);
    }
    body
}

/// 确定拒绝的安全回执正文：只含公共头与稳定码。
pub(crate) fn rejected_body(operation: &str, command_id: Uuid, code: &str) -> Value {
    receipt_body(operation, command_id, "rejected", json!({ "code": code }))
}

/// 确定拒绝的安全回执。状态码无法确定地入账时失败关闭，不回退成别的状态。
pub(crate) fn rejection_receipt(
    operation: &str,
    command_id: Uuid,
    status: u16,
    code: &str,
) -> Result<StoredReceipt, WriteError> {
    let Ok(status) = i16::try_from(status) else {
        return Err(WriteError::invariant("consignment_rejection_status"));
    };
    Ok(StoredReceipt {
        status,
        code: code.to_owned(),
        body: rejected_body(operation, command_id, code),
    })
}

/// 以命令本身为实体的审计行；动作名恒为 `consignment.<操作码>`。
struct CommandAudit<'a> {
    occurred_at: AuditTime,
    actor_type: &'a str,
    actor_id: &'a str,
    status: i16,
    request_id: Option<&'a str>,
    source: &'a str,
    metadata: Value,
}

async fn insert_command_audit(
    connection: &mut PgConnection,
    identity: &JournalIdentity<'_>,
    audit: CommandAudit<'_>,
) -> Result<(), sqlx::Error> {
    insert_audit(
        connection,
        AuditRow {
            id: Uuid::new_v4(),
            occurred_at: audit.occurred_at,
            actor_type: audit.actor_type,
            actor_id: audit.actor_id,
            action: &format!("consignment.{}", identity.operation),
            entity_type: "consignment_command",
            entity_id: &identity.command_id.to_string(),
            result: if audit.status < 400 { "success" } else { "rejected" },
            request_id: audit.request_id,
            source: audit.source,
            metadata: audit.metadata,
        },
    )
    .await
}

/// 服务与后台命令的审计：操作者同账本行，元数据只记命令与处置码，时刻取事务时刻。
pub(crate) async fn audit_disposition(
    connection: &mut PgConnection,
    identity: &JournalIdentity<'_>,
    source: &str,
    request_id: Option<&str>,
    status: i16,
    disposition: &str,
) -> Result<(), sqlx::Error> {
    let audit = CommandAudit {
        occurred_at: AuditTime::TransactionDefault,
        actor_type: identity.actor_kind,
        actor_id: &identity.actor_ref,
        status,
        request_id,
        source,
        metadata: json!({ "command_id": identity.command_id, "disposition": disposition }),
    };
    insert_command_audit(connection, identity, audit).await
}

/// Public 命令的审计：恒记为 `public_user` / `public`，元数据带结果码与处置码。
pub(crate) async fn audit_public_receipt(
    connection: &mut PgConnection,
    identity: &JournalIdentity<'_>,
    actor_id: &str,
    request_id: Option<&str>,
    receipt: &StoredReceipt,
    now: Timestamp,
) -> Result<(), sqlx::Error> {
    let disposition = receipt.body.get("disposition").and_then(Value::as_str).unwrap_or("unknown");
    let audit = CommandAudit {
        occurred_at: AuditTime::At(now),
        actor_type: "public_user",
        actor_id,
        status: receipt.status,
        request_id,
        source: "public",
        metadata: json!({
            "command_id": identity.command_id,
            "code": receipt.code,
            "disposition": disposition,
        }),
    };
    insert_command_audit(connection, identity, audit).await
}

/// 服务与后台命令定案的一行账本内容。
pub(crate) struct ServiceOutcome<'a> {
    pub(crate) status: i16,
    pub(crate) code: &'a str,
    pub(crate) body: &'a Value,
    pub(crate) disposition: &'a str,
    pub(crate) listing_id: Option<Uuid>,
    pub(crate) source: &'a str,
    pub(crate) request_id: Option<&'a str>,
}

/// v2 账本行与审计行同事务追加；审计只记命令与处置码，不含装备、预约码或凭据。
pub(crate) async fn append_service_outcome(
    connection: &mut PgConnection,
    identity: &JournalIdentity<'_>,
    outcome: ServiceOutcome<'_>,
) -> Result<(), WriteError> {
    let receipt = JournalReceipt {
        schema_version: 2,
        replay_key_id: None,
        listing_id: outcome.listing_id,
        status: outcome.status,
        code: outcome.code,
        body: outcome.body,
        created_at: None,
    };
    insert_command(connection, identity, receipt).await?;
    audit_disposition(
        connection,
        identity,
        outcome.source,
        outcome.request_id,
        outcome.status,
        outcome.disposition,
    )
    .await?;
    Ok(())
}

/// Worker 侧服务命令的定案行：账本与审计来源恒为 `worker`，不带请求标识。
async fn append_worker_outcome(
    connection: &mut PgConnection,
    identity: &JournalIdentity<'_>,
    status: i16,
    code: &str,
    body: &Value,
    disposition: &str,
    listing_id: Option<Uuid>,
) -> Result<(), WriteError> {
    let outcome = ServiceOutcome {
        status,
        code,
        body,
        disposition,
        listing_id,
        source: "worker",
        request_id: None,
    };
    append_service_outcome(connection, identity, outcome).await
}

/// Worker 命令的成功回执与审计；`fields` 是该操作的必有字段，公共头由本函数补齐。
pub(crate) async fn append_worker_success(
    connection: &mut PgConnection,
    identity: &JournalIdentity<'_>,
    listing_id: Option<Uuid>,
    disposition: &str,
    fields: Value,
) -> Result<(), WriteError> {
    let body = receipt_body(identity.operation, identity.command_id, disposition, fields);
    append_worker_outcome(connection, identity, 200, "ok", &body, disposition, listing_id).await
}

/// 追加 Worker 命令的确定拒绝并返回拒绝步骤；只占该次命令 ID，不写任何业务事实。
pub(crate) async fn append_worker_rejection<T>(
    connection: &mut PgConnection,
    identity: &JournalIdentity<'_>,
    rejection: Rejection,
) -> Result<Step<T>, WriteError> {
    let body = rejected_body(identity.operation, identity.command_id, rejection.code());
    let status = rejection.status();
    append_worker_outcome(connection, identity, status, rejection.code(), &body, "rejected", None)
        .await?;
    Ok(Step::Rejected(rejection))
}

/// 服务命令的确定拒绝闭集；码与状态必须落在账本的回执白名单内。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Rejection {
    /// fence 或 claim token 已不是当前领取。
    FenceMismatch,
    LeaseLost,
    /// 来源、冻结身份或工作与请求不一致。
    SourceMismatch,
    /// 缺少完成动作所需的证明或前置事实。
    EvidenceUnproven,
    /// 证据互相矛盾或事实无法成立。
    EvidenceConflict,
    /// 当前状态不允许该动作。
    ActionNotAllowed,
    /// 同一业务对象已有另一份处置。
    DispositionConflict,
}

impl Rejection {
    pub(crate) const fn code(self) -> &'static str {
        match self {
            Self::FenceMismatch => "fence_mismatch",
            Self::LeaseLost => "lease_lost",
            Self::SourceMismatch => "source_mismatch",
            Self::EvidenceUnproven => "evidence_unproven",
            Self::EvidenceConflict => "evidence_conflict",
            Self::ActionNotAllowed => "action_not_allowed",
            Self::DispositionConflict => "disposition_conflict",
        }
    }

    pub(crate) const fn status(self) -> i16 {
        match self {
            Self::ActionNotAllowed => 403,
            _ => 409,
        }
    }

    /// 提交之后给调用方的应用错误；租约过期沿用 `LeaseLost`。
    pub(crate) const fn into_error(self) -> ConsignmentError {
        let rejection = match self {
            Self::LeaseLost => return ConsignmentError::LeaseLost,
            Self::FenceMismatch => DepositBusinessRejection::FenceMismatch,
            Self::SourceMismatch => DepositBusinessRejection::SourceMismatch,
            Self::EvidenceUnproven => DepositBusinessRejection::EvidenceUnproven,
            Self::EvidenceConflict => DepositBusinessRejection::EvidenceConflict,
            Self::ActionNotAllowed => DepositBusinessRejection::ActionNotAllowed,
            Self::DispositionConflict => DepositBusinessRejection::DispositionConflict,
        };
        ConsignmentError::Deposit(rejection)
    }
}

/// 可随 [`Step`] 带出事务的确定拒绝。
pub(crate) trait RejectionError {
    fn consignment_error(self) -> ConsignmentError;
}

impl RejectionError for Rejection {
    fn consignment_error(self) -> ConsignmentError {
        self.into_error()
    }
}

impl RejectionError for DepositBusinessRejection {
    fn consignment_error(self) -> ConsignmentError {
        ConsignmentError::Deposit(self)
    }
}

/// 事务内一步的结果：完成，或确定拒绝、待提交后报告。
pub(crate) enum Step<T, R = Rejection> {
    /// 业务事实与成功回执已写入（或原回执已回放）。
    Done(T),
    /// 确定拒绝，待提交后报告。
    Rejected(R),
}

impl<T, R: RejectionError> Step<T, R> {
    /// 提交之后把确定拒绝还原成应用错误。
    pub(crate) fn into_result(self) -> Result<T, ConsignmentError> {
        match self {
            Self::Done(value) => Ok(value),
            Self::Rejected(rejection) => Err(rejection.consignment_error()),
        }
    }
}

/// 仲裁结果：已有回执原样回放，或本事务首次写入。
pub(crate) enum Arbitration<B = Value> {
    /// 同 ID 同请求的首次回执。
    Replay(B),
    /// 首次出现的命令 ID。
    First,
}

/// 不变量 1：先核身份与摘要；已存确定拒绝按原样重放为错误。
///
/// `persisted` 是本命令族会写进账本的拒绝；账本里出现其他拒绝码按 `invariant` 失败关闭。
pub(crate) async fn arbitrate_service(
    connection: &mut PgConnection,
    identity: &JournalIdentity<'_>,
    persisted: &[Rejection],
    invariant: &'static str,
) -> Result<Step<Arbitration>, WriteError> {
    let Some(receipt) = replay_row(connection, identity).await? else {
        return Ok(Step::Done(Arbitration::First));
    };
    if receipt.status >= 400 {
        let rejection = persisted
            .iter()
            .copied()
            .find(|rejection| rejection.code() == receipt.code)
            .ok_or_else(|| WriteError::invariant(invariant))?;
        return Ok(Step::Rejected(rejection));
    }
    Ok(Step::Done(Arbitration::Replay(receipt.body)))
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use uuid::Uuid;

    use super::JournalTarget;
    use super::Rejection;
    use super::receipt_body;
    use super::rejection_receipt;

    #[test]
    fn receipt_body_adds_operation_fields_to_the_v2_header() {
        let body = receipt_body("purchase", Uuid::nil(), "accepted", json!({ "price": 5 }));
        assert_eq!(
            body,
            json!({
                "schema_version": 2,
                "operation": "purchase",
                "disposition": "accepted",
                "command_id": "00000000-0000-0000-0000-000000000000",
                "price": 5,
            })
        );
    }

    #[test]
    fn rejection_receipt_keeps_the_status_or_fails_closed() {
        let rejected = rejection_receipt("purchase", Uuid::nil(), 409, "lease_lost");
        assert!(matches!(
            rejected,
            Ok(receipt) if receipt.status == 409
                && receipt.body["disposition"] == "rejected"
                && receipt.body["code"] == "lease_lost"
        ));
        assert!(rejection_receipt("purchase", Uuid::nil(), u16::MAX, "lease_lost").is_err());
    }

    #[test]
    fn persisted_rejection_codes_and_statuses_are_stable() {
        assert_eq!(Rejection::ActionNotAllowed.status(), 403);
        assert_eq!(Rejection::LeaseLost.status(), 409);
        assert_eq!(Rejection::LeaseLost.code(), "lease_lost");
    }

    #[test]
    fn typed_target_uses_the_id_as_request_target() {
        let id = Uuid::from_u128(7);
        let target = JournalTarget::by_id("listing", id);
        assert_eq!(target.kind, Some("listing"));
        assert_eq!(target.id, Some(id));
        assert_eq!(target.request_target, id.to_string());
    }
}
