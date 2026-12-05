//! Admin 列表分页信封与健康探针外壳的线形状。

// 集成测试目标只含测试代码，断言直接解包。
#![allow(clippy::unwrap_used, clippy::expect_used)]

use auction_contracts::{
    AdminLotPaginationResponse, AdminPaginationResponse, AdminUserPaginationResponse, ApiResponse,
    HealthLiveData, HealthProbeResponse,
};

const PAGE: &str = r#"{"page":2,"page_size":20,"total":41}"#;

#[test]
fn pagination_rejects_unknown_fields() {
    let extra = r#"{"page":2,"page_size":20,"total":41,"cursor":"next"}"#;
    assert!(serde_json::from_str::<AdminPaginationResponse>(extra).is_err());
}

#[test]
fn pagination_wire_shape_is_unchanged() {
    let lot: AdminLotPaginationResponse =
        serde_json::from_str(PAGE).unwrap_or_else(|error| panic!("分页必须可解码: {error}"));
    let user: AdminUserPaginationResponse =
        serde_json::from_str(PAGE).unwrap_or_else(|error| panic!("分页必须可解码: {error}"));
    assert_eq!((lot.page, lot.page_size, lot.total), (2, 20, 41));
    assert_eq!(serde_json::to_string(&lot).ok().as_deref(), Some(PAGE));
    assert_eq!(serde_json::to_string(&user).ok().as_deref(), Some(PAGE));
}

#[test]
fn health_probe_envelope_keeps_the_success_shape() {
    let probe: HealthProbeResponse<HealthLiveData> =
        ApiResponse::ok("ok", HealthLiveData { live: true });
    assert_eq!(
        serde_json::to_string(&probe).ok().as_deref(),
        Some(r#"{"code":"ok","message":"ok","data":{"live":true}}"#)
    );
}
