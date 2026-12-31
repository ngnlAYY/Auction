//! 出站通知生命周期、失败与邮资指标端口。
//!
//! 通知种类是编译期闭集，并与 `docs/guide/mail-flows.md` 的通知目录一一对应。
//! 标签只来自这些枚举，绝不接受收件人、正文、lot 或邮件 MID 等动态值，避免把用户数据
//! 或高基数身份带进 Prometheus。记录失败只影响观测，不改变发送、抑制或退役结果。

use std::time::Duration;

use crate::ports::delivery::DELIVERY_PREFLIGHT_TIMEOUT;

/// 结算履约投递的 `deliveries.origin_kind`；它不在 `MailDeliveryOrigin` 闭集内（后者只描述
/// 邮件摄取 payload 的来源），模板键也不属于 `MailNotificationTemplate`。
const SETTLEMENT_DELIVERY_ORIGIN: &str = "settlement";

auction_domain::closed_enum! {
    [all, label, parse = from_label]
    /// 出站通知种类闭集；label 使用冻结的模板键或通知身份名。
    ///
    /// 每个变体都必须出现在 `docs/guide/mail-flows.md` 的“通知目录”表中，
    /// 由 `notification_catalog` 测试核对，新增通知时不能只加枚举而不登记。
    ///
    /// 零初始化与闭集断言使用 `ALL` 的稳定顺序；顺序与判别值一致。
    /// 稳定名称同时是指标与目录 label，也是 MoogleMail 冻结模板键（PM / 站内身份除外）。
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    pub enum NotificationKind {
        RegisterKey => "register_key",
        RegisterResult => "register_result",
        RebindResult => "rebind_result",
        RekeyKey => "rekey_key",
        RekeyResult => "rekey_result",
        AuctionAssetsRejected => "auction_assets_rejected",
        AuctionNoAttachments => "auction_no_attachments",
        AuctionEquipmentRejected => "auction_equipment_rejected",
        UnknownAssetsRejected => "unknown_assets_rejected",
        AuctionSubmissionReceipt => "auction_submission_receipt",
        AuctionSellerSummary => "auction_seller_summary",
        IsekaiSeasonReminder => "isekai_season_reminder",
        ConsignmentSeasonNotice => "consignment_season_notice",
        ConsignmentPaymentReminder => "consignment_payment_reminder",
        UserAssetsRejected => "user_assets_rejected",
        SettlementWinnerEquipmentCod => "settlement_winner_equipment_cod",
        SettlementPaymentCarrier => "settlement_payment_carrier",
        SettlementPaymentReminder => "settlement_payment_reminder",
        SettlementEquipmentHandoff => "settlement_equipment_handoff",
        SettlementSellerPayout => "settlement_seller_payout",
        SettlementBuyerRefund => "settlement_buyer_refund",
        LotWatchMail => "lot_watch",
        LotWatchPm => "lot_watch_pm",
        OperationsAlert => "operations_alert",
        ConsignmentInteractionNotice => "consignment_interaction_notice",
    }
}

impl NotificationKind {
    /// 由冻结的 delivery 载荷识别通知种类；非通知动作（Return/Take）返回 `None`。
    ///
    /// 只读取 `origin_kind`、`operation` 与 `template` 三个已校验字段，不解析正文。
    pub fn from_delivery(
        origin_kind: &str,
        operation: Option<&str>,
        template: Option<&str>,
    ) -> Option<Self> {
        if operation != Some("send") {
            return None;
        }
        // 结算履约的 origin 与模板都不在邮件摄取闭集内；只接受结算送达的六种通知，
        // 其他模板借该 origin 出现时一律不归类（Worker 终态映射另有同一判定）。
        if origin_kind == SETTLEMENT_DELIVERY_ORIGIN {
            return Self::from_template(template?).filter(|kind| kind.is_settlement());
        }
        let origin = crate::ports::mail::MailDeliveryOrigin::from_name(origin_kind)?;
        let expected_origin = template.and_then(|template| {
            crate::ports::mail::MailNotificationTemplate::from_name(template)
                .map(|template| template.binding().origin)
                .or_else(|| {
                    (template == "lot_watch_pm")
                        .then_some(crate::ports::mail::MailDeliveryOrigin::LotWatch)
                })
        });
        if expected_origin != Some(origin) {
            return None;
        }
        Self::from_template(template?)
    }

    /// 是否为结算履约送达的通知；结算 payload 的模板键不在邮件摄取闭集内。
    const fn is_settlement(self) -> bool {
        matches!(
            self,
            Self::SettlementWinnerEquipmentCod
                | Self::SettlementPaymentCarrier
                | Self::SettlementPaymentReminder
                | Self::SettlementEquipmentHandoff
                | Self::SettlementSellerPayout
                | Self::SettlementBuyerRefund
        )
    }

    /// 由 MoogleMail 冻结模板键识别通知种类。
    pub fn from_template(template: &str) -> Option<Self> {
        match template {
            // 恢复流程持久化的 payload 身份是 `recovery_payment_reminder`，
            // 正文模板键是 `settlement_payment_reminder`；两者是同一通知种类。
            "recovery_payment_reminder" => Some(Self::SettlementPaymentReminder),
            other => Self::from_label(other),
        }
    }
}

auction_domain::closed_enum! {
    [all, label]
    /// 通知生命周期阶段闭集；按通知种类各自累计。
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    pub enum NotificationStage {
        /// 已写入 outbox 或已建立渠道事实。
        Created => "created",
        /// 在 sending 围栏前失去资格或到期，从未开始外部写入。
        Retired => "retired",
        /// 被回信预算、渠道不可用或偏好拒绝而未创建。
        Suppressed => "suppressed",
        /// 外部发送取得完整证明并落库。
        Sent => "sent",
        /// 确定失败或转人工对账。
        Failed => "failed",
    }
}

auction_domain::closed_enum! {
    [all, label]
    /// 通知失败原因闭集；`send_rejected` 单独细分邮资不足。
    ///
    /// 只从 delivery 的冻结 `failure_code`、`reason_code` 与 `category` 元数据映射，
    /// 不读取远端正文或错误字符串。
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    pub enum NotificationFailure {
        SendRejected => "send_rejected",
        /// 远端 `cannot afford the postage`；是 `send_rejected` 的子集。
        InsufficientPostage => "insufficient_postage",
        RecipientNotFound => "recipient_not_found",
        RecipientIsSender => "recipient_is_sender",
        /// 进入外部写入后结果未知，转人工对账。
        WriteUnknown => "write_unknown",
        ProtocolDrift => "protocol_drift",
        /// 发送前准备或交接失败，尚未开始外部写入。
        PreflightBlocked => "preflight_blocked",
        /// sending 租约过期，结果未知。
        LeaseExpiredOutcomeUnknown => "lease_expired_outcome_unknown",
        /// 本地载荷非法，确定失败。
        InvalidPayload => "invalid_payload",
        /// 其他已确认失败；不细分未知错误文本。
        Other => "other",
    }
}

impl NotificationFailure {
    /// 由冻结的 delivery 失败字段映射闭集原因；`stage`/`category` 只做精确比较。
    pub fn from_delivery_failure(
        failure_code: &str,
        reason_code: Option<&str>,
        category: Option<&str>,
    ) -> Self {
        match failure_code {
            "send_rejected" | "send_rejected_after_stage" => match reason_code {
                Some("insufficient_postage") => Self::InsufficientPostage,
                _ => Self::SendRejected,
            },
            "recipient_not_found" => Self::RecipientNotFound,
            "recipient_is_sender" => Self::RecipientIsSender,
            // 进入发送围栏后超时、失租或成功结果无效时，Worker 写这两个码：远端结果未知。
            "write_unknown" | "gateway_outcome_unknown" | "invalid_gateway_result" => {
                Self::WriteUnknown
            }
            "preflight_unproven" => Self::ProtocolDrift,
            DELIVERY_PREFLIGHT_TIMEOUT | "preflight_blocked" => Self::PreflightBlocked,
            "lease_expired" | "lease_expired_outcome_unknown" => Self::LeaseExpiredOutcomeUnknown,
            "invalid_payload" => Self::InvalidPayload,
            "protocol_drift" => Self::ProtocolDrift,
            _ if category == Some("protocol_drift") => Self::ProtocolDrift,
            _ => Self::Other,
        }
    }
}

/// 通知指标的低基数记录端口。
///
/// 所有方法都只接受闭集枚举与数值；实现不得丢弃错误，也不得把标签值写回业务结果。
/// 进程内计数是观测近似：事务重试或回滚可能让 `created` 多于实际提交行，因此不得把
/// 这些计数用于计费、审计或幂等判断；`sent` 只在终态落库成功后记录。
pub trait NotificationRecorder: Send + Sync {
    /// 记录一次生命周期阶段（创建、退役、抑制、发送、失败）。
    fn observe_stage(&self, kind: NotificationKind, stage: NotificationStage);

    /// 记录一次失败原因；调用方同时记录 [`NotificationStage::Failed`]。
    fn observe_failure(&self, kind: NotificationKind, failure: NotificationFailure);

    /// 记录从创建到终态的送达延迟；`Retired`/`Suppressed` 不应记录。
    fn observe_delivery_latency(&self, kind: NotificationKind, latency: Duration);

    /// 累加一次已发送通知的估算邮资消耗；金额未核实时由调用方传入 0。
    fn observe_postage_estimate(&self, kind: NotificationKind, credits: u64);
}

#[derive(Debug, Default)]
struct NoopNotificationRecorder;

impl NotificationRecorder for NoopNotificationRecorder {
    fn observe_stage(&self, _kind: NotificationKind, _stage: NotificationStage) {}

    fn observe_failure(&self, _kind: NotificationKind, _failure: NotificationFailure) {}

    fn observe_delivery_latency(&self, _kind: NotificationKind, _latency: Duration) {}

    fn observe_postage_estimate(&self, _kind: NotificationKind, _credits: u64) {}
}

pub fn noop_notification_recorder() -> std::sync::Arc<dyn NotificationRecorder> {
    std::sync::Arc::new(NoopNotificationRecorder)
}

// 存储适配器把记录器保存在 `Debug` 的共享状态里；记录器只暴露闭集观测，不泄漏业务数据。
impl std::fmt::Debug for dyn NotificationRecorder {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("NotificationRecorder")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kind_order_matches_discriminants_and_labels_are_unique() {
        let mut labels = std::collections::BTreeSet::new();
        for (index, kind) in NotificationKind::ALL.into_iter().enumerate() {
            assert_eq!(kind as usize, index, "NotificationKind::ALL 顺序必须与判别值一致");
            assert!(labels.insert(kind.label()), "通知种类 label 不得重复");
            assert_eq!(NotificationKind::from_template(kind.label()), Some(kind));
        }
        let mut stages = std::collections::BTreeSet::new();
        for (index, stage) in NotificationStage::ALL.into_iter().enumerate() {
            assert_eq!(stage as usize, index);
            assert!(stages.insert(stage.label()));
        }
        let mut failures = std::collections::BTreeSet::new();
        for (index, failure) in NotificationFailure::ALL.into_iter().enumerate() {
            assert_eq!(failure as usize, index);
            assert!(failures.insert(failure.label()));
        }
    }

    #[test]
    fn delivery_mapping_only_accepts_send_notifications() {
        assert_eq!(
            NotificationKind::from_delivery("lot_watch", Some("send"), Some("lot_watch")),
            Some(NotificationKind::LotWatchMail)
        );
        assert_eq!(
            NotificationKind::from_delivery(
                "operations_alert",
                Some("send"),
                Some("operations_alert")
            ),
            Some(NotificationKind::OperationsAlert)
        );
        assert_eq!(
            NotificationKind::from_delivery("mail_intake", Some("send"), Some("register_key")),
            Some(NotificationKind::RegisterKey)
        );
        // Return/Take 不是通知，未知模板也不能隐式归类。
        assert_eq!(
            NotificationKind::from_delivery("mail_intake", Some("return"), Some("register_key")),
            None
        );
        assert_eq!(
            NotificationKind::from_delivery("settlement", Some("send"), Some("unknown")),
            None
        );
        assert_eq!(NotificationKind::from_delivery("settlement", Some("send"), None), None);
        // 结算履约的六种通知由 "settlement" origin 送达；其他模板不能借该 origin 归类。
        assert_eq!(
            NotificationKind::from_delivery(
                "settlement",
                Some("send"),
                Some("settlement_seller_payout"),
            ),
            Some(NotificationKind::SettlementSellerPayout)
        );
        assert_eq!(
            NotificationKind::from_delivery("settlement", Some("send"), Some("register_key")),
            None
        );
        // 已退役的论坛回执不再是通知种类，残留模板名与其他未知模板一样不归类。
        assert_eq!(NotificationKind::from_template("forum_auction_notice"), None);
    }

    #[test]
    fn failure_mapping_splits_insufficient_postage() {
        assert_eq!(
            NotificationFailure::from_delivery_failure(
                "send_rejected",
                Some("insufficient_postage"),
                Some("write_rejected")
            ),
            NotificationFailure::InsufficientPostage
        );
        assert_eq!(
            NotificationFailure::from_delivery_failure("send_rejected", None, None),
            NotificationFailure::SendRejected
        );
        assert_eq!(
            NotificationFailure::from_delivery_failure("send_rejected_after_stage", None, None),
            NotificationFailure::SendRejected
        );
        assert_eq!(
            NotificationFailure::from_delivery_failure(
                "unknown_code",
                None,
                Some("protocol_drift")
            ),
            NotificationFailure::ProtocolDrift
        );
        assert_eq!(
            NotificationFailure::from_delivery_failure("unknown_code", None, None),
            NotificationFailure::Other
        );
        for code in ["write_unknown", "gateway_outcome_unknown", "invalid_gateway_result"] {
            assert_eq!(
                NotificationFailure::from_delivery_failure(code, None, Some("gateway_error")),
                NotificationFailure::WriteUnknown,
                "{code}"
            );
        }
    }
}
