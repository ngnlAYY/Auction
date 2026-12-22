//! 邮件服务测试共用的原信观察基准样本。

use auction_domain::consignment::deposit::{
    BodyTokenDigests, EnvelopeObservation, ReservationToken, SenderIdentity, TokenDigest,
    format_token, token_digest,
};
use uuid::Uuid;

/// 一封空附件、可退回、可领取的已核验寄售信；各测试用结构更新语法覆盖自己关心的字段。
pub(crate) fn observation() -> EnvelopeObservation {
    EnvelopeObservation {
        observation_id: Uuid::from_u128(1),
        session_binding_digest: [1; 32],
        manifest_digest: [2; 32],
        parser_version: "v1".to_owned(),
        subject_is_consign: true,
        sender_identity: SenderIdentity::Verified,
        list_detail_consistent: true,
        asset_count: Some(0),
        duplicate_raw_eid: false,
        canonical_alias_ambiguous: false,
        unknown_attachment: false,
        credits: Some(0),
        cod: Some(0),
        returnable: true,
        takeable: Some(true),
        system_rts: false,
        legacy_auction_owner: None,
        body_codes: None,
        items: Vec::new(),
    }
}

/// 以单字节种子造预约码的摘要，与 [`body_codes`] 同种子一一对应。
pub(crate) fn code_digest(seed: u8) -> TokenDigest {
    token_digest(&ReservationToken::from_entropy([seed; 32]))
}

/// 按种子逐行写出正文并经严格解析得到摘要集合。
pub(crate) fn body_codes(seeds: &[u8]) -> Option<BodyTokenDigests> {
    let lines: Vec<_> =
        seeds.iter().map(|seed| format_token([*seed; 32]).as_str().to_owned()).collect();
    BodyTokenDigests::from_body(lines.join("\n").as_bytes())
}
