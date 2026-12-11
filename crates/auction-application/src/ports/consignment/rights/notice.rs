//! 权利通知的类型：类别、处置与专用 outbox 请求。
//!
//! 权利通知不进分类开关，类别 settlement；挑战码类走专用密文 outbox，
//! 不进 `deliveries`。投递执行不在此处，本文件只定接口两端共同的值。

use uuid::Uuid;

use super::crypto::SealedChallengeSecret;
use crate::ports::consignment::ConsignmentError;

auction_domain::closed_enum! {
    /// 通知种类，对应 `deliver_right_notice` 的工作类型。
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    pub enum RightNoticeKind {
        /// 定位符指引（`locate`）：专用密文里是可核验的挑战码，不含定位符本身。
        LocatorGuidance => "locator_guide",
        /// 挑战码（`challenge`）：专用密文，传输边界解封。
        Challenge => "challenge",
        /// 损失回执。
        LossReceipt => "loss_receipt",
        /// 原权利通知。
        RightNotice => "right_notice",
    }
}

impl RightNoticeKind {
    /// 全部种类；存储层的 `c7_notice_kind_ck` 必须全部接受。
    pub const ALL: [Self; 4] =
        [Self::LocatorGuidance, Self::Challenge, Self::LossReceipt, Self::RightNotice];
}

auction_domain::closed_enum! {
    /// `deliver_right_notice` 的处置闭集。
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    pub enum RightNoticeDisposition {
        /// 已发送。
        Sent => "notice_sent",
        /// 发送结果未知；绝不自动重发，转人工对账。
        Unknown => "notice_unknown",
        /// 已抑制（身份变更、预算或关闭）。
        Suppressed => "notice_suppressed",
    }
}

/// 写入专用 outbox 的通知请求；只向冻结身份派发。
#[derive(Clone, PartialEq, Eq)]
pub struct RightNoticeRequest {
    /// 唯一工作 ID。
    pub work_id: Uuid,
    /// 种类。
    pub kind: RightNoticeKind,
    /// 冻结身份摘要；传输边界据此取回原冻结身份，改名后不发给新名字。
    pub identity_digest: [u8; 32],
    /// 关联挑战。
    pub challenge_id: Option<Uuid>,
    /// 关联权利。
    pub right_id: Option<Uuid>,
    /// 损失案件；`loss_receipt` 的目标列（outbox 要求三目标列至少一个非空）。
    pub loss_case_id: Option<Uuid>,
    /// 挑战码密文；`locator_guide` 与 `challenge` 必填，其余种类为空。
    pub sealed: Option<SealedChallengeSecret>,
}

impl RightNoticeRequest {
    /// 受检构造：携带密文的种类必须给出密文，其余种类必须为空；且 outbox 目标列
    /// （challenge/right/loss_case）至少一个非空。违者失败关闭为输入错误，
    /// 而不是等到存储 CHECK 才以通用存储错误拒绝。
    pub fn new(
        work_id: Uuid,
        kind: RightNoticeKind,
        identity_digest: [u8; 32],
        challenge_id: Option<Uuid>,
        right_id: Option<Uuid>,
        loss_case_id: Option<Uuid>,
        sealed: Option<SealedChallengeSecret>,
    ) -> Result<Self, ConsignmentError> {
        let carries_secret =
            matches!(kind, RightNoticeKind::LocatorGuidance | RightNoticeKind::Challenge);
        if carries_secret != sealed.is_some()
            || challenge_id.is_none() && right_id.is_none() && loss_case_id.is_none()
        {
            return Err(ConsignmentError::InvalidDepositRequest);
        }
        Ok(Self { work_id, kind, identity_digest, challenge_id, right_id, loss_case_id, sealed })
    }
}

auction_domain::redacted_debug!(RightNoticeRequest |v| {
    work_id,
    kind,
    challenge_id,
    right_id,
    loss_case_id,
    "sealed" => v.sealed.as_ref().map(|_| "[REDACTED]"),
    ..
});
