//! 纯现金 Take 的独立证明分支：冻结清单没有附件、只有 Credits 时按金额回执出具未签收证明。
//!
//! 保护不变量 4、6：证明只认服务器追加的唯一一条 `Removed attachment: N Credits` 回执，金额与冻结
//! 清单精确相等，且领取后页面的 Credits 与 COD 归零；格式漂移、金额不等、回执重复或清单既无附件
//! 也无 Credits 都不产生证明，由调用方按“已发出、待证”处理，绝不重发。
//!
//! 本分支没有真实成对样本，验证器版本保持未签收：消费端只采信签收列表里的版本，未签收证明在
//! 消费事务里保留核对、不落任何行。

use auction_domain::consignment::RemovedMarker;

use crate::clients::mooglemail::parser::{
    FrozenMailManifest, TakeReceiptObservation, parse_canonical_credits,
};

/// 纯现金 Take 证明的验证器版本；未签收，不在任何签收列表里。
pub const CONSIGNMENT_CASH_TAKE_VALIDATOR_VERSION: &str = "mooglemail-consignment-cash-take-v1";

/// 现金回执金额行的固定后缀。
const CREDITS_SUFFIX: &str = " Credits";

/// 冻结清单是否属于纯现金形状：没有附件、Credits 为正、没有 COD。
///
/// 带 COD 的现金信领取时由 Bot 付款，不属于本分支；附件与 Credits 同时为空的清单没有可证明的
/// 资产，同样不成立。
pub(super) fn cash_only_manifest(frozen: &FrozenMailManifest) -> bool {
    frozen.attachments.is_empty() && frozen.credits > 0 && frozen.cod == 0
}

/// Take 回执是否精确证明冻结的 Credits 已被整笔领取。
///
/// 页面侧条件与装备 Take 同强度（身份与正文前缀不变、资产已空且不可再取、Credits 与 COD 归零、
/// 没有 COD 付款回执）；回执侧要求恰有一条金额行且金额等于冻结值。
pub(super) fn cash_take_proven(
    frozen: &FrozenMailManifest,
    receipt: &TakeReceiptObservation,
) -> bool {
    if !cash_only_manifest(frozen) {
        return false;
    }
    let [marker] = receipt.markers.as_slice() else {
        return false;
    };
    receipt.identity_body_matches
        && receipt.assets_empty
        && receipt.assets_unavailable
        && receipt.credits == 0
        && receipt.cod == 0
        && receipt.receipt_direction_matches
        && cash_marker_amount(marker) == Some(frozen.credits)
}

/// 金额行 `N Credits` 的金额；带 EID 前缀、非规范千分位或零金额都不是现金回执。
fn cash_marker_amount(marker: &RemovedMarker) -> Option<u64> {
    if marker.canonical_eid.is_some() {
        return None;
    }
    let amount = marker.name.strip_suffix(CREDITS_SUFFIX).and_then(parse_canonical_credits)?;
    u64::try_from(amount).ok().filter(|amount| *amount > 0)
}
