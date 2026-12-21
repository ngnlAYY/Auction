//! 出站 MoogleMail 的预算与分类开关读取端口。
//!
//! 预算与开关只决定通知是否入队，不参与金额、资格、幂等或审计；关闭某类通知不改变已提交的
//! 命令、履约义务或审计事实（不变量 3、6）。Worker 的完整热快照通过本端口暴露给各生成点，
//! 避免每个服务再持有一份可独立写入的状态。

use std::fmt::Debug;

use serde::{Deserialize, Serialize};

/// 出站 MoogleMail 的业务大类；runtime `operations.mail.send_classes` 按此闭集开关。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MailSendClass {
    /// 账号回信：注册、换绑、登录 key 轮换与账号资产拒收说明。
    AccountReply,
    /// 投稿回信：投稿接收回执与拍卖资产/装备拒收说明。
    IntakeReply,
    /// 结算付款提醒；COD、交付、货款与退款等履约动作邮件不受开通关影响。
    SettlementNotice,
    /// 出价被超提醒（MoogleMail 渠道）。
    OutbidReminder,
    /// 卖方成交/流拍汇总与换季提醒。
    PlayerSummary,
    /// 运维告警的 MoogleMail 通知；告警台记录不受影响。
    OperationsAlert,
}

impl MailSendClass {
    /// 固定顺序与 TOML 字段一致。
    pub const ALL: [Self; 6] = [
        Self::AccountReply,
        Self::IntakeReply,
        Self::SettlementNotice,
        Self::OutbidReminder,
        Self::PlayerSummary,
        Self::OperationsAlert,
    ];

    /// 稳定标签；同时是 runtime 配置字段名。
    pub const fn label(self) -> &'static str {
        match self {
            Self::AccountReply => "account_reply",
            Self::IntakeReply => "intake_reply",
            Self::SettlementNotice => "settlement_notice",
            Self::OutbidReminder => "outbid_reminder",
            Self::PlayerSummary => "player_summary",
            Self::OperationsAlert => "operations_alert",
        }
    }

    /// 该业务大类的 `(origin_kind, template)` 模式；`*` 表示该来源的全部模板。
    pub const fn delivery_patterns(self) -> &'static [(&'static str, &'static str)] {
        match self {
            Self::AccountReply => &[
                ("mail_intake", "register_key"),
                ("mail_intake", "register_result"),
                ("mail_intake", "rekey_key"),
                ("mail_intake", "rekey_result"),
                ("mail_intake", "rebind_result"),
                ("mail_intake", "user_assets_rejected"),
            ],
            Self::IntakeReply => &[
                ("mail_intake", "auction_assets_rejected"),
                ("mail_intake", "auction_no_attachments"),
                ("mail_intake", "auction_equipment_rejected"),
                ("mail_intake", "unknown_assets_rejected"),
                ("mail_intake", "auction_submission_receipt"),
            ],
            // 只匹配付款提醒这一条纯通知；COD、交付、货款与退款等结算履约动作不在开关范围内，
            // 关闭它们会让义务无法推进，违反“通知开关不改变履约”的边界。
            Self::SettlementNotice => {
                &[("settlement_recovery_action", "recovery_payment_reminder")]
            }
            Self::OutbidReminder => &[("lot_watch", "*")],
            Self::PlayerSummary => &[("seller_summary", "*"), ("season_reminder", "*")],
            Self::OperationsAlert => &[("operations_alert", "*")],
        }
    }
}

/// 六类出站邮件的发送开关；全部关闭不影响履约动作与审计。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "snake_case")]
pub struct MailSendClasses {
    pub account_reply: bool,
    pub intake_reply: bool,
    pub settlement_notice: bool,
    pub outbid_reminder: bool,
    pub player_summary: bool,
    pub operations_alert: bool,
}

impl Default for MailSendClasses {
    fn default() -> Self {
        Self {
            account_reply: true,
            intake_reply: true,
            settlement_notice: true,
            outbid_reminder: true,
            player_summary: true,
            operations_alert: true,
        }
    }
}

impl MailSendClasses {
    /// 该类通知当前是否允许入队。
    pub const fn allows(self, class: MailSendClass) -> bool {
        match class {
            MailSendClass::AccountReply => self.account_reply,
            MailSendClass::IntakeReply => self.intake_reply,
            MailSendClass::SettlementNotice => self.settlement_notice,
            MailSendClass::OutbidReminder => self.outbid_reminder,
            MailSendClass::PlayerSummary => self.player_summary,
            MailSendClass::OperationsAlert => self.operations_alert,
        }
    }

    /// 关闭类对应的 `(origin_kind, template)` 领取排除模式；`*` 匹配该来源的全部模板。
    /// 返回两个平行数组，SQL 与本函数共用同一份分类闭集。
    pub fn suppressed_delivery_patterns(self) -> (Vec<&'static str>, Vec<&'static str>) {
        let mut origins = Vec::new();
        let mut templates = Vec::new();
        for class in MailSendClass::ALL {
            if self.allows(class) {
                continue;
            }
            for &(origin, template) in class.delivery_patterns() {
                origins.push(origin);
                templates.push(template);
            }
        }
        (origins, templates)
    }
}

/// 同一账号注册/轮换回信与说明信的当前预算快照。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MailReplyPolicy {
    /// 同一账号注册/轮换回信的窗口秒数。
    pub account_reply_window_seconds: u64,
    /// 说明信窗口秒数。
    pub explanation_mail_window_seconds: u64,
    /// 说明信窗口内最大封数；0 表示不限。
    pub explanation_mail_limit: u32,
}

impl MailReplyPolicy {
    /// 与启动配置和 runtime 校验保持一致。
    pub fn is_valid(self) -> bool {
        (60..=604_800).contains(&self.account_reply_window_seconds)
            && (60..=604_800).contains(&self.explanation_mail_window_seconds)
            && self.explanation_mail_limit <= 100
    }
}

impl Default for MailReplyPolicy {
    fn default() -> Self {
        Self {
            account_reply_window_seconds: 86_400,
            explanation_mail_window_seconds: 86_400,
            explanation_mail_limit: 10,
        }
    }
}

/// 只读策略来源；实现方必须返回一份完整、已校验的快照。
pub trait MailReplyPolicySource: Debug + Send + Sync {
    fn current(&self) -> MailReplyPolicy;
}

#[cfg(test)]
mod tests {
    use super::{MailSendClass, MailSendClasses};

    /// 按 `delivery_patterns` 反查业务大类，匹配口径与领取 SQL 的排除条件相同（`*` 匹配全部模板）。
    fn class_of(origin_kind: &str, template: Option<&str>) -> Option<MailSendClass> {
        MailSendClass::ALL.into_iter().find(|class| {
            class.delivery_patterns().iter().any(|&(origin, pattern)| {
                origin == origin_kind && (pattern == "*" || template == Some(pattern))
            })
        })
    }

    fn allows_delivery(
        classes: MailSendClasses,
        origin_kind: &str,
        template: Option<&str>,
    ) -> bool {
        class_of(origin_kind, template).is_none_or(|class| classes.allows(class))
    }

    #[test]
    fn delivery_projection_covers_every_registered_template() {
        let cases: [(&str, Option<&str>, Option<MailSendClass>); 13] = [
            ("mail_intake", Some("register_key"), Some(MailSendClass::AccountReply)),
            ("mail_intake", Some("rebind_result"), Some(MailSendClass::AccountReply)),
            ("mail_intake", Some("user_assets_rejected"), Some(MailSendClass::AccountReply)),
            ("mail_intake", Some("auction_equipment_rejected"), Some(MailSendClass::IntakeReply)),
            ("mail_intake", Some("unknown_assets_rejected"), Some(MailSendClass::IntakeReply)),
            ("mail_intake", Some("auction_submission_receipt"), Some(MailSendClass::IntakeReply)),
            (
                "settlement_recovery_action",
                Some("recovery_payment_reminder"),
                Some(MailSendClass::SettlementNotice),
            ),
            // 结算履约动作邮件不参与分类，任何开关都不能暂停它们。
            ("settlement", Some("settlement_seller_payout"), None),
            ("settlement", Some("settlement_buyer_refund"), None),
            ("lot_watch", Some("lot_watch"), Some(MailSendClass::OutbidReminder)),
            ("seller_summary", Some("auction_seller_summary"), Some(MailSendClass::PlayerSummary)),
            ("season_reminder", Some("isekai_season_reminder"), Some(MailSendClass::PlayerSummary)),
            ("operations_alert", Some("operations_alert"), Some(MailSendClass::OperationsAlert)),
        ];
        for (origin, template, expected) in cases {
            assert_eq!(class_of(origin, template), expected);
        }
        // 未登记来源与已退役的论坛回执不分类，也不被任何开关抑制。
        assert_eq!(class_of("unknown", Some("custom")), None);
        assert_eq!(class_of("mail_intake", Some("forum_auction_notice")), None);
        assert!(allows_delivery(MailSendClasses::default(), "unknown", None));
    }

    #[test]
    fn suppressed_patterns_cover_the_closed_class_map() {
        // 关闭账号回信只排除 mail_intake 的账号模板，投稿回执与结算通知不受影响。
        let classes = MailSendClasses { account_reply: false, ..MailSendClasses::default() };
        let (origins, templates) = classes.suppressed_delivery_patterns();
        assert_eq!(origins.len(), 6);
        assert!(origins.iter().all(|origin| *origin == "mail_intake"));
        assert!(templates.contains(&"rekey_key"));
        assert!(!templates.contains(&"auction_submission_receipt"));
        // 结算通知只排除恢复付款提醒；COD 与退款等履约动作邮件不被排除。
        let classes = MailSendClasses { settlement_notice: false, ..MailSendClasses::default() };
        let (origins, templates) = classes.suppressed_delivery_patterns();
        assert_eq!(origins, vec!["settlement_recovery_action"]);
        assert_eq!(templates, vec!["recovery_payment_reminder"]);
        assert!(!allows_delivery(
            classes,
            "settlement_recovery_action",
            Some("recovery_payment_reminder")
        ));
        assert!(allows_delivery(classes, "settlement", Some("settlement_buyer_refund")));
        // 全部开启时不产生任何排除。
        let (origins, templates) = MailSendClasses::default().suppressed_delivery_patterns();
        assert!(origins.is_empty() && templates.is_empty());
    }

    #[test]
    fn a_disabled_class_suppresses_only_itself() {
        let classes = MailSendClasses { account_reply: false, ..MailSendClasses::default() };
        assert!(!classes.allows(MailSendClass::AccountReply));
        assert!(classes.allows(MailSendClass::IntakeReply));
        assert!(!allows_delivery(classes, "mail_intake", Some("rekey_key")));
        assert!(allows_delivery(classes, "mail_intake", Some("auction_no_attachments")));
    }

    /// 维护者决定：寄售季前通知不受任何分类开关控制，关闭全部类别也不得抑制它。
    #[test]
    fn consignment_notice_is_never_suppressed_by_send_classes() {
        let all_off = MailSendClasses {
            account_reply: false,
            intake_reply: false,
            settlement_notice: false,
            outbid_reminder: false,
            player_summary: false,
            operations_alert: false,
        };
        assert_eq!(class_of("consignment_notice", Some("consignment_season_notice")), None);
        assert!(allows_delivery(all_off, "consignment_notice", Some("consignment_season_notice")));
        let (origins, templates) = all_off.suppressed_delivery_patterns();
        assert!(!origins.contains(&"consignment_notice"));
        assert!(!templates.contains(&"consignment_season_notice"));
    }
}
