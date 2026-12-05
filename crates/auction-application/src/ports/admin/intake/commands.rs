//! Admin 装备录入命令与不含明文 key 的请求摘要。

use std::borrow::Cow;
use std::fmt;

use auction_domain::{CommandId, MAX_BID_AMOUNT, valid_text};
use serde::Serialize;
use uuid::Uuid;

use super::boundary::AdminIntakeError;
use super::equipment::{AdminIntakeSourceKind, CanonicalEquipment, CanonicalEquipmentDigest};
use crate::ports::core::RequestHash;

// 不实现 Clone：`equipment_url` 内嵌装备 key，复制会产生无法统一清零的明文副本。
pub struct AdminIntakeCommand {
    pub command_id: CommandId,
    pub world_id: String,
    pub source_kind: Option<AdminIntakeSourceKind>,
    /// 完整来源 URL 含装备 key，只能用于来源读取和请求摘要，调试输出必须脱敏。
    pub equipment_url: Option<String>,
    pub equipment: Option<CanonicalEquipment>,
    pub start_price: i64,
    pub player_id: String,
    pub actor_id: String,
    pub request_id: Option<String>,
}

impl fmt::Debug for AdminIntakeCommand {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AdminIntakeCommand")
            .field("command_id", &self.command_id)
            .field("world_id", &self.world_id)
            .field("source_kind", &self.source_kind)
            .field("equipment_url", &self.equipment_url.as_ref().map(|_| "[REDACTED]"))
            .field("equipment", &self.equipment)
            .field("start_price", &self.start_price)
            .field("player_id", &self.player_id)
            .field("actor_id", &self.actor_id)
            .field("request_id", &self.request_id)
            .finish()
    }
}

impl Drop for AdminIntakeCommand {
    fn drop(&mut self) {
        self.clear_source_secret();
    }
}

impl AdminIntakeCommand {
    /// 清零并释放内嵌装备 key 的来源数据；来源读取完成或命令生命周期结束时调用。
    pub fn clear_source_secret(&mut self) {
        if let Some(url) = self.equipment_url.take() {
            let mut bytes = url.into_bytes();
            crate::ports::mail::zeroize_bytes(&mut bytes);
        }
        if let Some(equipment) = self.equipment.as_mut() {
            equipment.clear_secret();
        }
    }

    /// 空 source kind 沿用旧契约的 URL 默认值。
    pub const fn normalized_source_kind(&self) -> AdminIntakeSourceKind {
        match self.source_kind {
            Some(value) => value,
            None => AdminIntakeSourceKind::Url,
        }
    }

    /// 校验不依赖数据库状态的命令字段。
    pub fn validate(&self) -> Result<(), AdminIntakeError> {
        // 起拍价超过合法出价上限时拒绝录入，避免持久化无法竞价的拍品。
        if self.command_id.is_nil()
            || !matches!(self.world_id.as_str(), "main" | "isekai")
            || !(1..=MAX_BID_AMOUNT).contains(&self.start_price)
            || !valid_text(&self.player_id, 256)
            || !valid_text(&self.actor_id, 128)
            || self.request_id.as_deref().is_some_and(|value| !valid_text(value, 128))
        {
            return Err(AdminIntakeError::InvalidCommand);
        }
        match self.normalized_source_kind() {
            AdminIntakeSourceKind::Url => {
                if self.equipment.is_some()
                    || self.equipment_url.as_deref().is_none_or(|value| !valid_text(value, 2048))
                {
                    return Err(AdminIntakeError::InvalidCommand);
                }
            }
            AdminIntakeSourceKind::Json => {
                if self.equipment_url.is_some()
                    || self.equipment.as_ref().is_none_or(|value| value.validate().is_err())
                {
                    return Err(AdminIntakeError::InvalidCommand);
                }
            }
        }
        Ok(())
    }

    /// 计算不包含明文 key 的稳定请求摘要。
    /// `request_id` 只属于观测与审计；每次 HTTP 重试都会变化，不能参与业务幂等判等。
    ///
    /// URL 只按不变的请求身份入摘要：大小写、包裹与句末标点或 key 的大小写不是新请求。
    /// 同一 `command_id` 重试同一物理拍品时必须拿到同一摘要，否则会被误判成
    /// `CommandIdConflict`。
    pub fn request_hash(&self, aggregate_id: Uuid) -> Result<RequestHash, serde_json::Error> {
        #[derive(Serialize)]
        struct Request<'a> {
            source_kind: &'static str,
            world_id: &'a str,
            equipment_url: Option<Cow<'a, str>>,
            equipment: Option<CanonicalEquipmentDigest<'a>>,
            start_price: i64,
            player_id: &'a str,
            actor_id: &'a str,
        }

        let equipment = self.equipment.as_ref().map(CanonicalEquipment::digest_view);
        RequestHash::from_request(
            "admin_auction_intake_item",
            aggregate_id,
            &Request {
                source_kind: self.normalized_source_kind().as_str(),
                world_id: &self.world_id,
                equipment_url: self.equipment_url.as_deref().map(canonical_intake_url),
                equipment,
                start_price: self.start_price,
                player_id: &self.player_id,
                actor_id: &self.actor_id,
            },
        )
    }
}

/// 摘要使用的来源 URL 身份，与来源适配器的接受口径保持一致。
///
/// `auction_integrations` 的 `normalize_equipment_url` 先去掉自然语言复制带来的包裹和句末
/// 标点，再把路径里的装备 key 交给 `EquipmentKey` 规范化为小写；两者都代表同一份来源。
/// 这里只做同样的文本规范化，不重复解析、校验或任何网络条件，未变化时借用原串。
fn canonical_intake_url(url: &str) -> Cow<'_, str> {
    let trimmed = url.trim_end_matches(['.', ',', ';', '!', '?', '。', '，', '；', '！', '？']);
    let stripped = match trimmed.strip_prefix('<').and_then(|rest| rest.strip_suffix('>')) {
        Some(inner) => inner,
        None => trimmed,
    };
    match stripped.rsplit_once('/') {
        Some((prefix, key)) if key.bytes().any(|byte| byte.is_ascii_uppercase()) => {
            Cow::Owned(format!("{prefix}/{}", key.to_ascii_lowercase()))
        }
        _ => Cow::Borrowed(stripped),
    }
}

#[cfg(test)]
mod tests {
    use auction_domain::MAX_BID_AMOUNT;
    use uuid::Uuid;

    use super::AdminIntakeCommand;
    use crate::ports::admin::AdminIntakeError;

    #[test]
    fn manual_intake_accepts_only_reachable_new_start_prices() {
        let mut command = AdminIntakeCommand {
            command_id: Uuid::new_v4().into(),
            world_id: "main".to_owned(),
            source_kind: None,
            equipment_url: Some("https://example.invalid/equip/123/0123456789".to_owned()),
            equipment: None,
            start_price: MAX_BID_AMOUNT,
            player_id: "Player".to_owned(),
            actor_id: "operator".to_owned(),
            request_id: None,
        };
        assert_eq!(command.validate(), Ok(()));
        for price in [0, MAX_BID_AMOUNT + 1] {
            command.start_price = price;
            assert_eq!(command.validate(), Err(AdminIntakeError::InvalidCommand));
        }
    }

    #[test]
    fn request_hash_ignores_spellings_that_map_to_the_same_source() {
        let aggregate = Uuid::new_v4();
        let hash = |url: &str, start_price: i64| {
            AdminIntakeCommand {
                command_id: Uuid::new_v4().into(),
                world_id: "main".to_owned(),
                source_kind: None,
                equipment_url: Some(url.to_owned()),
                equipment: None,
                start_price,
                player_id: "Player".to_owned(),
                actor_id: "operator".to_owned(),
                request_id: Some("retry".to_owned()),
            }
            .request_hash(aggregate)
            .expect("摘要必须可编码")
        };
        let canonical = hash("https://example.invalid/equip/123/0a1b2c3d4e", 1_000);
        // 同一物理来源的复制粘贴形态必须重放原结果，而不是撞 CommandIdConflict。
        for variant in [
            "https://example.invalid/equip/123/0A1B2C3D4E",
            "<https://example.invalid/equip/123/0a1b2c3d4e>",
            "https://example.invalid/equip/123/0a1b2c3d4e。",
        ] {
            assert_eq!(hash(variant, 1_000), canonical, "{variant}");
        }
        // 不同 key 或不同起拍价仍是另一条命令。
        assert_ne!(hash("https://example.invalid/equip/123/0a1b2c3d4f", 1_000), canonical);
        assert_ne!(hash("https://example.invalid/equip/123/0a1b2c3d4e", 1_001), canonical);
    }

    #[test]
    fn dropping_command_clears_source_secret_fields() {
        let mut command = AdminIntakeCommand {
            command_id: Uuid::new_v4().into(),
            world_id: "main".to_owned(),
            source_kind: None,
            equipment_url: Some("https://example.invalid/equip/123/0123456789".to_owned()),
            equipment: None,
            start_price: 100,
            player_id: "Player".to_owned(),
            actor_id: "operator".to_owned(),
            request_id: None,
        };
        command.clear_source_secret();
        assert!(command.equipment_url.is_none());
        drop(command);
    }
}
