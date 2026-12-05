//! v2 处分代：正的安全 JSON 整数。

use crate::dto::public::consignment::wire_v2::SAFE_INTEGER_MAX;
use crate::dto::public::consignment::wire_v2::listing_integer;
use crate::dto::public::consignment::wire_v2::positive_version;
use crate::dto::public::consignment::wire_v2::serialize_positive_version;

listing_integer!(
    /// 处分代。解析代与寄售处分代使用同一安全整数区间。
    ListingGeneration,
    1,
    SAFE_INTEGER_MAX,
    positive_version,
    serialize_positive_version
);
