//! Public 实时事件回放端口。
//! 这里定义事件信封、游标和页面边界，不暴露数据库行、SQL 类型或连接细节。事件注册表
//! 也在应用边界校验，存储适配器遇到未知 schema 时必须要求客户端回读权威快照。

use auction_time::Timestamp;
use serde_json::{Map, Value};
use uuid::{Uuid, Variant};

use crate::ports::core::ApplicationFuture;

/// Public 事件回放允许的最大页大小。
pub const MAX_PUBLIC_EVENT_PAGE_SIZE: i64 = 200;

/// 浏览器 JSON number 能无损表达的最大整数；公开事件不能把 i64 精度损失留给客户端处理。
const MAX_PUBLIC_SAFE_INTEGER: i64 = 9_007_199_254_740_991;

/// Go `time.Time{}` 的 UTC Unix 秒；不能把合法 Unix epoch（0 秒）误判成旧版零时间。
const GO_ZERO_TIME_UNIX_SECONDS: i64 = -62_135_596_800;

/// Public 事件回放查询；公开回放只有单拍卖流，必须指明拍卖。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublicRealtimeRequest {
    pub auction_id: Uuid,
    pub after: i64,
    pub page_size: i64,
}

impl PublicRealtimeRequest {
    /// 在应用端口边界拒绝负游标、超出公开 JSON 安全整数的游标、空拍卖标识和无界页大小。
    pub fn validate(&self) -> Result<(), &'static str> {
        if self.auction_id.is_nil()
            || self.after < 0
            || self.after > MAX_PUBLIC_SAFE_INTEGER
            || self.page_size < 1
            || self.page_size > MAX_PUBLIC_EVENT_PAGE_SIZE
        {
            return Err("实时事件回放参数无效");
        }
        Ok(())
    }
}

/// 已通过注册表校验的公开实时事件信封。
#[derive(Debug, Clone, PartialEq)]
pub struct PublicRealtimeEvent {
    pub event_id: Uuid,
    pub stream_key: String,
    pub stream_sequence: i64,
    pub kind: String,
    pub schema_version: i32,
    pub payload: Value,
    pub created_at: Timestamp,
}

impl PublicRealtimeEvent {
    /// 校验公开事件的标识、流名和注册表字段集合。
    /// 事件负载必须是精确字段集合。这样旧事件、数据库误写字段或未完成迁移的内部事件
    /// 不会被 HTTP 层当作可安全消费的公共消息直接转发。
    pub fn validate(&self) -> Result<(), &'static str> {
        if !valid_public_uuid(self.event_id)
            || !positive_integer(self.stream_sequence)
            || self.stream_key.trim().is_empty()
            || self.kind.trim().is_empty()
            || self.schema_version <= 0
            || !valid_created_at(&self.created_at)
        {
            return Err("实时事件信封无效");
        }
        let Some(stream_auction_id) = stream_auction_id(&self.stream_key) else {
            return Err("实时事件流名无效");
        };

        let Some(fields) = registry(&self.kind, self.schema_version) else {
            return Err("实时事件 schema 未注册");
        };
        let Some(object) = self.payload.as_object() else {
            return Err("实时事件负载必须是对象");
        };
        if object.len() != fields.len()
            || fields.iter().any(|(name, _)| object.get(*name).is_none_or(Value::is_null))
        {
            return Err("实时事件负载字段不符合注册表");
        }
        // 旧版 codec 在公开投影前同时校验 JSON 类型、范围与闭集。这里恢复同一防火墙，
        // 避免损坏的持久事件先进入 HTTP、WebSocket 或 relay，再依赖某个浏览器兜底拒绝。
        if !fields.iter().all(|(name, field)| field.accepts(object.get(*name)))
            || !consistent_payload(&self.kind, self.schema_version, object)
        {
            return Err("实时事件负载值不符合注册表");
        }
        let Some(payload_auction_id) = object.get("auction_id").and_then(Value::as_str) else {
            return Err("实时事件负载与拍卖流不匹配");
        };
        if stream_auction_id != payload_auction_id {
            return Err("实时事件负载与拍卖流不匹配");
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct PublicRealtimePage {
    pub events: Vec<PublicRealtimeEvent>,
    pub next_after: i64,
    pub has_more: bool,
    pub refetch_required: bool,
}

pub trait PublicRealtimeReader: Send + Sync {
    fn list_public_events(
        &self,
        request: PublicRealtimeRequest,
    ) -> ApplicationFuture<'_, Option<PublicRealtimePage>>;
}

/// 公开流只有单拍卖流 `auction:<auction_id>`，返回流名里的规范拍卖标识。其他流名（含迁移
/// 000011 留下、已不再写入的 `auction:discovery`）返回 `None`，调用方按非法流失败关闭。
fn stream_auction_id(stream_key: &str) -> Option<&str> {
    stream_key.strip_prefix("auction:").filter(|auction_id| valid_public_uuid_string(auction_id))
}

/// 公开负载字段的取值类别。
#[derive(Clone, Copy)]
enum Field {
    Uuid,
    World,
    Time,
    Positive,
    NonNegative,
    Bool,
    Mechanism,
}

impl Field {
    fn accepts(self, value: Option<&Value>) -> bool {
        match self {
            Self::Uuid => valid_uuid_value(value),
            Self::World => valid_world(value),
            Self::Time => valid_time(value),
            Self::Positive => positive_value(value),
            Self::NonNegative => nonnegative_value(value),
            Self::Bool => value.is_some_and(Value::is_boolean),
            Self::Mechanism => {
                matches!(value.and_then(Value::as_str), Some("ordinary" | "proxy"))
            }
        }
    }
}

/// 公开事件注册表：每个 (kind, schema_version) 的精确字段集合与取值类别。
fn registry(kind: &str, schema_version: i32) -> Option<&'static [(&'static str, Field)]> {
    use Field::{Bool, Mechanism, NonNegative, Positive, Time, Uuid, World};
    match (kind, schema_version) {
        ("auction.created", 1) => Some(&[
            ("auction_id", Uuid),
            ("world_id", World),
            ("sequence", Positive),
            ("state_version", Positive),
        ]),
        ("auction.preview_updated", 1) => Some(&[
            ("auction_id", Uuid),
            ("preview_revision", NonNegative),
            ("item_count", NonNegative),
            ("manual_open", Bool),
            ("state_version", Positive),
        ]),
        ("preview_catalog_changed", 1) => {
            Some(&[("world", World), ("auction_id", Uuid), ("preview_revision", Positive)])
        }
        ("auction.opened", 1) => Some(&[
            ("auction_id", Uuid),
            ("world_id", World),
            ("state_version", Positive),
            ("preview_revision", Positive),
        ]),
        ("auction.schedule_updated", 1) => Some(&[
            ("auction_id", Uuid),
            ("world_id", World),
            ("scheduled_end_at", Time),
            ("state_version", Positive),
        ]),
        ("auction.final_phase_entered", 1)
        | ("auction.early_settlement_requested", 1)
        | ("auction.cancelled", 1)
        | ("auction.settling", 1) => Some(&[("auction_id", Uuid), ("state_version", Positive)]),
        ("auction.settled", 1) => Some(&[
            ("auction_id", Uuid),
            ("sold_count", NonNegative),
            ("unsold_count", NonNegative),
            ("state_version", Positive),
        ]),
        ("auction.settled", 2) => Some(&[
            ("auction_id", Uuid),
            ("state_version", Positive),
            ("policy_version", NonNegative),
            ("sold_count", NonNegative),
            ("unsold_count", NonNegative),
            ("obligation_count", Positive),
        ]),
        ("lot.bid_accepted", 2) => Some(&[
            ("auction_id", Uuid),
            ("lot_id", Uuid),
            ("bid_id", Uuid),
            ("amount", Positive),
            ("effective_end", Time),
            ("state_version", Positive),
            ("fact_index", Positive),
            ("mechanism", Mechanism),
        ]),
        _ => None,
    }
}

/// 跨字段约束：第二版结算事件至少结清一件（两项计数之和为正且不溢出）。
fn consistent_payload(kind: &str, schema_version: i32, payload: &Map<String, Value>) -> bool {
    if (kind, schema_version) != ("auction.settled", 2) {
        return true;
    }
    integer_value(payload.get("sold_count"))
        .zip(integer_value(payload.get("unsold_count")))
        .and_then(|(sold, unsold)| sold.checked_add(unsold))
        .is_some_and(|total| total > 0)
}

fn integer_value(value: Option<&Value>) -> Option<i64> {
    value
        .and_then(Value::as_i64)
        .filter(|value| (-MAX_PUBLIC_SAFE_INTEGER..=MAX_PUBLIC_SAFE_INTEGER).contains(value))
}

fn positive_integer(value: i64) -> bool {
    (1..=MAX_PUBLIC_SAFE_INTEGER).contains(&value)
}

fn positive_value(value: Option<&Value>) -> bool {
    integer_value(value).is_some_and(positive_integer)
}

fn nonnegative_value(value: Option<&Value>) -> bool {
    integer_value(value).is_some_and(|value| value >= 0)
}

fn valid_public_uuid(value: Uuid) -> bool {
    !value.is_nil()
        && (1..=5).contains(&value.get_version_num())
        && value.get_variant() == Variant::RFC4122
}

fn valid_public_uuid_string(value: &str) -> bool {
    Uuid::parse_str(value).is_ok_and(|uuid| {
        let mut buffer = Uuid::encode_buffer();
        uuid.hyphenated().encode_lower(&mut buffer) == value && valid_public_uuid(uuid)
    })
}

fn valid_uuid_value(value: Option<&Value>) -> bool {
    value.and_then(Value::as_str).is_some_and(valid_public_uuid_string)
}

fn valid_world(value: Option<&Value>) -> bool {
    value.and_then(Value::as_str).is_some_and(|value| {
        !value.is_empty()
            && value.len() <= 64
            && value == value.trim()
            && value.bytes().all(|byte| {
                byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'_' | b'-')
            })
    })
}

fn valid_time(value: Option<&Value>) -> bool {
    value
        .and_then(Value::as_str)
        .is_some_and(|value| !value.is_empty() && Timestamp::parse_from_rfc3339(value).is_ok())
}

fn valid_created_at(value: &Timestamp) -> bool {
    value.timestamp() != GO_ZERO_TIME_UNIX_SECONDS || value.timestamp_subsec_nanos() != 0
}

#[cfg(test)]
mod tests {
    use auction_time::Timestamp;
    use serde_json::json;
    use uuid::Uuid;

    use super::{PublicRealtimeEvent, PublicRealtimeRequest};

    fn created_event(stream_key: &str, auction_id: Uuid) -> PublicRealtimeEvent {
        PublicRealtimeEvent {
            event_id: Uuid::new_v4(),
            stream_key: stream_key.to_owned(),
            stream_sequence: 1,
            kind: "auction.created".to_owned(),
            schema_version: 1,
            payload: json!({
                "auction_id": auction_id,
                "world_id": "main",
                "sequence": 3,
                "state_version": 1,
            }),
            created_at: Timestamp::now(),
        }
    }

    #[test]
    fn only_single_auction_streams_are_public() {
        let auction_id =
            Uuid::parse_str("1f0c0000-0000-4000-8000-00000000abcd").expect("固定拍卖标识");
        let stream_key = format!("auction:{auction_id}");
        assert_eq!(created_event(&stream_key, auction_id).validate(), Ok(()));
        // 历史发现流即使种类与负载都合法也失败关闭；`discovery` 不会被当成拍卖标识去比对负载。
        let upper = format!("auction:{}", auction_id.to_string().to_ascii_uppercase());
        for stream_key in ["auction:discovery", "auction:", "discovery", upper.as_str()] {
            assert_eq!(
                created_event(stream_key, auction_id).validate(),
                Err("实时事件流名无效"),
                "stream_key={stream_key}"
            );
        }
        let other_stream = format!("auction:{}", Uuid::new_v4());
        assert_eq!(
            created_event(&other_stream, auction_id).validate(),
            Err("实时事件负载与拍卖流不匹配")
        );
    }

    #[test]
    fn registry_checks_value_classes_and_settled_totals() {
        let auction_id = Uuid::new_v4();
        let stream_key = format!("auction:{auction_id}");
        let settled = |sold: i64, unsold: i64| {
            let mut event = created_event(&stream_key, auction_id);
            event.kind = "auction.settled".to_owned();
            event.schema_version = 2;
            event.payload = json!({
                "auction_id": auction_id,
                "state_version": 1,
                "policy_version": 0,
                "sold_count": sold,
                "unsold_count": unsold,
                "obligation_count": 1,
            });
            event.validate()
        };
        assert_eq!(settled(1, 0), Ok(()));
        assert_eq!(settled(0, 0), Err("实时事件负载值不符合注册表"));
        assert_eq!(settled(-1, 2), Err("实时事件负载值不符合注册表"));
    }

    #[test]
    fn replay_request_requires_a_concrete_auction() {
        let request = |auction_id| PublicRealtimeRequest { auction_id, after: 0, page_size: 1 };
        assert!(request(Uuid::nil()).validate().is_err());
        assert_eq!(request(Uuid::new_v4()).validate(), Ok(()));
    }
}
