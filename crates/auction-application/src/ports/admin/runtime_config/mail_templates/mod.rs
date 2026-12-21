//! MoogleMail 通知模板的唯一 owner：字段闭集、默认正文与占位符规则。
//!
//! 运营改过的正文保存在数据库（见 `ports::mail_templates`），三个角色的生效快照、Admin 的
//! 编辑接口与创建/发送时的渲染都以本模块的闭集和规则为准，避免默认正文或占位符规则漂移。
//! 模板已不由 runtime 文档或 Worker 部署 TOML 决定；runtime 文档里仍保留一个同类型的历史
//! 区块（不生效，只为旧程序能加载文件），模块因此留在原位置。

use serde::{Deserialize, Serialize};

mod defaults;
mod validation;

use validation::{placeholder_rule, validate_template};

/// 单份模板正文的字节上限，与 MoogleMail 单封正文上限一致。
const MAX_MAIL_TEMPLATE_BODY_BYTES: usize = 64 * 1024;

/// 一整套生效的 MoogleMail 通知模板：内置默认正文叠加数据库里的运营修订。
/// 字段采用结构化闭集而不是自由键值表，避免拼写错误或把未审计的占位符带入远端邮件；
/// 正文只允许 `{name}` 形式的已知占位符。类型名沿用模板还属于 runtime 文档时的名称。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AdminRuntimeMailTemplatesConfig {
    pub auction_assets_rejected: String,
    pub auction_no_attachments: String,
    /// 原因至少保留 `{reason_code}` 或 `{reason_text}`；另支持 `{next_steps}`、`{mail_reference}`。
    pub auction_equipment_rejected: String,
    /// 未知主题来信带资产被整封退回时的说明；正文不接受占位符。
    ///
    /// 不参与序列化：本类型同时是 runtime 文档里不再生效的历史模板区块，回退到的旧程序以
    /// `deny_unknown_fields` 读取该区块，写入新键会让旧程序拒绝加载整份文件。跳过后区块形状、
    /// 文档指纹与 durable 命令摘要都不变；反序列化时取容器默认值，即内置默认正文。
    #[serde(skip)]
    pub unknown_assets_rejected: String,
    pub user_assets_rejected: String,
    /// 注册成功或恢复成功时发送登录 key；要求 `{login_key}`、`{username}`。
    pub register_key: String,
    /// 注册结果通知；要求 `{result_code}`，可选 `{username}`。
    pub register_result: String,
    /// 重绑结果通知；要求 `{result_code}`，可选 `{username}`。
    pub rebind_result: String,
    /// 登录 key 自助轮换成功时发送新 key；要求 `{login_key}`、`{username}`。
    pub rekey_key: String,
    /// 轮换失败通知；要求 `{result_code}`，可选 `{username}`。
    pub rekey_result: String,
    /// 主世界竞得装备的货到付款正文；要求 `{item_name}`、`{amount}`、`{reference}`，
    /// 可选 `{price_breakdown}`，旧载荷没有冻结结算明细时该块为空。
    pub settlement_winner_equipment_cod: String,
    /// 异世界竞得付款载体正文；要求 `{amount}`、`{reference}`。
    pub settlement_payment_carrier: String,
    /// 结算付款超时正文；要求 `{reference}`。
    pub settlement_payment_reminder: String,
    /// 结算装备交付或退回正文；要求 `{item_name}`、`{reference}`。
    pub settlement_equipment_handoff: String,
    /// 卖家收款正文；要求 `{amount}`、`{reference}`。
    pub settlement_seller_payout: String,
    /// 买家退款正文；要求 `{amount}`、`{reference}`。
    pub settlement_buyer_refund: String,
    /// 出价被超的 MoogleMail 正文；要求 `{item_name}`、`{lot_code}`、`{amount}`，
    /// 可选 `{deadline_line}`、`{lot_url_line}`（展开为带标签的整行，缺失时为空）。
    pub lot_watch: String,
    /// 出价被超的论坛私信正文；占位符与 `lot_watch` 相同，并且必须保留
    /// `Notification: {notification_id}.` 这一句以绑定发送证明。
    pub lot_watch_pm: String,
    /// 运维告警正文；要求 `{summary}`。
    pub operations_alert: String,
}

/// 模板正文校验失败原因；消息不回显正文，供各配置入口映射为自身错误类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MailTemplateError {
    InvalidBody,
    UnclosedPlaceholder,
    UnknownPlaceholder,
    MissingPlaceholder,
    MissingRejectionReason,
    MissingNotificationIdentity,
    /// 模板键不在闭集内。
    UnknownTemplate,
}

impl MailTemplateError {
    /// 稳定的中文错误消息。
    pub const fn message(self) -> &'static str {
        match self {
            Self::InvalidBody => "mail_templates 正文格式无效",
            Self::UnclosedPlaceholder => "mail_templates 占位符未闭合",
            Self::UnknownPlaceholder => "mail_templates 含有未知占位符",
            Self::MissingPlaceholder => "mail_templates 缺少必需占位符",
            Self::MissingRejectionReason => {
                "mail_templates.auction_equipment_rejected 必须包含 reason_code 或 reason_text"
            }
            Self::MissingNotificationIdentity => {
                "mail_templates.lot_watch_pm 必须包含 Notification: {notification_id}."
            }
            Self::UnknownTemplate => "mail_templates 不存在该模板",
        }
    }
}

impl AdminRuntimeMailTemplatesConfig {
    /// 闭集内的全部模板键，顺序与 [`Self::entries`] 一致；键名即渲染入口与数据库修订的身份。
    pub const KEYS: [&'static str; 19] = [
        "auction_assets_rejected",
        "auction_no_attachments",
        "auction_equipment_rejected",
        "unknown_assets_rejected",
        "user_assets_rejected",
        "register_key",
        "register_result",
        "rebind_result",
        "rekey_key",
        "rekey_result",
        "settlement_winner_equipment_cod",
        "settlement_payment_carrier",
        "settlement_payment_reminder",
        "settlement_equipment_handoff",
        "settlement_seller_payout",
        "settlement_buyer_refund",
        "lot_watch",
        "lot_watch_pm",
        "operations_alert",
    ];

    /// 按固定闭集顺序返回 `(模板键, 正文)`；键名即 Worker 渲染入口。
    pub fn entries(&self) -> [(&'static str, &str); 19] {
        [
            ("auction_assets_rejected", &self.auction_assets_rejected),
            ("auction_no_attachments", &self.auction_no_attachments),
            ("auction_equipment_rejected", &self.auction_equipment_rejected),
            ("unknown_assets_rejected", &self.unknown_assets_rejected),
            ("user_assets_rejected", &self.user_assets_rejected),
            ("register_key", &self.register_key),
            ("register_result", &self.register_result),
            ("rebind_result", &self.rebind_result),
            ("rekey_key", &self.rekey_key),
            ("rekey_result", &self.rekey_result),
            ("settlement_winner_equipment_cod", &self.settlement_winner_equipment_cod),
            ("settlement_payment_carrier", &self.settlement_payment_carrier),
            ("settlement_payment_reminder", &self.settlement_payment_reminder),
            ("settlement_equipment_handoff", &self.settlement_equipment_handoff),
            ("settlement_seller_payout", &self.settlement_seller_payout),
            ("settlement_buyer_refund", &self.settlement_buyer_refund),
            ("lot_watch", &self.lot_watch),
            ("lot_watch_pm", &self.lot_watch_pm),
            ("operations_alert", &self.operations_alert),
        ]
    }

    /// 返回指定键的模板正文；未知键返回 `None`。
    pub fn body(&self, key: &str) -> Option<&str> {
        self.entries().into_iter().find_map(|(name, body)| (name == key).then_some(body))
    }

    /// 替换指定键的正文；未知键返回 `false` 且不改动任何字段。调用方负责先校验正文。
    pub fn set_body(&mut self, key: &str, body: String) -> bool {
        let field = match key {
            "auction_assets_rejected" => &mut self.auction_assets_rejected,
            "auction_no_attachments" => &mut self.auction_no_attachments,
            "auction_equipment_rejected" => &mut self.auction_equipment_rejected,
            "unknown_assets_rejected" => &mut self.unknown_assets_rejected,
            "user_assets_rejected" => &mut self.user_assets_rejected,
            "register_key" => &mut self.register_key,
            "register_result" => &mut self.register_result,
            "rebind_result" => &mut self.rebind_result,
            "rekey_key" => &mut self.rekey_key,
            "rekey_result" => &mut self.rekey_result,
            "settlement_winner_equipment_cod" => &mut self.settlement_winner_equipment_cod,
            "settlement_payment_carrier" => &mut self.settlement_payment_carrier,
            "settlement_payment_reminder" => &mut self.settlement_payment_reminder,
            "settlement_equipment_handoff" => &mut self.settlement_equipment_handoff,
            "settlement_seller_payout" => &mut self.settlement_seller_payout,
            "settlement_buyer_refund" => &mut self.settlement_buyer_refund,
            "lot_watch" => &mut self.lot_watch,
            "lot_watch_pm" => &mut self.lot_watch_pm,
            "operations_alert" => &mut self.operations_alert,
            _ => return false,
        };
        *field = body;
        true
    }

    /// 校验单个模板键的正文：格式、占位符闭集与该键的专属要求。未知键失败关闭。
    pub fn validate_body(key: &str, body: &str) -> Result<(), MailTemplateError> {
        if !Self::KEYS.contains(&key) {
            return Err(MailTemplateError::UnknownTemplate);
        }
        validate_template(key, body)
    }

    /// 指定键的 `(必需占位符, 允许占位符)`；未知键返回 `None`。
    pub fn placeholders(key: &str) -> Option<(&'static [&'static str], &'static [&'static str])> {
        Self::KEYS.contains(&key).then(|| placeholder_rule(key))
    }

    /// 用给定变量展开模板；未登记占位符、缺少变量或展开后超出正文上限时返回 `None`。
    ///
    /// 出价被超提醒在**创建时**调用本方法，把结果冻结进投递载荷；发送阶段不再读取可变模板。
    /// 可选占位符由调用方传空串表示“该行不出现”，渲染本身不接受缺项。
    pub fn render(&self, key: &str, variables: &[(&str, &str)]) -> Option<String> {
        let template = self.body(key)?;
        // 占位符闭集在这里也失败关闭：调用方多传的同名变量不能把闭集外的占位符展开成正文。
        let allowed = placeholder_rule(key).1;
        let mut output = String::with_capacity(template.len());
        let mut cursor = 0;
        while let Some(relative_start) = template[cursor..].find('{') {
            let start = cursor + relative_start;
            let end = start + 1 + template[start + 1..].find('}')?;
            let placeholder = &template[start + 1..end];
            if !allowed.contains(&placeholder) {
                return None;
            }
            let value = variables.iter().find(|(name, _)| *name == placeholder)?.1;
            // 按展开后的字节数限流；重复占位符不能先膨胀成巨型正文再交给发送校验。
            if output.len().checked_add(start - cursor)?.checked_add(value.len())?
                > MAX_MAIL_TEMPLATE_BODY_BYTES
            {
                return None;
            }
            output.push_str(&template[cursor..start]);
            output.push_str(value);
            cursor = end + 1;
        }
        if output.len().checked_add(template.len() - cursor)? > MAX_MAIL_TEMPLATE_BODY_BYTES {
            return None;
        }
        output.push_str(&template[cursor..]);
        Some(output)
    }

    /// 校验全部正文格式与占位符，返回首个失败的模板键和原因。
    pub fn validate(&self) -> Result<(), (&'static str, MailTemplateError)> {
        for (key, body) in self.entries() {
            validate_template(key, body).map_err(|error| (key, error))?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
