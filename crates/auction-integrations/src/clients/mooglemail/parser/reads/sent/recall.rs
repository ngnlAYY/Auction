//! MoogleMail Sent 详情的召回状态解析：召回按钮与仍挂在邮件上的资产。

use scraper::Html;

use crate::clients::mooglemail::parser::{
    MoogleMailParser, detail_error_for, has_result_message, parse_detail_actions,
    parse_detail_asset_manifest, parse_detail_fields_for, parse_token_for_operation, read_selector,
    unique_element,
};
use crate::clients::mooglemail::protocol::MoogleMailToken;
use crate::clients::mooglemail::{
    MoogleMailError, MoogleMailErrorCategory, MoogleMailOperation, MoogleMailWorld,
};
use crate::safe_diagnostics;

/// Sent 详情页上与召回相关的安全状态；不保存正文。
pub(crate) struct MoogleMailSentRecallState {
    token: MoogleMailToken,
    recipient: String,
    recallable: bool,
    equipment_ids: Vec<String>,
    credits: i64,
    cod: i64,
    entry_count: usize,
}

auction_domain::redacted_debug!(MoogleMailSentRecallState |v| {
    "token" => "[REDACTED]",
    "recipient" => "[REDACTED]",
    recallable,
    "equipment_count" => v.equipment_ids.len(),
    credits,
    cod,
    entry_count,
});

impl MoogleMailSentRecallState {
    pub(crate) fn token(&self) -> &MoogleMailToken {
        &self.token
    }

    pub(crate) fn recipient(&self) -> &str {
        &self.recipient
    }

    /// 页面是否仍提供召回按钮（附件未被取走、COD 未付清）。
    pub(crate) fn recallable(&self) -> bool {
        self.recallable
    }

    /// 仍挂着的资产是否与冻结预期逐项相等；仅在可召回时有意义。
    pub(crate) fn assets_match(&self, credits: i64, cod: i64, attachment_ids: &[String]) -> bool {
        let expected_entries = attachment_ids.len().saturating_add(usize::from(credits > 0));
        if self.credits != credits
            || self.cod != cod
            || self.entry_count != expected_entries
            || self.equipment_ids.len() != attachment_ids.len()
        {
            return false;
        }
        let mut observed = self.equipment_ids.iter().collect::<Vec<_>>();
        let mut expected = attachment_ids.iter().collect::<Vec<_>>();
        observed.sort_unstable();
        expected.sort_unstable();
        observed == expected
    }
}

impl MoogleMailParser {
    /// 严格解析 Sent 详情的召回状态。
    ///
    /// 不变量 6：结构、按钮或资产形状不清时失败关闭；无召回按钮的页面不解析资产（已取走或已
    /// 召回后的页面形状不作要求），资产只在可召回时读取。Sent 页出现领取按钮属于协议漂移。
    pub(crate) fn parse_sent_recall_state(
        &self,
        source_bytes: &[u8],
        world: MoogleMailWorld,
    ) -> Result<MoogleMailSentRecallState, MoogleMailError> {
        let operation = MoogleMailOperation::SentDetail;
        let drift = || detail_error_for(operation, world, MoogleMailErrorCategory::ProtocolDrift);
        let source = str::from_utf8(source_bytes).map_err(safe_diagnostics::warn_map_world(
            "mooglemail_read",
            "decode_sent_recall",
            world.as_str(),
            drift,
        ))?;
        if source.trim().is_empty() {
            return Err(drift());
        }
        let document = Html::parse_document(source);
        if has_result_message(&document, world)? {
            return Err(drift());
        }
        let token = parse_token_for_operation(&document, world, operation)?;
        let envelope_selector = read_selector!("#mmail_outer", operation, world)?;
        let form_selector = read_selector!("form#mailform", operation, world)?;
        let panes_selector = read_selector!("#mmail_attachpanes", operation, world)?;
        let envelope = unique_element(document.select(envelope_selector), operation, world)?;
        let form = unique_element(document.select(form_selector), operation, world)?;
        unique_element(document.select(panes_selector), operation, world)?;
        if envelope.select(form_selector).take(2).count() != 1
            || envelope.select(panes_selector).take(2).count() != 1
        {
            return Err(drift());
        }
        let fields = parse_detail_fields_for(form, world, operation)?;
        let (recallable, claimable) = parse_detail_actions(envelope, world)?;
        if claimable {
            return Err(drift());
        }
        if !recallable {
            return Ok(MoogleMailSentRecallState {
                token,
                recipient: fields.recipient,
                recallable,
                equipment_ids: Vec::new(),
                credits: 0,
                cod: 0,
                entry_count: 0,
            });
        }
        let assets = parse_detail_asset_manifest(&document, world)?;
        Ok(MoogleMailSentRecallState {
            token,
            recipient: fields.recipient,
            recallable,
            equipment_ids: assets.equipment_ids,
            credits: assets.credits,
            cod: assets.cod,
            entry_count: assets.entry_count,
        })
    }
}

#[cfg(test)]
mod tests {
    use crate::clients::mooglemail::MoogleMailWorld;
    use crate::clients::mooglemail::parser::MoogleMailParser;

    const SENT_3125344: &str =
        include_str!("../../../../../../tests/fixtures/mooglemail/sentdetail-3125344.html");
    const SENT_3125364: &str =
        include_str!("../../../../../../tests/fixtures/mooglemail/sentdetail-3125364.html");
    const RECALL_BUTTON: &str =
        "<img src=\"/y/mmail/recallmail.png\" onclick=\"mooglemail.return_mail()\" />";

    #[test]
    fn real_sent_details_are_recallable_with_their_credits() {
        for (page, credits) in [(SENT_3125344, 98_980), (SENT_3125364, 49_000)] {
            let state = MoogleMailParser
                .parse_sent_recall_state(page.as_bytes(), MoogleMailWorld::Main)
                .expect("真实 Sent 详情应可解析");
            assert!(state.recallable());
            assert!(state.assets_match(credits, 0, &[]));
            assert!(!state.assets_match(credits + 1, 0, &[]));
            assert!(!state.assets_match(credits, 1, &[]));
            assert!(!state.assets_match(credits, 0, &["1".to_owned()]));
        }
    }

    #[test]
    fn sent_detail_without_button_is_parsed_as_not_recallable_and_garbage_fails_closed() {
        let page = SENT_3125344.replacen(RECALL_BUTTON, "", 1);
        let state = MoogleMailParser
            .parse_sent_recall_state(page.as_bytes(), MoogleMailWorld::Main)
            .expect("无按钮页面仍可解析");
        assert!(!state.recallable());
        assert!(
            MoogleMailParser
                .parse_sent_recall_state(
                    b"<html><body>nothing</body></html>",
                    MoogleMailWorld::Main
                )
                .is_err()
        );
    }
}
