//! MoogleMail delivery payload 的分型校验入口。

use std::borrow::Cow;
use std::collections::BTreeMap;

use uuid::Uuid;

mod consignment;
mod mail;
mod settlement;

pub use consignment::{
    DownstreamDispatchFacts, FirstDispatchFacts, FrozenFirstDispatchContent, RenderedDispatchMail,
    WithdrawalDispatchFacts, render_consignment_send, render_downstream_dispatch,
    render_first_dispatch, render_frozen_dispatch, render_withdrawal_dispatch,
};
pub use mail::decode_consignment_disposition_request;
pub(crate) use mail::{decode_payload, is_notification_origin};
pub(crate) use settlement::{decode_settlement_payload, render_settlement};

/// 非 nil 且为规范小写连字符形式的 UUID 文本。
fn canonical_uuid(value: &str) -> bool {
    Uuid::parse_str(value).ok().is_some_and(|id| !id.is_nil() && id.to_string() == value)
}

/// 规范十进制正整数金额；前导零、符号或溢出一律拒绝。
fn positive_amount(value: &str) -> Option<i64> {
    value.parse::<i64>().ok().filter(|amount| *amount > 0 && amount.to_string() == value)
}

/// 期限只接受规范 UTC 秒精度文本，避免把本地时区或可读日期当成冻结事实。
fn canonical_deadline(value: &str) -> bool {
    auction_time::Timestamp::parse_from_rfc3339(value).ok().is_some_and(|deadline| {
        deadline.to_rfc3339_opts(auction_time::SecondsFormat::Secs, true) == value
    })
}

/// 去掉一个可选键后的变量；没有该键时借用原表，避免每次校验都复制。
fn without_key<'a>(
    variables: &'a BTreeMap<String, String>,
    key: &str,
) -> Cow<'a, BTreeMap<String, String>> {
    if !variables.contains_key(key) {
        return Cow::Borrowed(variables);
    }
    let mut filtered = variables.clone();
    filtered.remove(key);
    Cow::Owned(filtered)
}
