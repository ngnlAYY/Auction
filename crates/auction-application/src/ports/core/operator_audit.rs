//! CLI 操作者的主机身份；只用于追加审计，不改变业务命令或幂等摘要。

use serde_json::Value;

/// 由 CLI 装配根采集的有效系统 UID 与可选 sudo 发起者；不代表额外认证或授权。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CliOperatorIdentity {
    pub effective_uid: u32,
    pub sudo_user: Option<String>,
}

/// 只为显式来自 CLI 的写入附加身份；Admin 与 Worker 调用保持原 metadata。
pub fn cli_audit_metadata(identity: Option<&CliOperatorIdentity>, mut metadata: Value) -> Value {
    let Some(identity) = identity else { return metadata };
    // 只有对象可安全插入字段；Null 提升为空对象，其余形状原样返回，绝不让 IndexMut
    // 在任意 Value 上 panic。
    if metadata.is_null() {
        metadata = Value::Object(serde_json::Map::new());
    }
    let Value::Object(map) = &mut metadata else { return metadata };
    map.insert("entrypoint".to_owned(), Value::from("cli"));
    map.insert("os_uid".to_owned(), Value::from(identity.effective_uid));
    if let Some(sudo_user) = &identity.sudo_user {
        map.insert("sudo_user".to_owned(), Value::from(sudo_user.as_str()));
    }
    metadata
}
