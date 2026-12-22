//! v2 命令的同一事务写入：挂单、事件、回执与审计一次提交。

use auction_application::consignment::{
    DepositActor, DepositBusinessRejection, DepositOperation, ListingStateChange,
};
use auction_application::core::RequestHash;
use auction_domain::consignment::{ListingSnapshot, ListingState};
use auction_time::Timestamp;
use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

use super::errors::WriteError;
use super::facts::{Audit, audit};
use super::journal::{JournalIdentity, JournalReceipt, insert_command, rejected_body};
use super::ledger::{DepositTarget, StoredReceipt, actor_reference, audit_actor};
use super::receipts_v2::DepositReceipt;
use super::session::DepositTransaction;
use crate::database::consignment::listings::projection::{LockedListing, update};
use crate::database::consignment::trail::{ListingEvent, append_listing_event};
use crate::database::pool::TrackedTransaction;

/// 一条 v2 命令暂存到内存、待账本行写入后统一追加的事件。
pub(crate) struct DepositEvent {
    listing_id: Uuid,
    from_state: Option<ListingState>,
    projection: ListingSnapshot,
    event_kind: &'static str,
    reason_code: Option<&'static str>,
    actor: &'static str,
    now: Timestamp,
}

/// 已通过账本仲裁的首次写入能力。事件在账本行写入前只驻留内存。
pub(crate) struct DepositWriter<'w, 'tx, 'conn> {
    pub(super) tx: &'w mut DepositTransaction<'tx, 'conn>,
    pub(super) actor: DepositActor,
    pub(super) operation: DepositOperation,
    pub(super) target: DepositTarget,
    pub(super) events: Vec<DepositEvent>,
    pub(super) request_hash: RequestHash,
    pub(super) request_id: Option<&'w str>,
    /// 只进追加审计 metadata 的私有说明（不进账本回执与 DTO）；键名固定。
    pub(super) audit_note: Option<(&'static str, String)>,
}

impl<'w, 'tx, 'conn> DepositWriter<'w, 'tx, 'conn> {
    /// 供业务 SQL 使用同一顶层事务连接。
    pub(crate) fn connection(&mut self) -> &mut PgConnection {
        self.tx.connection()
    }

    /// 登记一条私有说明，随成功或确定拒绝的审计一起落库（不变量 7、8；先例是 `admin_delist_reason`）。
    pub(crate) fn set_private_audit_note(&mut self, key: &'static str, note: &str) {
        self.audit_note = Some((key, note.to_owned()));
    }

    /// 当前事务的命令 ID；命令行由 [`Self::finish`] 最后写入，子事实可先引用。
    pub(crate) const fn command_id(&self) -> Uuid {
        self.tx.command_id()
    }

    /// 供两个旧 owner 的事务内原语使用同一持有事务。
    pub(crate) fn tracked(&mut self) -> &mut TrackedTransaction<'conn, sqlx::Postgres> {
        self.tx.tracked()
    }

    /// 锁内更新一条挂单并暂存同版本事件；调用方必须已持有卖家与实物锁。
    pub(crate) async fn stage_listing_update(
        &mut self,
        current: &LockedListing,
        projection: ListingSnapshot,
        snapshot_id: Option<Uuid>,
        event_kind: &'static str,
        reason_code: Option<&'static str>,
        now: Timestamp,
    ) -> Result<(), WriteError> {
        if !self.tx.keys.equipment.contains(&current.identity.equipment)
            || !self.tx.keys.sellers.contains(&current.identity.seller_user_id)
        {
            return Err(WriteError::invariant("consignment_deposit_missing_business_lock"));
        }
        if projection.mode != current.snapshot.mode
            || projection.state_version.value() != current.snapshot.state_version.value() + 1
        {
            return Err(WriteError::invariant("consignment_deposit_listing_transition"));
        }
        // 不变量 2、3、6：只更新锁定的旧版本；事件与回执由账本提交前统一复核。
        update(self.tx.connection(), current, projection, snapshot_id, reason_code, now).await?;
        self.events.push(DepositEvent {
            listing_id: current.listing_id,
            from_state: Some(current.snapshot.state),
            projection,
            event_kind,
            reason_code,
            actor: self.actor.kind(),
            now,
        });
        Ok(())
    }

    /// 已暂存事件的逐件 L，供应用层回执直接使用；顺序为业务写入顺序。
    pub(crate) fn listing_changes(&self) -> Vec<ListingStateChange> {
        self.events
            .iter()
            .map(|event| ListingStateChange {
                listing_id: event.listing_id,
                listing_version: event.projection.state_version.value(),
                state: event.projection.state,
            })
            .collect()
    }

    /// 测试入口为纯账本回执补一条不更新挂单的事件；命令触发器仍能看到同版本事件。
    #[cfg(feature = "test-db")]
    #[allow(clippy::too_many_arguments, reason = "测试事件列与生产事件行一一对应")]
    pub(crate) async fn stage_synthetic_event(
        &mut self,
        listing_id: Uuid,
        state_version: u64,
        from_state: Option<ListingState>,
        state: ListingState,
        event_kind: &'static str,
        reason: Option<&'static str>,
        now: Timestamp,
    ) -> Result<(), WriteError> {
        let state_version = auction_domain::consignment::ListingVersion::new(state_version)
            .map_err(super::errors::invalid_projection)?;
        let affected = sqlx::query(
            "UPDATE public.consignment_listings
             SET state = $3, state_version = $4, reason_code = $5, updated_at = $6
             WHERE id = $1 AND state_version = $4 - 1 AND state = $2",
        )
        .bind(listing_id)
        .bind(from_state.map(ListingState::as_str))
        .bind(state.as_str())
        .bind(state_version.value().cast_signed())
        .bind(reason)
        .bind(now)
        .execute(self.tx.connection())
        .await?;
        if affected.rows_affected() != 1 {
            return Err(WriteError::invariant("consignment_deposit_synthetic_listing"));
        }
        self.events.push(DepositEvent {
            listing_id,
            from_state,
            projection: ListingSnapshot {
                mode: auction_domain::consignment::ListingMode::Consigned,
                state,
                state_version,
                price: auction_domain::consignment::ListingPrice::new(101)
                    .map_err(super::errors::invalid_projection)?,
                expires_at: now,
                reason: None,
            },
            event_kind,
            reason_code: reason,
            actor: self.actor.kind(),
            now,
        });
        Ok(())
    }

    /// 写入成功回执、全部同事务事件与追加审计；任一失败由事务 owner 整体回滚。
    pub(crate) async fn finish<R: DepositReceipt>(
        mut self,
        receipt: R,
        now: Timestamp,
    ) -> Result<StoredReceipt, WriteError> {
        if receipt.operation() != self.operation
            || receipt.command_id().as_uuid() != self.tx.command_id
        {
            return Err(WriteError::invariant("consignment_deposit_receipt_operation"));
        }
        let changes = receipt.listing_changes();
        for change in &changes {
            let matched = self.events.iter().any(|event| {
                event.listing_id == change.listing_id
                    && event.projection.state_version.value() == change.listing_version
                    && event.projection.state == change.state
            });
            if !matched {
                return Err(WriteError::invariant("consignment_deposit_receipt_listing_change"));
            }
        }
        let body = receipt.body();
        let result = StoredReceipt { status: receipt.status(), code: "ok".into(), body };
        self.insert("ok", &result, now).await?;
        self.append_events().await?;
        let command_id = self.tx.command_id;
        let mut metadata = json!({
            "command_id": command_id,
            "code": result.code,
            "disposition": self.operation_body_disposition(&result.body),
            "held_reason": result.body.get("held_reason").cloned(),
        });
        if let Some((key, note)) = &self.audit_note {
            metadata[*key] = json!(note);
        }
        let command_id = self.tx.command_id;
        audit(
            self.tx.connection(),
            Audit {
                actor: audit_actor(&self.actor),
                request_id: self.request_id,
                action: operation_action(self.operation),
                // 挂单目标的审计与 v1 同形状（entity_type=consignment_listing），
                // Admin 读模型的 admin_delist_reason 连接依赖该实体与 listing id。
                listing_id: match &self.target {
                    DepositTarget::Listing(listing_id) => Some(*listing_id),
                    _ => None,
                },
                accepted: result.status < 400,
                now,
                command_id,
                metadata,
            },
        )
        .await?;
        Ok(result)
    }

    /// 已仲裁的确定拒绝：只写安全回执与拒绝审计，不追加业务事件。
    ///
    /// 拒绝码须落在 `000134` 的结果码 CHECK 闭集内；新增业务拒绝时同步扩 CHECK。
    ///
    /// 返回 `None` 表示 `Listing` 目标不存在：确定拒绝不入账（无回执、无审计）。保护的不变量：
    /// 回执的 `listing_id` 外键（不可延迟）无法引用不存在的挂单，硬写只会得到 23503 并被
    /// 误报成 503；挂单行只追加且 RESTRICT，存在即不会消失；同时避免任意 UUID 向只追加账本与
    /// 审计灌行。不变量 1 的例外：未入账的拒绝在命令锁下对同一 `command_id` 重放时重新求值，
    /// 挂单 ID 由服务端生成，结果仍确定。
    pub(crate) async fn finish_rejection(
        mut self,
        rejection: DepositBusinessRejection,
        now: Timestamp,
    ) -> Result<Option<StoredReceipt>, WriteError> {
        if let DepositTarget::Listing(listing_id) = &self.target {
            let exists: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM public.consignment_listings WHERE id = $1)",
            )
            .bind(*listing_id)
            .fetch_one(self.tx.connection())
            .await
            .map_err(WriteError::from)?;
            if !exists {
                return Ok(None);
            }
        }
        let result = StoredReceipt {
            status: rejection.status() as i16,
            code: rejection.code().into(),
            body: rejected_body(self.operation.as_str(), self.tx.command_id, rejection.code()),
        };
        self.insert(rejection.code(), &result, now).await?;
        let command_id = self.tx.command_id;
        let mut metadata = json!({
            "command_id": command_id,
            "code": rejection.code(),
            "disposition": "rejected",
        });
        if let Some((key, note)) = &self.audit_note {
            metadata[*key] = json!(note);
        }
        audit(
            self.tx.connection(),
            Audit {
                actor: audit_actor(&self.actor),
                request_id: self.request_id,
                action: operation_action(self.operation),
                listing_id: None,
                accepted: false,
                now,
                command_id,
                metadata,
            },
        )
        .await?;
        Ok(Some(result))
    }

    fn operation_body_disposition<'a>(&self, body: &'a Value) -> &'a str {
        body.get("disposition").and_then(Value::as_str).unwrap_or("unknown")
    }

    async fn insert(
        &mut self,
        code: &str,
        result: &StoredReceipt,
        now: Timestamp,
    ) -> Result<(), WriteError> {
        let listing_id = match &self.target {
            DepositTarget::Listing(listing_id) => Some(*listing_id),
            _ => None,
        };
        // 不变量 1、3、7、8：回执、类型化目标与命令身份同一条插入；目标列不复制正文。
        let identity = JournalIdentity {
            command_id: self.tx.command_id,
            actor_kind: self.actor.kind(),
            actor_ref: actor_reference(&self.actor).into(),
            operation: self.operation.as_str(),
            target: self.target.journal(),
            digest: self.request_hash.as_bytes(),
        };
        let receipt = JournalReceipt {
            schema_version: 2,
            replay_key_id: None,
            listing_id,
            status: result.status,
            code,
            body: &result.body,
            created_at: Some(now),
        };
        insert_command(self.tx.connection(), &identity, receipt).await?;
        Ok(())
    }

    /// 测试专用的裸回执写入：仍走同一账本与约束，不绕过 v2 目标形状。
    #[cfg(feature = "test-db")]
    pub(crate) async fn finish_raw(
        mut self,
        status: i16,
        body: Value,
        now: Timestamp,
    ) -> Result<StoredReceipt, WriteError> {
        let result = StoredReceipt { status, code: "ok".into(), body };
        self.insert("ok", &result, now).await?;
        self.append_events().await?;
        Ok(result)
    }

    /// 追加本命令累积的业务事件；与回执同事务。
    async fn append_events(&mut self) -> Result<(), WriteError> {
        let command_id = self.tx.command_id;
        for event in &self.events {
            append_listing_event(
                self.tx.connection(),
                ListingEvent {
                    listing_id: event.listing_id,
                    state_version: event.projection.state_version.value().cast_signed(),
                    command_id,
                    actor_kind: event.actor,
                    event_kind: event.event_kind,
                    from_state: event.from_state.map(ListingState::as_str),
                    to_state: event.projection.state.as_str(),
                    reason_code: event.reason_code,
                    price: event.projection.price.value(),
                    occurred_at: event.now,
                },
            )
            .await?;
        }
        Ok(())
    }
}

const fn operation_action(operation: DepositOperation) -> &'static str {
    match operation {
        DepositOperation::IssueReservation => "consignment.issue_reservation",
        DepositOperation::ExpireReservation => "consignment.expire_reservation",
        DepositOperation::DecideEnvelope => "consignment.decide_envelope",
        DepositOperation::AppendQuarantineObservation => {
            "consignment.append_quarantine_observation"
        }
        DepositOperation::RecheckQuarantine => "consignment.recheck_quarantine",
        DepositOperation::ReleaseQuarantine => "consignment.release_quarantine",
        DepositOperation::StartDispositionWrite => "consignment.start_disposition_write",
        DepositOperation::ApplyMailProof => "consignment.apply_mail_proof",
        DepositOperation::Withdraw => "consignment.withdraw",
        DepositOperation::AdminDelist => "consignment.admin_delist",
        DepositOperation::ReleaseOperationsHold => "consignment.release_hold",
        DepositOperation::SeasonNotice => "consignment.season_notice",
        DepositOperation::SeasonClose => "consignment.season_close",
        // 账本 `operation` 的 CHECK 由迁移 000137 登记以下操作。
        DepositOperation::Relist => "consignment.relist",
        DepositOperation::ConfirmPositionLoss => "consignment.confirm_position_loss",
        DepositOperation::RecordLossCaseOutcome => "consignment.record_loss_case_outcome",
        DepositOperation::RecordPositionLossProof => "consignment.record_position_loss_proof",
        DepositOperation::FulfillWithdrawIntent => "consignment.fulfill_withdraw_intent",
    }
}
