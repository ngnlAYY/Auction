//! 入站处理产生的投递操作、通知模板与限额。

use auction_domain::CommandId;
use auction_time::{SecondsFormat, Timestamp};
use uuid::Uuid;

use super::rejection::EquipmentRejectionReason;
use crate::ports::core::ApplicationFuture;
use crate::ports::core::RequestHash;

auction_domain::closed_enum! {
    [parse = from_name]
    /// Delivery 操作闭集。
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum MailDeliveryOperation {
        Send => "send",
        Return => "return",
        Take => "take",
    }
}

auction_domain::closed_enum! {
    [all, parse = from_name]
    /// MoogleMail delivery 的业务 owner 闭集；稳定名称即 `deliveries.origin_kind`。
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum MailDeliveryOrigin {
        MailIntake => "mail_intake",
        SettlementRecoveryAction => "settlement_recovery_action",
        /// 结算退件案件的持久 Take：只领取 Bot 收件箱中的系统退件，由结算退件 owner 准备与激活。
        SettlementReturnAction => "settlement_return_action",
        OperationsAlert => "operations_alert",
        LotWatch => "lot_watch",
        /// 卖方成交与流拍汇总；每场每卖方一封，正文在结算事实后冻结。
        SellerSummary => "seller_summary",
        /// 换季前 isekai 领取与交付提醒；边界取自已冻结的赛季身份。
        SeasonReminder => "season_reminder",
        /// 寄售处置的一次性 Take/Return；载荷必须携带原信键、冻结清单与 Return 证明。
        ConsignmentDisposition => "consignment_disposition",
        /// 寄售季前撤回通知；正文冻结季末时刻，只走通用 Send 投递。
        ConsignmentNotice => "consignment_notice",
    }
}

auction_domain::closed_enum! {
    [all, parse = from_name]
    /// MoogleMail 通知模板闭集；正文不能由入站邮件任意注入。
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum MailNotificationTemplate {
        AuctionAssetsRejected => "auction_assets_rejected",
        AuctionNoAttachments => "auction_no_attachments",
        AuctionEquipmentRejected => "auction_equipment_rejected",
        /// 未知主题来信带资产被整封退回时的说明；退回动作独立入队。
        UnknownAssetsRejected => "unknown_assets_rejected",
        /// 投稿接收回执：整封投稿按原邮件合并，正文在录入事务完成后冻结。
        AuctionSubmissionReceipt => "auction_submission_receipt",
        /// 卖方成交与流拍汇总：正文在结算事实确定后冻结，每场每卖方一封。
        AuctionSellerSummary => "auction_seller_summary",
        /// 换季前 isekai 领取与交付提醒：正文绑定已冻结的赛季边界。
        IsekaiSeasonReminder => "isekai_season_reminder",
        /// 寄售季前撤回通知：正文绑定冻结季窗，提示卖家在季末前从寄售页面撤回。
        ConsignmentSeasonNotice => "consignment_season_notice",
        /// 寄售付款提醒：买家在付款期限后仍未付款时的一次性提醒；正文冻结，main 与 isekai 皆有。
        ConsignmentPaymentReminder => "consignment_payment_reminder",
        /// 寄售互动通知：砍价、留言与成交结果通知；双世界皆有，受全局开关与个人偏好双层控制。
        ConsignmentInteractionNotice => "consignment_interaction_notice",
        UserAssetsRejected => "user_assets_rejected",
        RegisterKey => "register_key",
        RegisterResult => "register_result",
        RebindResult => "rebind_result",
        RekeyKey => "rekey_key",
        RekeyResult => "rekey_result",
        RecoveryPaymentReminder => "recovery_payment_reminder",
        OperationsAlert => "operations_alert",
        LotWatch => "lot_watch",
    }
}

impl MailNotificationTemplate {
    /// 模板的投递约束。入队校验、资产冲突排除与发送前解码都只查这张表，新增或调整模板只改
    /// 这里；任一处单独放宽或收紧，合法通知就会在入队处被拒（卡住入站邮箱）或在发送前判为
    /// 无效载荷。结果码闭集以发送端能渲染的集合为准，生产者只能使用闭集内的值。
    pub const fn binding(self) -> MailNotificationBinding {
        match self {
            Self::AuctionAssetsRejected => MailNotificationBinding::plain(
                MailDeliveryOrigin::MailIntake,
                &["auction_assets_rejected"],
            ),
            Self::AuctionNoAttachments => MailNotificationBinding::plain(
                MailDeliveryOrigin::MailIntake,
                &["auction_no_attachments"],
            ),
            // 正文只装点名的装备清单；没有可点名的装备，以及升级前入队的说明信都不带它。
            Self::AuctionEquipmentRejected => MailNotificationBinding {
                body: MailNotificationField::Optional,
                ..MailNotificationBinding::plain(
                    MailDeliveryOrigin::MailIntake,
                    EQUIPMENT_REJECTION_RESULT_CODES,
                )
            },
            Self::UnknownAssetsRejected => MailNotificationBinding::plain(
                MailDeliveryOrigin::MailIntake,
                &["unknown_assets_rejected"],
            ),
            Self::AuctionSubmissionReceipt => MailNotificationBinding {
                body: MailNotificationField::Required,
                ..MailNotificationBinding::plain(MailDeliveryOrigin::MailIntake, &["accepted"])
            },
            Self::AuctionSellerSummary => MailNotificationBinding {
                body: MailNotificationField::Required,
                world: Some("main"),
                ..MailNotificationBinding::plain(MailDeliveryOrigin::SellerSummary, &["summary"])
            },
            Self::IsekaiSeasonReminder => MailNotificationBinding {
                body: MailNotificationField::Required,
                world: Some("isekai"),
                ..MailNotificationBinding::plain(
                    MailDeliveryOrigin::SeasonReminder,
                    &["season_end"],
                )
            },
            Self::ConsignmentSeasonNotice => MailNotificationBinding {
                body: MailNotificationField::Required,
                world: Some("isekai"),
                ..MailNotificationBinding::plain(
                    MailDeliveryOrigin::ConsignmentNotice,
                    &["season_preclose"],
                )
            },
            Self::ConsignmentPaymentReminder => MailNotificationBinding {
                body: MailNotificationField::Required,
                ..MailNotificationBinding::plain(
                    MailDeliveryOrigin::ConsignmentNotice,
                    &["payment_reminder"],
                )
            },
            Self::ConsignmentInteractionNotice => MailNotificationBinding {
                body: MailNotificationField::Required,
                ..MailNotificationBinding::plain(
                    MailDeliveryOrigin::ConsignmentNotice,
                    &[
                        "offer_received",
                        "offer_accepted",
                        "offer_rejected",
                        "comment_received",
                        "listing_sold",
                    ],
                )
            },
            Self::UserAssetsRejected => MailNotificationBinding::plain(
                MailDeliveryOrigin::MailIntake,
                &["user_assets_rejected"],
            ),
            Self::RegisterKey => MailNotificationBinding {
                user_key: MailNotificationField::Required,
                ..MailNotificationBinding::plain(
                    MailDeliveryOrigin::MailIntake,
                    &["registered", "recovered"],
                )
            },
            Self::RegisterResult => MailNotificationBinding::plain(
                MailDeliveryOrigin::MailIntake,
                &["blacklisted", "identity_conflict"],
            ),
            Self::RebindResult => MailNotificationBinding::plain(
                MailDeliveryOrigin::MailIntake,
                &[
                    "rebound",
                    "unchanged",
                    "blacklisted",
                    "identity_conflict",
                    "invalid_key",
                    "missing_key",
                ],
            ),
            Self::RekeyKey => MailNotificationBinding {
                user_key: MailNotificationField::Required,
                ..MailNotificationBinding::plain(MailDeliveryOrigin::MailIntake, &["rekeyed"])
            },
            Self::RekeyResult => MailNotificationBinding::plain(
                MailDeliveryOrigin::MailIntake,
                &["blacklisted", "identity_conflict", "not_registered"],
            ),
            Self::RecoveryPaymentReminder => MailNotificationBinding {
                world: Some("main"),
                ..MailNotificationBinding::plain(
                    MailDeliveryOrigin::SettlementRecoveryAction,
                    &["payment_overdue"],
                )
            },
            Self::OperationsAlert => MailNotificationBinding {
                body: MailNotificationField::Required,
                ..MailNotificationBinding::plain(
                    MailDeliveryOrigin::OperationsAlert,
                    &["operations_alert"],
                )
            },
            Self::LotWatch => MailNotificationBinding {
                body: MailNotificationField::Required,
                ..MailNotificationBinding::plain(MailDeliveryOrigin::LotWatch, &["outbid"])
            },
        }
    }
}

/// `auction_equipment_rejected` 的结果码闭集，逐项投影自 [`EquipmentRejectionReason::ALL`]：
/// 新增或保留历史原因只改枚举，模板表不再手写第二份清单。
const EQUIPMENT_REJECTION_RESULT_CODES: &[&str] = &{
    let mut codes = [""; EquipmentRejectionReason::ALL.len()];
    let mut index = 0;
    while index < codes.len() {
        codes[index] = EquipmentRejectionReason::ALL[index].as_str();
        index += 1;
    }
    codes
};

/// 通知模板对一个可选载荷字段的要求。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MailNotificationField {
    /// 必须出现：登录 key 引用是非 nil 用户 ID；冻结正文满足 [`valid_notification_body`]。
    Required,
    /// 可以省略；出现时与 `Required` 同一格式。
    Optional,
    /// 必须省略。
    Forbidden,
}

impl MailNotificationField {
    fn admits_user_key(self, user_key_user_id: Option<Uuid>) -> bool {
        match self {
            Self::Required => user_key_user_id.is_some_and(|user_id| !user_id.is_nil()),
            Self::Optional => user_key_user_id.is_none_or(|user_id| !user_id.is_nil()),
            Self::Forbidden => user_key_user_id.is_none(),
        }
    }

    fn admits_body(self, body: Option<&str>) -> bool {
        match self {
            Self::Required => valid_notification_body(body),
            Self::Optional => body.is_none() || valid_notification_body(body),
            Self::Forbidden => body.is_none(),
        }
    }
}

/// 通知模板的投递约束，见 [`MailNotificationTemplate::binding`]。
///
/// 只约束与模板绑定的字段；`origin_id` 来源身份、`external_mail_id` 前缀、资产与来源 × 操作
/// 组合等其余载荷口径由 [`MailDeliveryShape`](super::MailDeliveryShape) 统一判定。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MailNotificationBinding {
    /// 唯一可以使用该模板的 delivery 来源。
    pub origin: MailDeliveryOrigin,
    /// `result_code` 闭集。
    pub result_codes: &'static [&'static str],
    /// 登录 key 引用 `user_key_user_id`；只有寄送登录 key 的模板需要。
    pub user_key: MailNotificationField,
    /// 冻结正文；正文在创建时冻结的模板必须携带，装备拒收说明用它携带点名的装备清单。
    pub body: MailNotificationField,
    /// 固定投递世界；`None` 表示由来源决定 main 或 isekai。
    pub world: Option<&'static str>,
}

impl MailNotificationBinding {
    /// 不带 key 与冻结正文、不限世界的模板约束。
    const fn plain(origin: MailDeliveryOrigin, result_codes: &'static [&'static str]) -> Self {
        Self {
            origin,
            result_codes,
            user_key: MailNotificationField::Forbidden,
            body: MailNotificationField::Forbidden,
            world: None,
        }
    }

    /// 来源、固定世界、结果码、登录 key 引用与冻结正文全部落在模板约束内。入队校验、资产
    /// 冲突排除与发送前解码同一口径。
    pub fn admits(&self, fields: MailNotificationFields<'_>) -> bool {
        self.origin.as_str() == fields.origin
            && self.world.is_none_or(|world| world == fields.world)
            && fields.result_code.is_some_and(|code| self.result_codes.contains(&code))
            && self.user_key.admits_user_key(fields.user_key_user_id)
            && self.body.admits_body(fields.body)
    }
}

/// 一封通知中由模板约束的字段；调用方从命令或已解码载荷投影后交给 [`MailNotificationBinding`]。
#[derive(Debug, Clone, Copy)]
pub struct MailNotificationFields<'a> {
    /// `deliveries.origin_kind`。
    pub origin: &'a str,
    pub world: &'a str,
    pub result_code: Option<&'a str>,
    pub user_key_user_id: Option<Uuid>,
    /// 冻结正文（命令的 `notification_body`、载荷的 `body`）。
    pub body: Option<&'a str>,
}

/// 由业务 owner 生成的无密文 MoogleMail delivery 命令。
#[derive(Debug, Clone)]
pub struct MailDeliveryCommand {
    pub command_id: CommandId,
    pub request_hash: RequestHash,
    pub origin: MailDeliveryOrigin,
    pub origin_id: String,
    pub operation: MailDeliveryOperation,
    pub world_id: String,
    pub external_mail_id: String,
    pub recipient: String,
    pub template: Option<MailNotificationTemplate>,
    pub result_code: Option<String>,
    /// 发送登录 key 的通知使用的非 nil 用户 ID 引用；哪些模板必需由
    /// [`MailNotificationTemplate::binding`] 决定，其他模板必须省略。
    pub user_key_user_id: Option<Uuid>,
    pub credits: i64,
    pub cod: i64,
    pub attachment_ids: Vec<String>,
    /// 创建时冻结的通知正文；哪些模板必需由 [`MailNotificationTemplate::binding`] 决定，
    /// 其他 delivery 必须省略。
    pub notification_body: Option<String>,
}

/// 冻结通知正文的格式：非空、无首尾空白、不超过 16 KiB，控制字符只允许换行与制表；
/// 入队、存储重放核对与发送前校验共用同一规则。
pub fn valid_notification_body(value: Option<&str>) -> bool {
    value.is_some_and(|value| {
        !value.is_empty()
            && value.len() <= (16 << 10)
            && value == value.trim()
            && !value
                .chars()
                .any(|character| character.is_control() && !matches!(character, '\n' | '\r' | '\t'))
    })
}

/// 换季提醒 `external_mail_id` 的固定前缀；其后是冻结的赛季边界。
const SEASON_REMINDER_MAIL_ID_PREFIX: &str = "season-end:";

/// 换季提醒的 `external_mail_id`：固定前缀加规范 UTC RFC 3339 边界，秒精度保持既有写法。
/// 发送围栏与预检退役的 SQL 按这一写法解析边界。
pub fn season_reminder_mail_id(boundary: Timestamp) -> String {
    format!(
        "{SEASON_REMINDER_MAIL_ID_PREFIX}{}",
        boundary.to_rfc3339_opts(SecondsFormat::AutoSi, true)
    )
}

/// [`season_reminder_mail_id`] 的唯一规范校验；入队、存储核对、资产冲突排除与发送前解码共用。
/// 其他时区、非规范小数精度或小写分隔符等写法一律失败关闭。
pub fn valid_season_reminder_mail_id(value: &str) -> bool {
    value.strip_prefix(SEASON_REMINDER_MAIL_ID_PREFIX).is_some_and(|boundary| {
        Timestamp::parse_from_rfc3339(boundary)
            .is_ok_and(|parsed| season_reminder_mail_id(parsed) == value)
    })
}

/// MoogleMail delivery 入队后的安全结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MailDeliveryResult {
    pub delivery_id: Uuid,
}

/// 说明信模板闭集：拒收说明与换绑结果共用同一发件人预算。
pub const EXPLANATION_NOTICE_TEMPLATES: &[&str] = &[
    "auction_assets_rejected",
    "auction_no_attachments",
    "auction_equipment_rejected",
    "unknown_assets_rejected",
    "user_assets_rejected",
    "rebind_result",
];

/// 按发件人窗口建立说明信预算；`window_seconds` 由调用方按配置校验后传入。
pub fn explanation_notice_limit(
    window_seconds: u64,
    maximum: u32,
    now: Timestamp,
) -> MailNoticeLimit {
    let seconds = i64::try_from(window_seconds).unwrap_or(604_800).clamp(60, 604_800);
    MailNoticeLimit {
        templates: EXPLANATION_NOTICE_TEMPLATES,
        since: now - auction_time::Duration::seconds(seconds),
        maximum,
    }
}

/// 回信预算：在 `since` 之后该收件人已入队的 `templates` 数量达到 `maximum` 时不再入队。
/// 模板集合由应用层决定；storage 只按 payload 中冻结的模板名计数，因此不复制业务策略。
#[derive(Debug, Clone, Copy)]
pub struct MailNoticeLimit {
    pub templates: &'static [&'static str],
    pub since: Timestamp,
    /// 0 表示不限制。
    pub maximum: u32,
}

impl MailNoticeLimit {
    pub fn counts(self, template: MailNotificationTemplate) -> bool {
        self.templates.contains(&template.as_str())
    }
}

/// 受预算约束的入队结果；被抑制时不产生 delivery 行，由调用方在命令与审计中记录原因。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MailNoticeEnqueue {
    Enqueued(MailDeliveryResult),
    Suppressed,
}

/// recovery delivery 激活时使用的稳定身份。
/// prepare 属于 delivery 行本身的幂等身份；activate 属于 recovery action 的第二个本地事务
/// 边界。两者分开保存，才能在 delivery 已经进入 pending 而 action 尚未写回时安全重放。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MailDeliveryActivation {
    pub delivery_id: Uuid,
    pub prepare_command_id: CommandId,
    pub prepare_request_hash: RequestHash,
    pub activate_command_id: CommandId,
    pub activate_request_hash: RequestHash,
    pub activated_at: Timestamp,
}

/// MoogleMail delivery outbox 入队端口。
pub trait MailDeliveryEnqueuer: Send + Sync {
    fn enqueue(&self, command: MailDeliveryCommand) -> ApplicationFuture<'_, MailDeliveryResult>;

    /// 在同一 Serializable 事务内先计数再入队；达到预算时返回 [`MailNoticeEnqueue::Suppressed`]。
    /// 计数按收件人不区分 ASCII 大小写与 payload 中冻结的模板名，和入队必须同事务完成，
    /// 避免并发入站邮件在同一窗口内一起越过上限。
    fn enqueue_within_limit(
        &self,
        command: MailDeliveryCommand,
        limit: MailNoticeLimit,
    ) -> ApplicationFuture<'_, MailNoticeEnqueue>;

    /// 只读恢复旧版已准备但尚未关联 action 的同邮件投递；完整负载不符必须失败关闭。
    /// 返回 None 只表示该旧命令尚不存在，或已绑定另一次退件，调用者才能准备新轮次。
    /// 未装配查询能力的实现明确拒绝，不能把未知当作原投递不存在。
    fn find_recovery_preparation(
        &self,
        _command: MailDeliveryCommand,
    ) -> ApplicationFuture<'_, Option<MailDeliveryResult>> {
        Box::pin(async {
            Err(crate::errors::ApplicationError::CapabilityUnavailable(
                "recovery preparation lookup",
            ))
        })
    }

    /// 以 prepared 状态写入 recovery delivery；普通通知仍直接进入 pending。
    fn prepare_recovery(
        &self,
        command: MailDeliveryCommand,
    ) -> ApplicationFuture<'_, MailDeliveryResult>;

    /// 将已校验的 recovery delivery 从 prepared 激活为可领取的 pending。
    fn activate_recovery(
        &self,
        activation: MailDeliveryActivation,
    ) -> ApplicationFuture<'_, MailDeliveryResult>;
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use auction_time::Timestamp;
    use uuid::Uuid;

    use super::{
        EQUIPMENT_REJECTION_RESULT_CODES, MailDeliveryOrigin, MailNotificationField,
        MailNotificationFields, MailNotificationTemplate, season_reminder_mail_id,
        valid_season_reminder_mail_id,
    };
    use crate::ports::mail::EquipmentRejectionReason;

    /// 按模板表生成的合法字段；`code` 取自该模板的结果码闭集。
    fn canonical(template: MailNotificationTemplate, code: &str) -> MailNotificationFields<'_> {
        let binding = template.binding();
        MailNotificationFields {
            origin: binding.origin.as_str(),
            world: binding.world.unwrap_or("main"),
            result_code: Some(code),
            user_key_user_id: (binding.user_key == MailNotificationField::Required)
                .then(|| Uuid::from_u128(7)),
            body: (binding.body == MailNotificationField::Required).then_some("Frozen notice body"),
        }
    }

    #[test]
    fn template_names_round_trip_through_from_name() {
        let names = MailNotificationTemplate::ALL
            .into_iter()
            .map(MailNotificationTemplate::as_str)
            .collect::<HashSet<_>>();
        assert_eq!(names.len(), MailNotificationTemplate::ALL.len(), "模板名不得重复");
        for template in MailNotificationTemplate::ALL {
            assert_eq!(MailNotificationTemplate::from_name(template.as_str()), Some(template));
        }
        // 论坛回执已退役且线上无历史行：表外模板名一律无法解析，由各调用方失败关闭。
        for unknown in
            ["", "LOT_WATCH", "lot_watch ", "settlement_payment_reminder", "forum_auction_notice"]
        {
            assert_eq!(MailNotificationTemplate::from_name(unknown), None, "{unknown}");
        }
    }

    #[test]
    fn origin_names_are_unique() {
        let names = MailDeliveryOrigin::ALL
            .into_iter()
            .map(MailDeliveryOrigin::as_str)
            .collect::<HashSet<_>>();
        assert_eq!(names.len(), MailDeliveryOrigin::ALL.len(), "来源名不得重复");
    }

    /// 每个模板只接受表中的来源、结果码、key 引用、冻结正文与固定世界；任一字段越界都拒绝。
    #[test]
    fn binding_admits_exactly_the_bound_shape() {
        for template in MailNotificationTemplate::ALL {
            let binding = template.binding();
            let codes = binding.result_codes.iter().copied().collect::<HashSet<_>>();
            assert!(!codes.is_empty(), "{template:?} 必须有结果码闭集");
            assert_eq!(codes.len(), binding.result_codes.len(), "{template:?} 结果码重复");
            for code in binding.result_codes {
                let fields = canonical(template, code);
                assert!(binding.admits(fields), "{template:?}/{code}");
            }
            let valid = canonical(template, binding.result_codes[0]);
            let mut invalid = vec![
                MailNotificationFields { result_code: None, ..valid },
                MailNotificationFields { result_code: Some("unknown_result_code"), ..valid },
            ];
            invalid.extend(
                MailDeliveryOrigin::ALL
                    .into_iter()
                    .filter(|origin| *origin != binding.origin)
                    .map(|origin| MailNotificationFields { origin: origin.as_str(), ..valid }),
            );
            match binding.user_key {
                MailNotificationField::Required => invalid.extend([
                    MailNotificationFields { user_key_user_id: None, ..valid },
                    MailNotificationFields { user_key_user_id: Some(Uuid::nil()), ..valid },
                ]),
                MailNotificationField::Optional => invalid
                    .push(MailNotificationFields { user_key_user_id: Some(Uuid::nil()), ..valid }),
                MailNotificationField::Forbidden => invalid.push(MailNotificationFields {
                    user_key_user_id: Some(Uuid::from_u128(7)),
                    ..valid
                }),
            }
            match binding.body {
                MailNotificationField::Required => invalid.extend([
                    MailNotificationFields { body: None, ..valid },
                    MailNotificationFields { body: Some(" padded body "), ..valid },
                ]),
                MailNotificationField::Optional => {
                    let listed = MailNotificationFields { body: Some("Listed items"), ..valid };
                    assert!(binding.admits(listed), "{template:?} 可以携带正文");
                    invalid.push(MailNotificationFields { body: Some(" padded body "), ..valid });
                }
                MailNotificationField::Forbidden => {
                    invalid.push(MailNotificationFields { body: Some("Injected body"), ..valid });
                }
            }
            if let Some(world) = binding.world {
                let other = if world == "main" { "isekai" } else { "main" };
                invalid.push(MailNotificationFields { world: other, ..valid });
            }
            for fields in invalid {
                assert!(!binding.admits(fields), "{template:?} 必须拒绝 {fields:?}");
            }
        }
    }

    /// 拒收说明的结果码闭集逐项等于拒收原因枚举，含与模板同名的通用原因。
    #[test]
    fn equipment_rejection_codes_are_projected_from_the_reason_enum() {
        let projected = EquipmentRejectionReason::ALL.map(EquipmentRejectionReason::as_str);
        assert_eq!(EQUIPMENT_REJECTION_RESULT_CODES, projected.as_slice());
        let binding = MailNotificationTemplate::AuctionEquipmentRejected.binding();
        assert_eq!(binding.result_codes, projected.as_slice());
        assert!(binding.result_codes.contains(&EquipmentRejectionReason::Unverified.as_str()));
        assert_eq!(
            EquipmentRejectionReason::Unverified.as_str(),
            MailNotificationTemplate::AuctionEquipmentRejected.as_str()
        );
    }

    #[test]
    fn season_reminder_mail_id_accepts_only_its_canonical_form() {
        let boundary = Timestamp::from_ymd_hms(2026, 11, 1, 9, 0, 0).expect("合法时刻");
        let canonical = season_reminder_mail_id(boundary);
        assert_eq!(canonical, "season-end:2026-11-01T09:00:00Z");
        assert!(valid_season_reminder_mail_id(&canonical));
        for value in [
            "season-end:fixture",
            "season-end:",
            "season-end:2026-13-45T25:61:61Z",
            "season-end:2026-02-30T09:00:00Z",
            "season-end:2026-11-01T09:00:00+00:00",
            "season-end:2026-11-01T18:00:00+09:00",
            "season-end:2026-11-01T09:00:00.000Z",
            "season-end:2026-11-01 09:00:00Z",
            "season-end:2026-11-01t09:00:00z",
            "2026-11-01T09:00:00Z",
            "Season-End:2026-11-01T09:00:00Z",
        ] {
            assert!(!valid_season_reminder_mail_id(value), "{value}");
        }
    }

    #[test]
    fn season_reminder_mail_id_preserves_canonical_subseconds() {
        let boundary = Timestamp::parse_from_rfc3339("2026-11-01T09:00:00.123456789Z")
            .expect("含纳秒的边界有效");
        let canonical = season_reminder_mail_id(boundary);
        assert_eq!(canonical, "season-end:2026-11-01T09:00:00.123456789Z");
        assert!(valid_season_reminder_mail_id(&canonical));
        assert!(!valid_season_reminder_mail_id("season-end:2026-11-01T09:00:00.000Z"));
    }
}
