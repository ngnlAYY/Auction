//! contracts 集成测试共用的夹具解码、往返与拒绝断言。

// 各测试目标只用到其中一部分，未用到的条目属正常现象。
#![allow(dead_code, unused_macros)]

use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

/// 公共侧夹具文件正文（相对 `tests/`）。
macro_rules! public_fixture {
    ($name:literal) => {
        include_str!(concat!("fixtures/public/consignment-", $name, ".json"))
    };
}

/// 管理侧夹具文件正文。
macro_rules! admin_fixture {
    ($name:literal) => {
        include_str!(concat!("fixtures/admin/consignment-", $name, ".json"))
    };
}

/// 表驱动往返：每个夹具名只写一次，名字同时是失败信息里的标签。
macro_rules! round_trips {
    (public $ty:ty: $($name:literal),+ $(,)?) => {
        $(support::round_trip::<$ty>($name, public_fixture!($name));)+
    };
    (admin $ty:ty: $($name:literal),+ $(,)?) => {
        $(support::round_trip::<$ty>($name, admin_fixture!($name));)+
    };
}

/// 解码夹具；失败信息省略正文，因为请求夹具含假装备链接。
#[track_caller]
pub fn decode<T: DeserializeOwned>(fixture: &str) -> T {
    serde_json::from_str(fixture).unwrap_or_else(|error| {
        panic!("夹具解码失败（{:?}，第 {} 行）", error.classify(), error.line())
    })
}

/// 夹具信封里的 `data` 字段。
#[track_caller]
pub fn data_of(fixture: &str) -> Value {
    decode::<Value>(fixture)["data"].clone()
}

/// 夹具经 DTO 解码再序列化后必须与原 JSON 逐值相等。
#[track_caller]
pub fn round_trip<T: DeserializeOwned + Serialize>(name: &str, fixture: &str) {
    let expected: Value = decode(fixture);
    let actual = serde_json::to_value(decode::<T>(fixture)).expect("DTO 应可序列化");
    assert!(actual == expected, "夹具 {name} 的往返结果发生变化");
}

/// 该 wire 值必须被 `T` 拒绝。
#[track_caller]
pub fn assert_rejects<T: DeserializeOwned>(wire: Value, scenario: &str) {
    assert!(serde_json::from_value::<T>(wire).is_err(), "应拒绝 {scenario}");
}

/// 把 `field` 换成 `value` 后必须被 `T` 拒绝。
#[track_caller]
pub fn reject_field<T: DeserializeOwned>(base: &Value, field: &str, value: Value, scenario: &str) {
    assert_rejects::<T>(with_field(base, field, value), scenario);
}

/// 删掉 `field` 后必须被 `T` 拒绝。
#[track_caller]
pub fn reject_without<T: DeserializeOwned>(base: &Value, field: &str, scenario: &str) {
    assert_rejects::<T>(without_field(base, field), scenario);
}

/// 复制对象并替换（或新增）一个字段。
pub fn with_field(object: &Value, field: &str, value: Value) -> Value {
    let mut changed = object.clone();
    changed[field] = value;
    changed
}

/// 复制对象并删除一个必须存在的字段。
pub fn without_field(object: &Value, field: &str) -> Value {
    let mut changed = object.clone();
    assert!(changed.as_object_mut().unwrap().remove(field).is_some(), "缺少字段 {field}");
    changed
}
