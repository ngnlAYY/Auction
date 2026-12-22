//! Admin 值对象共用的时刻校验：按“仅要求可表示”与“另拒绝纪元零点”两种口径分别命名。

use auction_time::Timestamp;

/// 时刻能以纳秒时间戳表示。
pub(super) fn valid_time(value: Timestamp) -> bool {
    value.timestamp_nanos_opt().is_some()
}

/// 时刻可表示且不是纪元零点；零点在场次时刻里意味着缺失值，不得当作真实时刻。
pub(super) fn valid_nonzero_time(value: Timestamp) -> bool {
    value.timestamp_nanos_opt().is_some_and(|nanos| nanos != 0)
}

/// 缺省合法；存在时按 [`valid_nonzero_time`] 校验。
pub(super) fn valid_optional_nonzero_time(value: Option<Timestamp>) -> bool {
    value.is_none_or(valid_nonzero_time)
}
