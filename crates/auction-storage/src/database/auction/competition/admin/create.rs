//! PostgreSQL 管理端拍卖创建及其审计/实时记录。

use auction_application::admin::{
    AdminAuctionCreateTransaction, AdminAuctionSummary, AdminCreateAuctionCommand,
};
use auction_application::auction::AuctionPolicyTemplate;
use auction_application::core::CompetitionTransactionError;
use auction_application::settlement::SettlementAuctionSnapshot;
use auction_domain::deterministic_uuid;
use auction_time::Timestamp;
use jiff::civil::Date;
use jiff_sqlx::ToSqlx;
use serde_json::json;
use sqlx::Row;
use uuid::Uuid;

use crate::database::auction::competition::PostgresCompetitionTransaction;
use crate::database::auction::competition::mapping::invalid_state;
use crate::database::auction::competition::mapping::map_sql_error;
use crate::database::audit_record::{AuditRow, AuditTime, insert_audit};
use crate::database::realtime::SequencedEvent;
use crate::database::realtime::append_sequenced_event;
use crate::database::realtime::auction_created_payload;

#[expect(
    clippy::manual_async_fn,
    reason = "端口方法以 impl Future + Send 声明；实现保持同一签名，让 Send 约束在实现处可见"
)]
impl AdminAuctionCreateTransaction for PostgresCompetitionTransaction {
    fn lock_admin_auction_creation(
        &mut self,
        world_id: &str,
    ) -> impl Future<Output = Result<(), CompetitionTransactionError>> + Send {
        async move {
            // 先完成原 world → intake target 锁前缀，应用层再读取数据库时间校验预览窗口。
            let transaction = self.transaction_mut();
            let world_enabled = sqlx::query_scalar::<_, bool>(
                "SELECT enabled FROM public.worlds WHERE id = $1 FOR UPDATE",
            )
            .bind(world_id)
            .fetch_optional(&mut **transaction)
            .await
            .map_err(map_sql_error)?;
            let Some(world_enabled) = world_enabled else {
                return Err(CompetitionTransactionError::NotFound);
            };
            if !world_enabled {
                return Err(CompetitionTransactionError::Conflict);
            }
            let existing_target = sqlx::query_scalar::<_, Uuid>(
                "SELECT auction_id FROM public.auction_intake_targets WHERE world_id = $1 FOR UPDATE",
            )
            .bind(world_id)
            .fetch_optional(&mut **transaction)
            .await
            .map_err(map_sql_error)?;
            if existing_target.is_some() {
                return Err(CompetitionTransactionError::Conflict);
            }
            Ok(())
        }
    }

    fn create_admin_auction(
        &mut self,
        command: AdminCreateAuctionCommand,
        title: String,
        policy: AuctionPolicyTemplate,
        created_at: Timestamp,
        local_week: Date,
    ) -> impl Future<Output = Result<AdminAuctionSummary, CompetitionTransactionError>> + Send {
        async move {
            create_admin_auction_inner(self, &command, &title, &policy, created_at, local_week)
                .await
        }
    }

    fn append_admin_auction_created_record(
        &mut self,
        command: AdminCreateAuctionCommand,
        result: AdminAuctionSummary,
    ) -> impl Future<Output = Result<(), CompetitionTransactionError>> + Send {
        async move { append_admin_auction_created_record_inner(self, &command, &result).await }
    }
}

async fn create_admin_auction_inner(
    transaction: &mut PostgresCompetitionTransaction,
    command: &AdminCreateAuctionCommand,
    title: &str,
    policy: &AuctionPolicyTemplate,
    created_at: Timestamp,
    local_week: Date,
) -> Result<AdminAuctionSummary, CompetitionTransactionError> {
    let rules = policy
        .auction_rules()
        .map_err(|error| invalid_state(&format!("拍卖策略规则无效：{error}")))?;
    let policy_snapshot = policy.snapshot(command.scheduled_end_at);
    let row = sqlx::query(
        r#"INSERT INTO public.auctions
                (id, world_id, sequence, title, status, preview_scheduled_at,
                 scheduled_open_at, default_start_price, soft_close_window_seconds,
                 soft_close_extension_seconds, cancel_cutoff_seconds,
                 proxy_slow_interval_seconds, policy_snapshot, created_at, updated_at)
             VALUES ($1, $2, $3, $4, 'draft', $5, $6, $7, $8, $9, $10, $11, $12, $13, $13)
             RETURNING state_version, created_at, updated_at"#,
    )
    .bind(command.auction_id.as_uuid())
    .bind(&command.world_id)
    .bind(command.sequence)
    .bind(title)
    .bind(command.preview_scheduled_at)
    .bind(command.scheduled_open_at)
    .bind(rules.default_start_price.value())
    .bind(rules.soft_close_window.num_seconds())
    .bind(rules.soft_close_extension.num_seconds())
    .bind(rules.cancel_cutoff.num_seconds())
    .bind(rules.proxy_slow_interval.num_seconds())
    .bind(policy_snapshot)
    .bind(created_at)
    .fetch_one(&mut **transaction.transaction_mut())
    .await
    .map_err(map_sql_error)?;
    let state_version: i64 = row.try_get("state_version").map_err(map_sql_error)?;
    if state_version <= 0 {
        return Err(invalid_state("后台拍卖创建返回的状态版本无效"));
    }
    let created_at: Timestamp = row.try_get("created_at").map_err(map_sql_error)?;
    let updated_at: Timestamp = row.try_get("updated_at").map_err(map_sql_error)?;

    {
        let transaction = transaction.transaction_mut();
        sqlx::query(
            "INSERT INTO public.auction_intake_targets
                (world_id, auction_id, target_status, state_version, updated_at)
             VALUES ($1, $2, 'draft', $3, $4)",
        )
        .bind(&command.world_id)
        .bind(command.auction_id.as_uuid())
        .bind(state_version)
        .bind(updated_at)
        .execute(&mut **transaction)
        .await
        .map_err(map_sql_error)?;
        let round_id = deterministic_uuid(command.command_id, "scheduled-round", 1);
        // 该周已有过常规周轮次（含已取消的 missed 行）时，按周派生的 Preview/Open 命令 ID 已被占用：
        // 写入 phase_command_key（本轮次 ID 文本）让阶段命令改由它派生（不变量 1）；该周的第一个轮次
        // 保持 NULL。同周已有 active 轮次时由 active 部分唯一索引拒绝，映射为冲突。
        sqlx::query(
            "INSERT INTO public.scheduled_rounds
                (id, world_id, local_week, auction_id, status, preview_due_at,
                 open_due_at, scheduled_end_at, create_command_id, created_at, updated_at,
                 phase_command_key)
             VALUES ($1, $2, $3, $4, 'active', $5, $6, $7, $8, $9, $9,
                     CASE WHEN EXISTS(
                         SELECT 1 FROM public.scheduled_rounds AS used
                         WHERE used.world_id = $2 AND used.local_week = $3
                           AND used.slot_key IS NULL
                     ) THEN $1::uuid::text END)",
        )
        .bind(round_id)
        .bind(&command.world_id)
        .bind(local_week.to_sqlx())
        .bind(command.auction_id.as_uuid())
        .bind(command.preview_scheduled_at)
        .bind(command.scheduled_open_at)
        .bind(command.scheduled_end_at)
        .bind(command.command_id.as_uuid())
        .bind(created_at)
        .execute(&mut **transaction)
        .await
        .map_err(map_sql_error)?;
    }

    // 创建拍卖（`POST /api/v1/admin/auctions`）把计划结束时间冻结在 policy_snapshot，拍卖生命周期列
    // 在真正开放前保持空值。
    let result = AdminAuctionSummary {
        auction: SettlementAuctionSnapshot {
            id: command.auction_id,
            world_id: command.world_id.clone(),
            sequence: command.sequence,
            status: "draft".to_owned(),
            preview_scheduled_at: command.preview_scheduled_at,
            scheduled_open_at: command.scheduled_open_at,
            preview_opened_at: None,
            preview_manual_open: false,
            preview_revision: 0,
            opened_at: None,
            final_phase_at: None,
            settled_at: None,
            cancelled_at: None,
            cancelled_reason: None,
            cancelled_by: None,
            state_version,
            scheduled_end_at: None,
            effective_end_at: None,
            created_at,
            updated_at,
        },
        scheduled_ends_at: Some(command.scheduled_end_at),
        lot_count: 0,
    };
    if !result.validate() {
        return Err(invalid_state("后台拍卖创建结果不满足生命周期不变量"));
    }
    Ok(result)
}

async fn append_admin_auction_created_record_inner(
    transaction: &mut PostgresCompetitionTransaction,
    command: &AdminCreateAuctionCommand,
    result: &AdminAuctionSummary,
) -> Result<(), CompetitionTransactionError> {
    let metadata = json!({
        "command_id": command.command_id.as_uuid(),
        "auction_id": result.auction.id.as_uuid(),
        "world_id": result.auction.world_id,
        "sequence": result.auction.sequence,
        "state_version": result.auction.state_version,
    });
    let stream_key = format!("auction:{}", result.auction.id.as_uuid());
    let transaction = transaction.transaction_mut();
    insert_audit(
        transaction,
        AuditRow {
            id: Uuid::new_v4(),
            occurred_at: AuditTime::TransactionDefault,
            actor_type: "admin",
            actor_id: &command.actor_id,
            action: "auction.create",
            entity_type: "auction",
            entity_id: &result.auction.id.as_uuid().to_string(),
            result: "success",
            request_id: command.request_id.as_deref(),
            source: "admin",
            metadata,
        },
    )
    .await
    .map_err(map_sql_error)?;

    append_sequenced_event(
        transaction,
        SequencedEvent {
            event_id: Uuid::new_v4(),
            stream_key: &stream_key,
            kind: "auction.created",
            schema_version: 1,
            payload: auction_created_payload(
                result.auction.id.as_uuid(),
                &result.auction.world_id,
                result.auction.sequence,
                result.auction.state_version,
            ),
            state_version: result.auction.state_version,
            origin_command_id: Some(command.command_id.as_uuid()),
            created_at: None,
        },
    )
    .await
    .map_err(map_sql_error)?;

    Ok(())
}
