//! 代管 position 状态与整封精确 Take 证明类型。
//!
//! 取得证明永远是整封的：少一项、多一项、重复 marker、同名无法唯一配对、错 fence、
//! 错正文或仅 MID 消失都不授予处分权。

use uuid::Uuid;

use crate::delivery::OriginalMailKey;

/// position 的独立投影状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PositionState {
    /// 已接受，等待精确 Take。
    AwaitingTake,
    /// 已取得实物，处于 Bot 代管。
    InCustody,
    /// 已由合同承诺给买家。
    Committed,
    /// 派发在途。
    InTransit,
    /// 证明冲突或结果未知，等待核对。
    Reconcile,
    /// 已交接给合法领取人。
    HandedOver,
    /// 旧季结束，保留历史。
    SeasonEnded,
    /// 已确认损失。
    Lost,
}

impl PositionState {
    /// 全部状态；迁移与持久化闭集必须逐项对应。
    pub const ALL: [Self; 8] = [
        Self::AwaitingTake,
        Self::InCustody,
        Self::Committed,
        Self::InTransit,
        Self::Reconcile,
        Self::HandedOver,
        Self::SeasonEnded,
        Self::Lost,
    ];

    /// 稳定 wire 与数据库码。
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::AwaitingTake => "awaiting_take",
            Self::InCustody => "in_custody",
            Self::Committed => "committed",
            Self::InTransit => "in_transit",
            Self::Reconcile => "reconcile",
            Self::HandedOver => "handed_over",
            Self::SeasonEnded => "season_ended",
            Self::Lost => "lost",
        }
    }

    /// 闭集解析，未知值失败关闭。
    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|state| state.as_str() == value)
    }
}

/// 验证器签收状态；未签收的形状只能核对或隔离，不授处分权。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ProofValidatorStatus {
    /// 已用真实成对样本签收。
    SignedOff,
    /// 仅有测试派生件，未签收。
    Unsigned,
}

/// 原信中的一个预期附件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExpectedAttachment {
    /// 原序号。
    pub ordinal: u32,
    /// 附件显示名。
    pub name: String,
    /// 规范 EID；同名不同件时必须提供。
    pub canonical_eid: Option<String>,
}

/// 系统 `Removed attachment:` 行中的一项。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemovedMarker {
    /// 附件显示名。
    pub name: String,
    /// marker 中可读到的规范 EID。
    pub canonical_eid: Option<String>,
}

/// 已验证的整封 Take 观察。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedMailProof {
    /// 验证器签收状态。
    pub validator_status: ProofValidatorStatus,
    /// 原信键。
    pub mail_key: OriginalMailKey,
    /// 最终决定 UUID。
    pub decision_id: Uuid,
    /// 原工作 UUID。
    pub work_id: Uuid,
    /// 原投递 UUID。
    pub delivery_id: Uuid,
    /// 原 attempt UUID。
    pub attempt_id: Uuid,
    /// 原起写 fence。
    pub fence: u64,
    /// 证据会话绑定摘要。
    pub session_binding_digest: [u8; 32],
    /// 写前冻结的整封清单摘要。
    pub expected_manifest_digest: [u8; 32],
    /// 写后观察到的清单摘要。
    pub observed_manifest_digest: [u8; 32],
    /// 写后身份与正文仍匹配。
    pub identity_body_matches: bool,
    /// 资产已空。
    pub assets_empty: bool,
    /// 资产不可再取。
    pub assets_unavailable: bool,
    /// Credits 方向与金额。
    pub credits: i64,
    /// COD 方向与金额。
    pub cod: i64,
    /// 回执方向与金额相符。
    pub receipt_direction_matches: bool,
    /// 写前冻结的逐项附件。
    pub expected_attachments: Vec<ExpectedAttachment>,
    /// 写后系统 marker。
    pub removed_markers: Vec<RemovedMarker>,
}
