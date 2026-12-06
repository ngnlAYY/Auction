//! 个人寄售 MoogleMail 互动通知偏好的读取与更新 DTO。

use uuid::Uuid;

use crate::dto::public::consignment::wire::json_object;
use crate::dto::public::consignment::wire_v2::{
    command_uuid, positive_version, serialize_positive_version,
};
use crate::dto::public::consignment::write::write_object;

json_object! {
    ()
    /// 个人寄售 MM 互动通知偏好；是否实际外发仍受管理员全局开关 `global_enabled` 门控。
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct ConsignmentNotificationPreferenceResponse {
        pub global_enabled: bool,
        pub offers: bool,
        pub comments: bool,
        pub sales: bool,
        #[serde(
            deserialize_with = "positive_version",
            serialize_with = "serialize_positive_version"
        )]
        pub version: i64,
    }
}

write_object! {
    /// 更新个人寄售 MM 通知偏好（乐观锁版本与三类开关全部必填）。
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct UpdateConsignmentNotificationPreferenceRequest {
        pub command_id: Uuid => ("command_uuid", "必须为规范小写的非零 UUIDv4"),
        pub expected_version: i64 => ("positive_version", "必须为正的安全 JSON 整数"),
        pub offers: bool => ("serde::Deserialize::deserialize", "必须为布尔值"),
        pub comments: bool => ("serde::Deserialize::deserialize", "必须为布尔值"),
        pub sales: bool => ("serde::Deserialize::deserialize", "必须为布尔值"),
    }
}
