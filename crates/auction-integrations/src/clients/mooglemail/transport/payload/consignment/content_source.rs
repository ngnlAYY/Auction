//! 派发首轮冻结内容端口的唯一实现：把存储事务给出的合同事实原样映射到 [`render_first_dispatch`]、
//! [`render_withdrawal_dispatch`] 与 [`render_downstream_dispatch`]，Public 购买、三个装配根的撤回与 Worker
//! 补寄 / 下游首轮都注入它，与 Worker 发信前核对用的是同一渲染实现。
//!
//! 本文件只做类型映射，不含渲染、金额或配对规则；任何不一致都由渲染实现返回 `Unavailable`，调用方的
//! 写入事务整笔回滚（购买为 503，同命令 ID 重试；补寄与下游首轮不备好、不建投递；不变量 4、6）。

use auction_application::consignment::{
    ConsignmentError, DownstreamDispatchContentSource, DownstreamDispatchRequest,
    FirstDispatchContent, FirstDispatchContentSource, FirstDispatchRequest,
    WithdrawalDispatchRequest,
};

use super::dispatch_mail::{
    DownstreamDispatchFacts, FirstDispatchFacts, RenderedDispatchMail, WithdrawalDispatchFacts,
    render_downstream_dispatch, render_first_dispatch, render_withdrawal_dispatch,
};

/// 用代码冻结模板渲染派发首轮内容的来源；无状态。
pub struct FrozenFirstDispatchContent;

impl FirstDispatchContentSource for FrozenFirstDispatchContent {
    fn content(
        &self,
        request: &FirstDispatchRequest<'_>,
    ) -> Result<FirstDispatchContent, ConsignmentError> {
        render_first_dispatch(&FirstDispatchFacts {
            world: request.world,
            price: request.price,
            round_ref: request.round_ref,
            payment_deadline_at: request.payment_deadline_at,
            item_name: request.item_name,
            canonical_eid: request.canonical_eid,
            payment: request.payment,
        })
        .map(frozen_content)
    }

    fn withdrawal_content(
        &self,
        request: &WithdrawalDispatchRequest<'_>,
    ) -> Result<FirstDispatchContent, ConsignmentError> {
        render_withdrawal_dispatch(&WithdrawalDispatchFacts {
            world: request.world,
            round_ref: request.round_ref,
            item_name: request.item_name,
            canonical_eid: request.canonical_eid,
            obligation: request.obligation,
        })
        .map(frozen_content)
    }
}

impl DownstreamDispatchContentSource for FrozenFirstDispatchContent {
    fn downstream_content(
        &self,
        request: &DownstreamDispatchRequest<'_>,
    ) -> Result<FirstDispatchContent, ConsignmentError> {
        // 下游模板按义务种类选择，派发世界由存储按履约行确定，不参与渲染。
        render_downstream_dispatch(&DownstreamDispatchFacts {
            round_ref: request.round_ref,
            item_name: request.item_name,
            canonical_eid: request.canonical_eid,
            obligation: request.obligation,
        })
        .map(frozen_content)
    }
}

/// 冻结内容只留模板名、规范主题、正文摘要与标的装备；正文不离开渲染结果。
fn frozen_content(mail: RenderedDispatchMail) -> FirstDispatchContent {
    let body_digest = mail.body_digest();
    FirstDispatchContent {
        template: mail.template.to_owned(),
        subject: mail.subject,
        body_digest,
        equipment_ids: mail.equipment_ids,
    }
}
