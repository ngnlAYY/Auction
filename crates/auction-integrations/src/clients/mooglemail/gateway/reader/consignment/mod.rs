//! 寄售来信读取的结果闭集与绑定认证会话的观察（Bot UID、完整玩家名、世界与凭据代际），
//! 以及同一会话内的处置写前准备。
//!
//! 读失败只有闭集分类；临时限流、战斗、allowlist 与无法建立 UID 保留 pending，
//! 认证成功但清单不明则返回带未判标记的观察，绝不变成普通空信。

use std::sync::Arc;
use std::time::Instant;

use auction_application::mail::MailEquipmentAttachment;
use auction_application::settlement::{InternalEvidenceError, MailAccountEvidenceBinding};
use auction_domain::EquipmentKey;
use auction_domain::consignment::{LegacyAuctionOwner, SenderIdentity};
use auction_time::Timestamp;
use uuid::Uuid;

use super::super::credentials::MoogleMailCredentialSession;
use crate::clients::mooglemail::MoogleMailOperation;
use crate::clients::mooglemail::MoogleMailTarget;
use crate::clients::mooglemail::MoogleMailWorld;
use crate::clients::mooglemail::gateway::MoogleMailGateway;
use crate::clients::mooglemail::parser::{
    ConsignmentDetailObservation, FrozenMailManifest, MoogleMailActionState,
    parse_frozen_consignment_detail,
};
use crate::clients::mooglemail::transport::{
    DispositionAction, DispositionRequest, NotSentReason, PrepareNotSent, manifest_matches,
};

mod prepared;

pub use prepared::PreparedConsignmentDisposition;

auction_domain::closed_enum! {
    /// 寄售读取保持 pending 的闭集原因。
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    pub enum ConsignmentReadPending {
        /// 临时限流或证据预算暂时耗尽。
        RateLimited => "rate_limited",
        /// 账号处于战斗页。
        AccountBusy => "account_busy",
        /// 完整发件人未通过既有 allowlist。
        AllowlistDenied => "allowlist_denied",
        /// 尚不能建立认证 UID、完整玩家名或世界绑定。
        AuthenticatedUidUnavailable => "authenticated_uid_unavailable",
        /// 网络、超时、会话失效等暂时不可读。
        TransientReadUnavailable => "transient_read_unavailable",
    }
}

/// 一次寄售读取的结果闭集。
#[derive(Debug)]
pub enum ConsignmentReadOutcome {
    /// 已认证并形成受控观察；未判标记在观察内部。
    Observed(Box<BoundConsignmentObservation>),
    /// 保留原 pending 定位，稍后重读。
    Pending(ConsignmentReadPending),
}

/// 绑定到认证会话的寄售原观察。
pub struct BoundConsignmentObservation {
    pub(super) observation: ConsignmentDetailObservation,
    pub(super) binding: MailAccountEvidenceBinding,
    pub(super) remote_observation_id: Uuid,
    pub(super) observed_at: Timestamp,
}

auction_domain::redacted_debug!(BoundConsignmentObservation {
    observation,
    binding,
    remote_observation_id,
    observed_at,
});

impl BoundConsignmentObservation {
    /// 原始观察。
    pub fn observation(&self) -> &ConsignmentDetailObservation {
        &self.observation
    }

    /// 装备附件与短生命周期 key；只供寄件补证读取装备页。
    pub fn equipment_attachments(&self) -> Vec<MailEquipmentAttachment> {
        self.observation
            .items
            .iter()
            .filter_map(|item| {
                let external_equipment_id = item.canonical_eid.clone()?;
                let key = EquipmentKey::new(item.key.as_ref()?.expose()).ok()?;
                Some(MailEquipmentAttachment { external_equipment_id, key })
            })
            .collect()
    }

    /// 认证会话绑定。
    pub fn binding(&self) -> &MailAccountEvidenceBinding {
        &self.binding
    }

    /// 远端观察身份；同 K、同清单重放得到同一值。
    pub fn remote_observation_id(&self) -> Uuid {
        self.remote_observation_id
    }

    /// 本次读取时刻。
    pub fn observed_at(&self) -> Timestamp {
        self.observed_at
    }

    /// 会话绑定摘要；进入 v2 命令与持久观察。
    pub fn session_binding_digest(&self) -> [u8; 32] {
        self.binding.digest
    }

    /// 完全可证明时的冻结清单；未判形状返回 `None`。
    pub fn frozen_manifest(&self) -> Option<FrozenMailManifest> {
        self.observation.frozen_manifest()
    }

    /// 结合既往认证身份判断同名换 UID、改名续办或无法证明。
    pub fn mailbox_identity(
        &self,
        previous: Option<&MailAccountEvidenceBinding>,
    ) -> SenderIdentity {
        if self.observation.recipient != self.binding.player_name {
            return SenderIdentity::Unverified;
        }
        match previous {
            Some(previous)
                if previous.player_name == self.binding.player_name
                    && previous.authenticated_uid != self.binding.authenticated_uid =>
            {
                SenderIdentity::SameNameDifferentUid
            }
            Some(previous)
                if previous.authenticated_uid == self.binding.authenticated_uid
                    && previous.player_name != self.binding.player_name =>
            {
                SenderIdentity::Verified
            }
            Some(previous)
                if previous.authenticated_uid != self.binding.authenticated_uid
                    && previous.player_name != self.binding.player_name =>
            {
                SenderIdentity::Unverified
            }
            _ => SenderIdentity::Verified,
        }
    }

    /// 转成寄售领域观察；旧拍卖 owner 由应用层先运行拍卖路由后填入。
    pub fn to_envelope_observation(
        &self,
        observation_id: Uuid,
        previous: Option<&MailAccountEvidenceBinding>,
        legacy_auction_owner: Option<LegacyAuctionOwner>,
    ) -> auction_domain::consignment::EnvelopeObservation {
        self.observation.to_envelope_observation(
            observation_id,
            self.binding.digest,
            self.mailbox_identity(previous),
            self.observation.system_rts(),
            legacy_auction_owner,
        )
    }
}

impl MoogleMailGateway {
    /// 为一次已授权的寄售处置准备同一认证会话与写前清单。
    ///
    /// 不变量 4、5：本方法不发出 POST；调用方取得许可后只能把本值交给
    /// [`execute_prepared_consignment_disposition`](crate::clients::mooglemail::execute_prepared_consignment_disposition)。
    ///
    /// 失败值另带“是否页面结论”（[`PrepareNotSent::page_verdict`]）：只有页面读得出来、而它与
    /// 冻结清单或动作前提确凿不符时为真；请求形状、截止、会话、身份证据、读取与解析失败都为假，
    /// 调用方不得把后者当成“信变了”（不变量 6：证据不足时不下终局结论）。
    pub async fn prepare_consignment_disposition(
        self: &Arc<Self>,
        request: DispositionRequest,
        deadline: Instant,
    ) -> Result<PreparedConsignmentDisposition, PrepareNotSent> {
        if !request.validate() {
            return Err(PrepareNotSent::unread(NotSentReason::RequestInvalid));
        }
        if deadline <= Instant::now() {
            return Err(PrepareNotSent::unread(NotSentReason::DeadlineExpired));
        }
        let world = request.target().frozen.world;
        let operation = disposition_operation(request.action());
        let session = self
            .credentials
            .begin_exclusive(world, operation)
            .await
            .map_err(|error| PrepareNotSent::unread(map_disposition_read_error(error)))?;
        // 身份证据没证明出来不等于“身份变了”：失败的是会话，不是页面。
        let binding = self
            .read_identity_in_session(&session, world, deadline)
            .await
            .map_err(|error| PrepareNotSent::unread(map_identity_error(error)))?;
        let (observation, _action_state, _target) =
            read_disposition_page_classified(self, &session, &request).await?;
        if !manifest_matches(&request.target().frozen, &observation) {
            return Err(PrepareNotSent {
                reason: NotSentReason::ManifestChanged,
                page_verdict: manifest_judgeable(&observation),
            });
        }
        // 清单已与冻结值逐项相等，页面读得出来：收件人、世界与动作前提不符都是页面结论。
        preflight_action(&request, &observation, &binding).map_err(PrepareNotSent::page)?;
        session
            .check_internal_current(deadline)
            .await
            .map_err(|error| PrepareNotSent::unread(map_identity_error(error)))?;
        Ok(PreparedConsignmentDisposition {
            gateway: Arc::clone(self),
            session,
            request,
            binding,
            observed_manifest_digest: observation.manifest_digest(),
            deadline,
        })
    }
}

/// 清单不符时，页面上的清单本身是否读得出来（不符才算对页面的否定结论）。
///
/// 不直接用 `frozen_manifest().is_some()`：主题变化会让 `list_detail_consistent` 为假，而那正是
/// 一种确凿的不符。这里要求页面的世界声明读得出且就是本世界、动作区、收发件人、主题与正文可读
/// （寄售派发与系统退件的正文从不为空，读不出的正文记为空串），未判标记全清，Credits 与 COD
/// 都有值。世界声明文案漂移、装备键脚本读不出、数量对不上之类的解析降级都落在“读不出”，
/// 不得被当成“信变了”（不变量 6）；写前重读的列表侧世界声明由冻结清单合成，不必另查。
fn manifest_judgeable(observation: &ConsignmentDetailObservation) -> bool {
    observation.world_marker == Some(observation.world)
        && observation.actions_proven
        && !observation.sender.is_empty()
        && !observation.recipient.is_empty()
        && !observation.subject.is_empty()
        && !observation.body.is_empty()
        && !observation.unknown_attachment
        && !observation.asset_count_unknown
        && !observation.duplicate_raw_eid
        && !observation.canonical_alias_ambiguous
        && observation.credits.is_some()
        && observation.cod.is_some()
}

async fn read_disposition_page(
    gateway: &MoogleMailGateway,
    session: &MoogleMailCredentialSession,
    request: &DispositionRequest,
) -> Result<(ConsignmentDetailObservation, MoogleMailActionState, MoogleMailTarget), NotSentReason>
{
    read_disposition_page_classified(gateway, session, request)
        .await
        .map_err(|not_sent| not_sent.reason)
}

/// 读取并解析处置目标页；失败值区分“没读到可解析的页面”与“页面结论”。
async fn read_disposition_page_classified(
    gateway: &MoogleMailGateway,
    session: &MoogleMailCredentialSession,
    request: &DispositionRequest,
) -> Result<(ConsignmentDetailObservation, MoogleMailActionState, MoogleMailTarget), PrepareNotSent>
{
    let frozen = &request.target().frozen;
    let world = frozen.world;
    let target = gateway
        .client
        .detail(world, &frozen.external_mail_id)
        .map_err(|error| PrepareNotSent::unread(map_disposition_read_error(error)))?;
    let document = gateway
        .client
        .get(&target, session.cookie())
        .await
        .map_err(|error| PrepareNotSent::unread(map_disposition_read_error(error)))?;
    // 主题按观察持久的摘要精确比对；冻结清单不携带主题文本（不变量 5、6）。
    let observation = parse_frozen_consignment_detail(&document, world, frozen);
    // 动作区解析不出（含“有附件但不可领取”、系统发件人带清单外资产等被解析器直接拒绝的形状）
    // 不是页面结论：解析器不区分“页面如此”与“格式变了”。
    let action_state = gateway
        .parser
        .parse_action_state(&document, world)
        .map_err(|error| PrepareNotSent::unread(action_unavailable(error)))?;
    // 寄售清单只含装备与 Credits；页面出现其他资产时保持既有口径，按动作不可用处理。
    if !action_state.other_assets.is_empty() {
        return Err(PrepareNotSent::page(NotSentReason::ActionUnavailable));
    }
    Ok((observation, action_state, target))
}

fn preflight_action(
    request: &DispositionRequest,
    observation: &ConsignmentDetailObservation,
    binding: &MailAccountEvidenceBinding,
) -> Result<(), NotSentReason> {
    if observation.recipient != binding.player_name
        || MoogleMailWorld::from(binding.world) != observation.world
    {
        return Err(NotSentReason::IdentityChanged);
    }
    match request.action() {
        DispositionAction::Take => {
            // 不变量 6：领取带 COD 的邮件会由 Bot 支付该 COD；寄售 Take（首次接受、隔离解除、
            // 退件接管）一律要求原信 COD 为 0，读不出也按非 0 处理，与寄件接受规则同向。
            if !observation.claimable
                || observation.mail_state != Some(1)
                || observation.unknown_attachment
                || observation.cod != Some(0)
            {
                return Err(NotSentReason::ActionUnavailable);
            }
        }
        DispositionAction::Return => {
            // 不变量 6：系统退件的发件人是 `MoogleMail`，Return 不会把资产寄还任何玩家；
            // 即使页面带 Return 按钮也不外写，留给人工核对。
            if !observation.returnable || observation.system_rts() {
                return Err(NotSentReason::ActionUnavailable);
            }
        }
    }
    Ok(())
}

fn same_binding(
    expected: &MailAccountEvidenceBinding,
    actual: &MailAccountEvidenceBinding,
) -> bool {
    expected.same_account(actual)
        && expected.world == actual.world
        && expected.authenticated_uid == actual.authenticated_uid
        && expected.player_name == actual.player_name
}

fn disposition_operation(action: DispositionAction) -> MoogleMailOperation {
    match action {
        DispositionAction::Take => MoogleMailOperation::Take,
        DispositionAction::Return => MoogleMailOperation::ReturnMessage,
    }
}

fn map_identity_error(error: InternalEvidenceError) -> NotSentReason {
    match error {
        InternalEvidenceError::Unavailable | InternalEvidenceError::Expired => {
            NotSentReason::TemporaryUnavailable
        }
        InternalEvidenceError::Revoked => NotSentReason::IdentityChanged,
        InternalEvidenceError::Unsupported
        | InternalEvidenceError::Unproven
        | InternalEvidenceError::InvalidRequest => NotSentReason::IdentityChanged,
    }
}

/// 读取失败时尚未发出任何写请求。依赖暂时不可用与页面读不完整分开表示：两者都可重试，但退件接管
/// 的 Take 对后者走长退避；请求或身份本身不可用不可重试。逐类列出、不设通配臂。
fn map_disposition_read_error(error: crate::clients::mooglemail::MoogleMailError) -> NotSentReason {
    use crate::clients::mooglemail::MoogleMailErrorCategory as Category;
    match error.category {
        Category::RateLimited
        | Category::AccountBusy
        | Category::RemoteTemporary
        | Category::SessionExpired
        | Category::CredentialUnavailable
        | Category::PersistenceUnavailable
        | Category::SentScanTimeout => NotSentReason::TemporaryUnavailable,
        Category::ResponseTooLarge | Category::ProtocolDrift => NotSentReason::PageUnreadable,
        Category::Configuration
        | Category::IdentityMismatch
        | Category::IdentityUnproven
        | Category::NotObserved
        | Category::SentScanPageLimit
        | Category::WriteUnknown => NotSentReason::RequestInvalid,
    }
}

fn action_unavailable(_: crate::clients::mooglemail::MoogleMailError) -> NotSentReason {
    NotSentReason::ActionUnavailable
}

pub(super) fn pending_from_error(
    error: crate::clients::mooglemail::MoogleMailError,
) -> ConsignmentReadOutcome {
    ConsignmentReadOutcome::Pending(pending_reason(error))
}

/// 把远端读取错误归入寄售闭集：读取失败一律保留 pending 重读，不得变成普通空信。
/// 逐类列出、不设通配臂：新增错误类别必须在此显式归类。
pub(super) fn pending_reason(
    error: crate::clients::mooglemail::MoogleMailError,
) -> ConsignmentReadPending {
    use crate::clients::mooglemail::MoogleMailErrorCategory as Category;
    match error.category {
        Category::RateLimited => ConsignmentReadPending::RateLimited,
        Category::AccountBusy => ConsignmentReadPending::AccountBusy,
        Category::SessionExpired
        | Category::CredentialUnavailable
        | Category::RemoteTemporary
        | Category::SentScanPageLimit
        | Category::SentScanTimeout
        | Category::PersistenceUnavailable
        | Category::Configuration
        | Category::ResponseTooLarge
        | Category::ProtocolDrift
        | Category::IdentityMismatch
        | Category::IdentityUnproven
        | Category::NotObserved
        | Category::WriteUnknown => ConsignmentReadPending::TransientReadUnavailable,
    }
}

pub(super) fn remote_observation_id(
    binding: &MailAccountEvidenceBinding,
    observation: &ConsignmentDetailObservation,
) -> Uuid {
    let mut input = Vec::new();
    input.extend_from_slice(b"auction/consignment/mail-observation/v1\0");
    write_text(&mut input, &binding.authenticated_uid);
    write_text(&mut input, binding.world.as_str());
    write_text(&mut input, &observation.external_mail_id);
    input.extend_from_slice(&observation.manifest_digest());
    Uuid::new_v5(&Uuid::NAMESPACE_URL, &input)
}

fn write_text(output: &mut Vec<u8>, value: &str) {
    output.extend_from_slice(&u64::try_from(value.len()).unwrap_or(u64::MAX).to_be_bytes());
    output.extend_from_slice(value.as_bytes());
}

#[cfg(test)]
mod tests {
    use auction_test_support::mooglemail::consign_fixture;

    use super::{
        ConsignmentReadPending, manifest_judgeable, map_disposition_read_error, pending_reason,
    };
    use crate::clients::mooglemail::parser::{
        parse_consignment_detail, parse_consignment_list_row,
    };
    use crate::clients::mooglemail::transport::NotSentReason;
    use crate::clients::mooglemail::{
        MoogleMailError, MoogleMailErrorCategory, MoogleMailOperation, MoogleMailWorld,
    };

    #[test]
    fn unreadable_detail_pages_are_not_reported_as_invalid_requests() {
        for (category, expected) in [
            (MoogleMailErrorCategory::ResponseTooLarge, NotSentReason::PageUnreadable),
            (MoogleMailErrorCategory::ProtocolDrift, NotSentReason::PageUnreadable),
            (MoogleMailErrorCategory::PersistenceUnavailable, NotSentReason::TemporaryUnavailable),
            (MoogleMailErrorCategory::NotObserved, NotSentReason::RequestInvalid),
        ] {
            let error = MoogleMailError::terminal(
                MoogleMailOperation::Detail,
                MoogleMailWorld::Main,
                category,
            );
            assert_eq!(map_disposition_read_error(error), expected, "{category:?}");
        }
    }

    /// 主题读不出是解析降级，不能当作“信变了”的页面结论。
    #[test]
    fn missing_subject_is_not_a_page_verdict() {
        let row = parse_consignment_list_row(
            consign_fixture("consign-list-main").as_bytes(),
            MoogleMailWorld::Main,
            "900001",
        )
        .expect("固定列表页")
        .expect("列表含候选行");
        let page = include_str!(
            "../../../../../../tests/fixtures/mooglemail/consign-detail-main-single.html"
        );
        let mut observation =
            parse_consignment_detail(page.as_bytes(), MoogleMailWorld::Main, &row);
        assert!(manifest_judgeable(&observation));
        observation.subject.clear();
        assert!(!manifest_judgeable(&observation));
    }

    fn reason(category: MoogleMailErrorCategory) -> ConsignmentReadPending {
        pending_reason(MoogleMailError::terminal(
            MoogleMailOperation::Detail,
            MoogleMailWorld::Main,
            category,
        ))
    }

    #[test]
    fn consignment_read_error_classification_covers_every_category() {
        assert_eq!(
            reason(MoogleMailErrorCategory::RateLimited),
            ConsignmentReadPending::RateLimited
        );
        assert_eq!(
            reason(MoogleMailErrorCategory::AccountBusy),
            ConsignmentReadPending::AccountBusy
        );
        for category in [
            MoogleMailErrorCategory::SessionExpired,
            MoogleMailErrorCategory::CredentialUnavailable,
            MoogleMailErrorCategory::RemoteTemporary,
            MoogleMailErrorCategory::SentScanPageLimit,
            MoogleMailErrorCategory::SentScanTimeout,
            MoogleMailErrorCategory::PersistenceUnavailable,
            MoogleMailErrorCategory::Configuration,
            MoogleMailErrorCategory::ResponseTooLarge,
            MoogleMailErrorCategory::ProtocolDrift,
            MoogleMailErrorCategory::IdentityMismatch,
            MoogleMailErrorCategory::IdentityUnproven,
            MoogleMailErrorCategory::NotObserved,
            MoogleMailErrorCategory::WriteUnknown,
        ] {
            assert_eq!(
                reason(category),
                ConsignmentReadPending::TransientReadUnavailable,
                "{category:?}"
            );
        }
    }
}
