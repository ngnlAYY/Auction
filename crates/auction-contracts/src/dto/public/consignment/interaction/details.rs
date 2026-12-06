//! 编辑挂单公开备注与允许砍价开关的请求与回执 DTO。

use uuid::Uuid;

use crate::deserialize_required_option;
use crate::dto::public::consignment::listing_v2::ListingStateV2;
use crate::dto::public::consignment::scalar::ListingVersion;
use crate::dto::public::consignment::wire::{
    checked_multiline_text, json_object, optional_string, uuid,
};
use crate::dto::public::consignment::wire_v2::{command_uuid, string_enum};
use crate::dto::public::consignment::write::write_object;

write_object! {
    /// 编辑挂单公开备注与允许砍价开关。
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct UpdateListingDetailsRequest {
        pub command_id: Uuid => ("command_uuid", "必须为规范小写的非零 UUIDv4"),
        pub expected_version: ListingVersion => ("serde::Deserialize::deserialize", "必须为正的安全 JSON 整数"),
        pub allow_offers: bool => ("serde::Deserialize::deserialize", "必须为布尔值"),
    }
    optional {
        pub note: Option<String> => ("optional_string", "必须为字符串或 null"),
    }
}

string_enum! {
    /// 编辑挂单详情操作码。
    pub enum UpdateDetailsOperationDto {
        /// 编辑详情。
        UpdateDetails => "update_details",
    }
}

string_enum! {
    /// 编辑挂单详情处置结果。
    pub enum UpdateDetailsDispositionDto {
        /// 详情已更新。
        DetailsUpdated => "details_updated",
        /// 与当前值一致未变更。
        Unchanged => "unchanged",
    }
}

json_object! {
    ()
    /// 编辑挂单详情成功回执。
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct UpdateListingDetailsResponse {
        pub schema_version: u16,
        pub operation: UpdateDetailsOperationDto,
        pub disposition: UpdateDetailsDispositionDto,
        #[serde(deserialize_with = "uuid")]
        pub command_id: Uuid,
        #[serde(deserialize_with = "uuid")]
        pub listing_id: Uuid,
        pub listing_version: ListingVersion,
        pub state: ListingStateV2,
        pub changed: bool,
        #[serde(deserialize_with = "deserialize_required_option")]
        pub note: Option<String>,
        pub allow_offers: bool,
    } => validate
}

impl UpdateListingDetailsResponse {
    fn validate(&self) -> Result<(), &'static str> {
        if self.schema_version != 2 || self.command_id.is_nil() || self.listing_id.is_nil() {
            return Err("详情回执头或标识无效");
        }
        let matches = match self.disposition {
            UpdateDetailsDispositionDto::DetailsUpdated => self.changed,
            UpdateDetailsDispositionDto::Unchanged => !self.changed,
        };
        if !matches {
            return Err("详情回执的处置与变更标志不一致");
        }
        if let Some(note) = &self.note {
            checked_multiline_text::<500>(note)?;
        }
        Ok(())
    }
}
