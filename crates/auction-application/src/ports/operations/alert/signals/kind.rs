//! 持久化告警种类闭集、稳定名称，以及每个种类的分级与重复通知间隔。

use std::fmt;
use std::time::Duration;

use serde::Serialize;

use super::severity::{OPERATIONS_ALERT_DIGEST_INTERVAL, OperationsAlertSeverity};

auction_domain::closed_enum! {
    [all, parse = parse]
    /// 持久化告警类型闭集。
    ///
    /// serde 名称与 [`Self::as_str`] 一致：signal 的 JSON 投影不得出现第二种写法。
    ///
    /// 持久化种类闭集；与迁移 005/020/085/091/095/099/101/104/110/116 的
    /// `operations_alert_signals.kind` CHECK 一致。
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
    #[serde(rename_all = "snake_case")]
    pub enum OperationsAlertKind {
        ServiceMissing => "service_missing",
        ServiceDegraded => "service_degraded",
        AuditFailure => "audit_failure",
        SourceUnavailable => "source_unavailable",
        DeliveryPending => "delivery_pending",
        DeliveryReturnedMail => "delivery_returned_mail",
        DeliveryManualReconcile => "delivery_manual_reconcile",
        FulfillmentBacklog => "fulfillment_backlog",
        FulfillmentFailed => "fulfillment_failed",
        FulfillmentManualReconcile => "fulfillment_manual_reconcile",
        /// 已寄出、只等收件人领取的履约有寄出时长达到配置阈值的（计数为超期件数）；只提醒人工跟进。
        FulfillmentCollectionOverdue => "fulfillment_collection_overdue",
        /// 已绑定原派发、尚未处理完的结算退件案件（待决定、领回中、待补寄）；按未结案案件计数，
        /// 不要求存在义务。告警确认或静音不改变案件，案件结案后由扫描关闭。
        SettlementReturnPending => "settlement_return_pending",
        /// 来源或绑定未证明的结算退件案件（untrusted/unbound 隔离、待重新核验）；只能经核对或只读
        /// 核验收口。
        SettlementReturnQuarantined => "settlement_return_quarantined",
        /// Take 结果未知的结算退件案件，作用域是具体原因
        /// （[`auction_domain::SettlementReturnTakeUnknownReason`] 的名称），通知据此带出原因类别与
        /// 处置指引；只认系统可验证证明收口，案件结案或原因改变后由扫描关闭旧作用域。
        SettlementReturnTakeUnknown => "settlement_return_take_unknown",
        RecoveryPaymentOverdue => "recovery_payment_overdue",
        /// 付款期限已过，但对应付款投递没有自动或人工发送证明；提醒已延后，需人工核对。
        RecoveryPaymentMailUnsent => "recovery_payment_mail_unsent",
        RecoveryRelistPending => "recovery_relist_pending",
        RecoveryFailed => "recovery_failed",
        RecoveryManualReconcile => "recovery_manual_reconcile",
        BalanceLow => "balance_low",
        EvidenceStale => "evidence_stale",
        /// 收件轮询停滞：本轮次心跳水位超过阈值，或连续失败次数非零。
        MailPollStalled => "mail_poll_stalled",
        /// Sent 最近一次完整枚举已达到配置页数上限的 80%。
        MailSentPageLimitApproaching => "mail_sent_page_limit_approaching",
        /// 当前凭据行失效（`status = 'invalid'`），该凭据种类没有可用行。
        CredentialInvalid => "credential_invalid",
        /// 场次结束时间已过但仍在 live，没有进入 Final。
        AuctionPhaseOverdue => "auction_phase_overdue",
        /// 慢速代理到期时间已过仍未执行。
        ProxyExpiryOverdue => "proxy_expiry_overdue",
        /// 已领取但长时间没有推进的投递（队列延迟）。
        QueueLatency => "queue_latency",
        /// 论坛主题发布失败。
        ForumSyncFailed => "forum_sync_failed",
        /// 论坛私信投递进入人工对账（发送失败）。
        ForumMessageFailed => "forum_message_failed",
        /// 论坛主题远端 HTTP 分页已达到配置上限的 80%。
        ForumTopicPageLimitApproaching => "forum_topic_page_limit_approaching",
        /// 非结算通知投递失败，或出价关注事件停滞。
        NotificationDeliveryFailed => "notification_delivery_failed",
        /// 非结算通知因邮资不足被远端拒绝。
        NotificationPostageInsufficient => "notification_postage_insufficient",
        /// 外部游戏账号长时间处于忙或不可用状态。
        AccountBusy => "account_busy",
        /// 备份目录所在文件系统低于配置的字节与比例水位。
        DiskCapacityLow => "disk_capacity_low",
        /// 最近一次定时备份终态为失败或中断。
        BackupFailed => "backup_failed",
        /// 超过固定时限没有成功的恢复演练（恢复回执或通过的迁移演练），或从未记录过。
        RestoreDrillOverdue => "restore_drill_overdue",
        /// WAL 暂存目录里存在超过固定时限仍未上传的段：归档/上传链路积压。
        WalUploadStalled => "wal_upload_stalled",
        /// 冻结的 isekai 换季边界前仍有未完成义务。
        SeasonObligationsPending => "season_obligations_pending",
        /// 装备持有与数据库应持集合存在差异。
        CustodyDrift => "custody_drift",
        /// 待付货款/退款/邮资超过最近一次新鲜余额。
        SolvencyShortfall => "solvency_shortfall",
        /// 报告从未追加或超过固定时限未更新，对账视野已失效。
        ReconciliationStale => "reconciliation_stale",
    }
}

impl OperationsAlertKind {
    /// 告警分级：付款逾期、待重列等自动恢复的等待类信号属于每日摘要；
    /// 需要立即人工介入的信号按策略冷却重复通知。
    /// 论坛发布、非结算通知失败与队列延迟都会由 Worker 自动重试或推进，重复通知只会放大
    /// 同一故障的噪声，因此并入每日摘要；邮资不足、账号忙、凭据失效与轮询停滞不会自愈。
    /// 主机侧的磁盘水位、备份失败与 WAL 积压同样不会自愈，且会阻塞 PostgreSQL 回收，
    /// 保持紧急级；它们只由 CLI 在固定观察窗口后上报，不会因一次瞬时抖动反复通知。
    pub const fn severity(self) -> OperationsAlertSeverity {
        match self {
            Self::RecoveryPaymentOverdue
            | Self::RecoveryRelistPending
            | Self::QueueLatency
            | Self::ForumSyncFailed
            | Self::NotificationDeliveryFailed
            // 长期未领取是等收件人操作的等待类信号，持续数天；资产在邮件里、系统无故障，
            // 按每日摘要提醒人工跟进，不按紧急冷却反复通知。
            | Self::FulfillmentCollectionOverdue
            // 演练逾期不影响当前服务，按每日摘要提醒即可。
            | Self::RestoreDrillOverdue => OperationsAlertSeverity::Digest,
            _ => OperationsAlertSeverity::Urgent,
        }
    }

    /// 该种类下一次重复通知的最小间隔；紧急信号沿用策略冷却，非紧急信号不短于每日摘要节奏。
    pub fn repeat_interval(self, cooldown: Duration) -> Duration {
        match self.severity() {
            OperationsAlertSeverity::Urgent => cooldown,
            OperationsAlertSeverity::Digest => cooldown.max(OPERATIONS_ALERT_DIGEST_INTERVAL),
        }
    }
}

impl fmt::Display for OperationsAlertKind {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::OperationsAlertKind;

    /// 序列化名称必须与 `as_str` 完全相同；`parse` 也必须能读回同一投影。
    #[test]
    fn serde_names_match_stable_names() {
        for kind in OperationsAlertKind::ALL {
            let encoded = serde_json::to_string(&kind).expect("告警类型必须可序列化");
            assert_eq!(encoded, format!("\"{}\"", kind.as_str()));
            assert_eq!(OperationsAlertKind::parse(kind.as_str()), Some(kind));
        }
    }
}
