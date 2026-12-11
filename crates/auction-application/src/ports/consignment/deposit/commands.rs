//! 寄售收件与代管的共同命令语言：操作闭集、actor 与回执版本。

use auction_domain::UserId;
use uuid::Uuid;

/// v2 回执的固定版本。
pub const DEPOSIT_SCHEMA_VERSION: u16 = 2;

auction_domain::closed_enum! {
    [all, parse = parse]
    /// 新增操作的稳定闭集。
    ///
    /// 全部操作；wire 与持久账本闭集必须逐项对应。
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    pub enum DepositOperation {
        /// 签发或换发预约。
        IssueReservation => "issue_reservation",
        /// 退休预约。
        ExpireReservation => "expire_reservation",
        /// 首次整封决定。
        DecideEnvelope => "decide_envelope",
        /// 追加隔离观察。
        AppendQuarantineObservation => "append_quarantine_observation",
        /// 排队隔离重检。
        RecheckQuarantine => "recheck_quarantine",
        /// 解除隔离。
        ReleaseQuarantine => "release_quarantine",
        /// 提交一次资产外写起写。
        StartDispositionWrite => "start_disposition_write",
        /// 应用邮件证明。
        ApplyMailProof => "apply_mail_proof",
        /// 卖家登记撤回意愿。
        Withdraw => "withdraw",
        /// Admin 下架代管件或未代管件。
        AdminDelist => "admin_delist",
        /// 解除指定运营止售。
        ReleaseOperationsHold => "release_hold",
        /// 季前撤回通知。
        SeasonNotice => "season_notice",
        /// 关闭旧季。
        SeasonClose => "season_close",
        /// 卖家重列：把已止售的原件重新上架，新增 g+1 处分代。
        Relist => "relist",
        /// Admin 确认代管件灭失。
        ConfirmPositionLoss => "confirm_position_loss",
        /// Admin 追加损失案件的人工结果。
        RecordLossCaseOutcome => "record_loss_case_outcome",
        /// 系统追加灭失证据。
        RecordPositionLossProof => "record_position_loss_proof",
        /// 系统履行取得之前登记的撤回意愿。
        FulfillWithdrawIntent => "fulfill_withdraw_intent",
    }
}

auction_domain::closed_enum! {
    [all]
    /// v2 回执的成功处置闭集。
    ///
    /// 逐字对齐 `migrations/postgres/000134_consignment_deposit_custody.up.sql` 的
    /// `c4_valid_v2_receipt`：公开处置由 HTTP 回执返回，内部处置只进持久账本，不对外。
    /// 失败回执的 `rejected` 由共同错误路径表达，不在此成功处置闭集内。
    ///
    /// 全部成功处置；顺序为本闭集的稳定声明顺序，取值与 `c4_valid_v2_receipt` 的
    /// CASE 分支逐字一致。
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    pub enum ReceiptDisposition {
        /// 预约已签发。
        ReservationIssued => "reservation_issued",
        /// 已登记撤回意愿。
        WithdrawalRequested => "withdrawal_requested",
        /// 未代管件已关闭。
        Closed => "closed",
        /// 运营止售已设置。
        HoldSet => "hold_set",
        /// 运营止售已解除。
        HoldReleased => "hold_released",
        /// 隔离重查工作已排入。
        RecheckQueued => "recheck_queued",
        /// 隔离已解除并交给唯一 owner。
        QuarantineReleased => "quarantine_released",
        /// 隔离观察已追加。
        ObservationAppended => "observation_appended",
        /// 预约已退休。
        ReservationRetired => "reservation_retired",
        /// 整封接受。
        Accepted => "accepted",
        /// 整封退回。
        ReturnDecided => "return_decided",
        /// 空信归档。
        ArchivedEmpty => "archived_empty",
        /// 持久隔离。
        Quarantined => "quarantined",
        /// 资产起写已提交。
        WriteStarted => "write_started",
        /// 取得已证明。
        TakeProven => "take_proven",
        /// 退回已证明。
        ReturnProven => "return_proven",
        /// 证据不足或冲突，转隔离或核对。
        EvidenceQuarantined => "evidence_quarantined",
        /// 季前通知已排队。
        NoticeQueued => "notice_queued",
        /// 旧季已关闭。
        SeasonClosed => "season_closed",
        /// 直接撤回已被接受，合同与装备已绑定。
        WithdrawalAccepted => "withdrawal_accepted",
        /// 重列完成，新处分代已上架。
        Relisted => "relisted",
        /// 代管件灭失已按 position 办结。
        PositionLossRecorded => "position_loss_recorded",
        /// 损失案件的人工结果已追加。
        CaseOutcomeRecorded => "case_outcome_recorded",
        /// 灭失证据已追加。
        LossProofRecorded => "loss_proof_recorded",
        /// 可信寄售 RTS 已被接管：intake、唯一 Take 工作与终局同提交（整封首次决定的接管分支）。
        ReturnAcquired => "return_acquired",
    }
}

/// 命令 actor 的稳定分类。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DepositActor {
    /// 已认证玩家；稳定引用使用用户 UUID。
    PublicUser(UserId),
    /// 已认证 Admin；稳定引用使用认证文本。
    Admin(String),
    /// Worker 派生的系统命令。
    Worker,
    /// 自动复判等系统变体。
    System,
    /// 受限权利流程里的原浏览器；稳定引用是浏览器绑定摘要的小写十六进制。
    Browser {
        /// `hv_right_browser` 随机量的 SHA-256 摘要。
        binding_digest: [u8; 32],
    },
    /// 已验证的受限权利人；稳定引用是 `right_id`。
    RightHolder {
        /// 权利 UUID。
        right_id: Uuid,
    },
}

impl DepositActor {
    /// 规范编码使用的 actor 类型码。
    pub const fn kind(&self) -> &'static str {
        match self {
            Self::PublicUser(_) => "public_user",
            Self::Admin(_) => "admin",
            Self::Worker => "worker",
            Self::System => "system",
            Self::Browser { .. } => "browser",
            Self::RightHolder { .. } => "right_holder",
        }
    }

    /// 系统与服务引用的固定文本。
    pub const DEPOSIT_SERVICE_REF: &'static str = "consignment";
}

#[cfg(test)]
mod tests {
    use super::{DepositOperation, ReceiptDisposition};

    /// 000134 `c4_valid_v2_receipt` 的每个成功分支都必须能由应用层闭集命名；新增分支只能
    /// 同时扩这两处，避免账本与领域再次分叉。
    #[test]
    fn receipt_dispositions_match_the_database_receipt_guard() {
        let expected = [
            "reservation_issued",
            "withdrawal_requested",
            "closed",
            "hold_set",
            "hold_released",
            "recheck_queued",
            "quarantine_released",
            "observation_appended",
            "reservation_retired",
            "accepted",
            "return_decided",
            "archived_empty",
            "quarantined",
            "write_started",
            "take_proven",
            "return_proven",
            "evidence_quarantined",
            "notice_queued",
            "season_closed",
        ];
        let actual = ReceiptDisposition::ALL[..19].iter().map(|item| item.as_str());
        assert!(actual.eq(expected));
    }

    /// 恢复类处置码与操作码是 000137 `c4_valid_v2_receipt` 与账本闭集的
    /// 逐字值；由本测试钉住 wire 码，改名必须同时改迁移。
    #[test]
    fn recovery_wire_codes_are_frozen() {
        let dispositions =
            ReceiptDisposition::ALL[19..].iter().map(|item| item.as_str()).collect::<Vec<_>>();
        assert_eq!(
            dispositions,
            [
                "withdrawal_accepted",
                "relisted",
                "position_loss_recorded",
                "case_outcome_recorded",
                "loss_proof_recorded",
                "return_acquired",
            ]
        );
        let operations =
            DepositOperation::ALL[13..].iter().map(|item| item.as_str()).collect::<Vec<_>>();
        assert_eq!(
            operations,
            [
                "relist",
                "confirm_position_loss",
                "record_loss_case_outcome",
                "record_position_loss_proof",
                "fulfill_withdraw_intent",
            ]
        );
    }
}

/// 挂单在成功回执中的最小变化。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ListingStateChange {
    /// 挂单 UUID。
    pub listing_id: Uuid,
    /// 提交后的版本。
    pub listing_version: u64,
    /// 提交后的持久状态。
    pub state: auction_domain::consignment::ListingState,
}
