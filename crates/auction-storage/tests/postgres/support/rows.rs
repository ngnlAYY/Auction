//! auctions、equipment、lots 与 auction_commands 的种子行。
//!
//! 只有取值为 `Some` 的可选字段进入 INSERT 列清单，其余列不出现在语句里、保持表缺省值
//! （不写显式 NULL）。需要 SQL 表达式取值或更多列的种子仍在用例里手写语句。

use std::future::Future;
use std::panic::Location;

use auction_time::Timestamp;
use serde_json::Value;
use sqlx::postgres::PgArguments;
use sqlx::{Arguments, AssertSqlSafe, Encode, Executor, Postgres, Type};
use uuid::Uuid;

/// 一行场次。[`AuctionRow::new`] 让公示与开场同时、有效结束即计划结束。
pub struct AuctionRow<'a> {
    pub id: Uuid,
    pub world: &'a str,
    pub sequence: i64,
    pub title: &'a str,
    pub status: &'a str,
    pub scheduled_open_at: Timestamp,
    pub preview_scheduled_at: Timestamp,
    pub scheduled_end_at: Timestamp,
    pub effective_end_at: Option<Timestamp>,
    pub preview_opened_at: Option<Timestamp>,
    pub opened_at: Option<Timestamp>,
    pub intake_opens_at: Option<Timestamp>,
    pub settled_at: Option<Timestamp>,
    pub policy: &'a Value,
}

impl<'a> AuctionRow<'a> {
    /// `window` 是（计划开场，计划结束）。
    pub fn new(
        id: Uuid,
        world: &'a str,
        sequence: i64,
        title: &'a str,
        status: &'a str,
        window: (Timestamp, Timestamp),
        policy: &'a Value,
    ) -> Self {
        let (open, end) = window;
        Self {
            id,
            world,
            sequence,
            title,
            status,
            scheduled_open_at: open,
            preview_scheduled_at: open,
            scheduled_end_at: end,
            effective_end_at: Some(end),
            preview_opened_at: None,
            opened_at: None,
            intake_opens_at: None,
            settled_at: None,
            policy,
        }
    }

    /// 公示与开场都已按计划开场时刻发生。
    pub fn opened(mut self) -> Self {
        self.preview_opened_at = Some(self.scheduled_open_at);
        self.opened_at = Some(self.scheduled_open_at);
        self
    }

    /// 写入本行；失败时带调用点与说明 panic。
    #[track_caller]
    pub fn insert<'e, 'c: 'e, E>(self, executor: E, msg: &'e str) -> impl Future<Output = ()> + 'e
    where
        E: 'e + Executor<'c, Database = Postgres>,
    {
        Insert::default()
            .col("id", self.id)
            .col("world_id", self.world)
            .col("sequence", self.sequence)
            .col("title", self.title)
            .col("status", self.status)
            .col("scheduled_open_at", self.scheduled_open_at)
            .col("preview_scheduled_at", self.preview_scheduled_at)
            .col("scheduled_end_at", self.scheduled_end_at)
            .opt("effective_end_at", self.effective_end_at)
            .opt("preview_opened_at", self.preview_opened_at)
            .opt("opened_at", self.opened_at)
            .opt("intake_opens_at", self.intake_opens_at)
            .opt("settled_at", self.settled_at)
            .col("policy_snapshot", self.policy)
            .into_table("auctions")
            .run(executor, msg, Location::caller())
    }
}

/// 一行装备；`attributes` 缺省时取表缺省的空对象。
pub struct EquipmentRow<'a> {
    pub id: Uuid,
    pub world: &'a str,
    pub external_id: &'a str,
    pub name: &'a str,
    pub category: &'a str,
    pub attributes: Option<&'a Value>,
    pub collected_at: Timestamp,
}

impl<'a> EquipmentRow<'a> {
    pub fn new(
        id: Uuid,
        world: &'a str,
        external_id: &'a str,
        name: &'a str,
        category: &'a str,
        collected_at: Timestamp,
    ) -> Self {
        Self { id, world, external_id, name, category, attributes: None, collected_at }
    }

    /// 写入本行；失败时带调用点与说明 panic。
    #[track_caller]
    pub fn insert<'e, 'c: 'e, E>(self, executor: E, msg: &'e str) -> impl Future<Output = ()> + 'e
    where
        E: 'e + Executor<'c, Database = Postgres>,
    {
        Insert::default()
            .col("id", self.id)
            .col("world_id", self.world)
            .col("external_equipment_id", self.external_id)
            .col("name", self.name)
            .col("category", self.category)
            .opt("attributes", self.attributes)
            .col("collected_at", self.collected_at)
            .into_table("equipment")
            .run(executor, msg, Location::caller())
    }
}

/// 一行 lot。
pub struct LotRow<'a> {
    pub id: Uuid,
    pub auction_id: Uuid,
    pub equipment_id: Uuid,
    pub lot_number: i32,
    pub status: &'a str,
    pub start_price: i64,
    pub category_key: &'a str,
    pub category_number: i32,
    pub current_price: Option<i64>,
    pub leader_user_id: Option<Uuid>,
    pub effective_end_at: Option<Timestamp>,
    pub submission_id: Option<Uuid>,
    /// 同时写 `created_at` 与 `updated_at`。
    pub created_at: Option<Timestamp>,
}

impl<'a> LotRow<'a> {
    /// `category` 是（类别键，类别内编号）。
    pub fn new(
        id: Uuid,
        auction_id: Uuid,
        equipment_id: Uuid,
        lot_number: i32,
        status: &'a str,
        start_price: i64,
        category: (&'a str, i32),
    ) -> Self {
        let (category_key, category_number) = category;
        Self {
            id,
            auction_id,
            equipment_id,
            lot_number,
            status,
            start_price,
            category_key,
            category_number,
            current_price: None,
            leader_user_id: None,
            effective_end_at: None,
            submission_id: None,
            created_at: None,
        }
    }

    /// 写入本行；失败时带调用点与说明 panic。
    #[track_caller]
    pub fn insert<'e, 'c: 'e, E>(self, executor: E, msg: &'e str) -> impl Future<Output = ()> + 'e
    where
        E: 'e + Executor<'c, Database = Postgres>,
    {
        Insert::default()
            .col("id", self.id)
            .col("auction_id", self.auction_id)
            .col("equipment_id", self.equipment_id)
            .col("lot_number", self.lot_number)
            .col("status", self.status)
            .col("start_price", self.start_price)
            .col("category_key", self.category_key)
            .col("category_number", self.category_number)
            .opt("current_price", self.current_price)
            .opt("leader_user_id", self.leader_user_id)
            .opt("effective_end_at", self.effective_end_at)
            .opt("submission_id", self.submission_id)
            .opt("created_at", self.created_at)
            .opt("updated_at", self.created_at)
            .into_table("lots")
            .run(executor, msg, Location::caller())
    }
}

/// 一条已接受（`result_code = 'accepted'`）的命令账本行。
pub struct CommandRow<'a> {
    pub command_id: Uuid,
    pub kind: &'a str,
    pub aggregate_id: Uuid,
    pub request_hash: &'a [u8],
}

impl CommandRow<'_> {
    /// 写入本行；失败时带调用点与说明 panic。
    #[track_caller]
    pub fn insert<'e, 'c: 'e, E>(self, executor: E, msg: &'e str) -> impl Future<Output = ()> + 'e
    where
        E: 'e + Executor<'c, Database = Postgres>,
    {
        Insert::default()
            .col("command_id", self.command_id)
            .col("command_kind", self.kind)
            .col("aggregate_id", self.aggregate_id)
            .col("request_hash", self.request_hash)
            .col("result_code", "accepted")
            .into_table("auction_commands")
            .run(executor, msg, Location::caller())
    }
}

/// 逐列组装的 INSERT。值在加入时即完成编码，返回的 future 不借用种子行。
#[derive(Default)]
struct Insert {
    table: &'static str,
    columns: Vec<&'static str>,
    values: PgArguments,
}

impl Insert {
    fn col<'t, T: Encode<'t, Postgres> + Type<Postgres>>(
        mut self,
        column: &'static str,
        value: T,
    ) -> Self {
        self.columns.push(column);
        self.values.add(value).expect("编码种子值");
        self
    }

    /// `None` 时该列不进入语句。
    fn opt<'t, T: Encode<'t, Postgres> + Type<Postgres>>(
        self,
        column: &'static str,
        value: Option<T>,
    ) -> Self {
        match value {
            Some(value) => self.col(column, value),
            None => self,
        }
    }

    fn into_table(mut self, table: &'static str) -> Self {
        self.table = table;
        self
    }

    async fn run<'e, 'c: 'e, E>(
        self,
        executor: E,
        msg: &'e str,
        location: &'static Location<'static>,
    ) where
        E: 'e + Executor<'c, Database = Postgres>,
    {
        let placeholders: Vec<String> =
            (1..=self.columns.len()).map(|index| format!("${index}")).collect();
        let sql = format!(
            "INSERT INTO public.{} ({}) VALUES ({})",
            self.table,
            self.columns.join(", "),
            placeholders.join(", ")
        );
        // 表名与列名只来自本文件的字面量，取值全部走绑定参数。
        if let Err(error) =
            sqlx::query_with(AssertSqlSafe(sql), self.values).execute(executor).await
        {
            panic!("{location}：{msg}：{error}");
        }
    }
}
