//! 解析中视图共用的安全解析进度。

use auction_time::Timestamp;

use crate::deserialize_required_option;
use crate::dto::public::consignment::states::LookupReason;
use crate::dto::public::consignment::wire::integer;
use crate::dto::public::consignment::wire::json_object;
use crate::dto::public::consignment::wire::optional_timestamp;
use crate::dto::public::consignment::wire::serialize_integer;
use crate::dto::public::consignment::wire::timestamp;

const MAX_LOOKUP_ATTEMPTS: i64 = 6;

json_object! {
    ()
    /// 仅含安全状态的解析进度，不携带工作租约或实例标识。
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct LookupProgress {
        #[serde(
            deserialize_with = "integer::<0, MAX_LOOKUP_ATTEMPTS, _>",
            serialize_with = "serialize_integer::<0, MAX_LOOKUP_ATTEMPTS, _>"
        )]
        pub attempts: i64,
        #[serde(
            deserialize_with = "integer::<MAX_LOOKUP_ATTEMPTS, MAX_LOOKUP_ATTEMPTS, _>",
            serialize_with = "serialize_integer::<MAX_LOOKUP_ATTEMPTS, MAX_LOOKUP_ATTEMPTS, _>"
        )]
        pub max_attempts: i64,
        #[serde(deserialize_with = "optional_timestamp")]
        pub next_attempt_at: Option<Timestamp>,
        #[serde(deserialize_with = "deserialize_required_option")]
        pub last_reason: Option<LookupReason>,
        pub paused: bool,
        #[serde(deserialize_with = "timestamp")]
        pub deadline_at: Timestamp,
    }
}
