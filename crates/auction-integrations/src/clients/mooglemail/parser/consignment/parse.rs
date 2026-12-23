//! 寄售列表行与详情页到原观察的解析；未判形状留在观察标记里，不提前报协议错误。

use std::collections::HashSet;

use auction_domain::consignment::{
    EnvelopeItemKind, MAX_OBSERVED_AMOUNT, MAX_OBSERVED_ITEMS, MAX_OBSERVED_NAME_BYTES,
    MAX_OBSERVED_PARTY_BYTES, MAX_OBSERVED_RAW_EID_BYTES, valid_observation_text,
};
use scraper::Html;
use sha2::{Digest, Sha256};

use super::CONSIGNMENT_PARSER_VERSION;
use super::ConsignmentAttachmentObservation;
use super::ConsignmentDetailObservation;
use super::ConsignmentListRow;
use super::FrozenMailManifest;
use crate::clients::mooglemail::parser::{
    MAX_ATTACHMENT_ENTRIES, RawAttachmentKind, canonical_mail_body_digest, canonical_positive_eid,
    equipment_keys_partial, extract_mid, normalize_text, parse_detail_actions_lenient,
    parse_detail_fields_for, parse_raw_attachment_manifest, parse_world_marker, read_selector,
    subject_is_list_projection, unique_element, valid_inbox_header, valid_message_body,
};
use crate::clients::mooglemail::protocol::{valid_decimal_id, valid_line, valid_opaque_id};
use crate::clients::mooglemail::{MoogleMailError, MoogleMailOperation, MoogleMailWorld};
use crate::safe_diagnostics;

/// 读取一页列表中的指定 MID；重复行或结构漂移失败关闭。
pub fn parse_consignment_list_row(
    document: &[u8],
    world: MoogleMailWorld,
    external_mail_id: &str,
) -> Result<Option<ConsignmentListRow>, MoogleMailError> {
    if !valid_opaque_id(external_mail_id) {
        return Err(protocol(world));
    }
    // 非 UTF-8 页面只归为协议漂移，不把原始字节带进错误或日志。
    let Some(source) = std::str::from_utf8(document).ok() else {
        return Err(protocol(world));
    };
    if source.trim().is_empty() {
        return Err(protocol(world));
    }
    let document = Html::parse_document(source);
    let table_selector = read_selector!("table#mmail_list", MoogleMailOperation::ReadMail, world)?;
    let table =
        unique_element(document.select(table_selector), MoogleMailOperation::ReadMail, world)?;
    let row_selector = read_selector!("tr", MoogleMailOperation::ReadMail, world)?;
    let cell_selector = read_selector!("td", MoogleMailOperation::ReadMail, world)?;
    let rows = table.select(row_selector).take(MAX_ATTACHMENT_ENTRIES + 2).collect::<Vec<_>>();
    let Some(header) = rows.first() else { return Err(protocol(world)) };
    if !valid_inbox_header(*header) {
        return Err(protocol(world));
    }
    let world_marker = parse_world_marker(&document, world);
    let mut row = None;
    for candidate in rows.iter().skip(1) {
        let Some(onclick) = candidate.value().attr("onclick") else { continue };
        let Some(mid) = extract_mid(onclick) else { continue };
        if mid != external_mail_id {
            continue;
        }
        if row.is_some() {
            return Err(protocol(world));
        }
        let cells = candidate.select(cell_selector).take(5).collect::<Vec<_>>();
        if cells.len() != 4 {
            return Err(protocol(world));
        }
        let sender = normalize_text(cells[0].text().collect::<String>());
        let subject = normalize_text(cells[1].text().collect::<String>());
        let received_minute_raw = normalize_text(cells[2].text().collect::<String>());
        let received_at = auction_time::parse_minute_datetime(&received_minute_raw)
            .and_then(auction_time::Timestamp::from_utc_datetime)
            .ok_or_else(|| protocol(world))?;
        if !valid_line(&sender, 256, false) || !valid_line(&subject, 512, true) {
            return Err(protocol(world));
        }
        row = Some(ConsignmentListRow {
            external_mail_id: mid,
            world,
            world_marker,
            sender,
            subject,
            received_minute_raw,
            received_at,
        });
    }
    Ok(row)
}

/// 详情主题与期望的比对方式。
enum DetailSubjectExpectation<'a> {
    /// 收件：列表行主题（可能按 35 字节截断）是详情主题的可证明前缀。
    ListProjection(&'a str),
    /// 写前重读：详情完整主题的 SHA-256 等于冻结摘要。
    ExactDigest(&'a [u8; 32]),
}

impl DetailSubjectExpectation<'_> {
    fn matches(&self, detail_subject: &str) -> bool {
        match self {
            Self::ListProjection(row_subject) => {
                subject_is_list_projection(row_subject, detail_subject)
            }
            // 不变量 6：精确到字节，不做大小写或空白归一；摘要口径与观察的 `subject_digest` 相同。
            Self::ExactDigest(expected) => {
                Sha256::digest(detail_subject.as_bytes()).as_slice() == expected.as_slice()
            }
        }
    }
}

/// 解析详情页为受控观察；任何清单不明都留在观察标记里，不提前丢弃原信。
pub fn parse_consignment_detail(
    document: &[u8],
    world: MoogleMailWorld,
    row: &ConsignmentListRow,
) -> ConsignmentDetailObservation {
    parse_detail_expecting(
        document,
        world,
        row,
        &DetailSubjectExpectation::ListProjection(&row.subject),
    )
}

/// 处置写前重读：按冻结清单的身份解析详情页，主题按观察持久的摘要精确比对。
///
/// 写前没有真实列表行，行由冻结清单合成；主题文本没有持久来源，所以行主题留空、只比摘要。
/// 字段读不出的降级页主题为空串且 `list_detail_consistent` 为假，观察不可冻结（不变量 6）。
pub(crate) fn parse_frozen_consignment_detail(
    document: &[u8],
    world: MoogleMailWorld,
    frozen: &FrozenMailManifest,
) -> ConsignmentDetailObservation {
    let row = ConsignmentListRow {
        external_mail_id: frozen.external_mail_id.clone(),
        world: frozen.world,
        world_marker: Some(frozen.world),
        sender: frozen.sender.clone(),
        subject: String::new(),
        received_minute_raw: frozen.received_minute_raw.clone(),
        received_at: frozen.received_at,
    };
    parse_detail_expecting(
        document,
        world,
        &row,
        &DetailSubjectExpectation::ExactDigest(&frozen.subject_digest),
    )
}

fn parse_detail_expecting(
    document: &[u8],
    world: MoogleMailWorld,
    row: &ConsignmentListRow,
    subject_expectation: &DetailSubjectExpectation<'_>,
) -> ConsignmentDetailObservation {
    if row.world != world || row.external_mail_id.is_empty() {
        return unavailable_observation(world, row);
    }
    let Ok(source) = std::str::from_utf8(document) else {
        return unavailable_observation(world, row);
    };
    if source.trim().is_empty() {
        return unavailable_observation(world, row);
    }
    let parsed = Html::parse_document(source);
    let world_marker = parse_world_marker(&parsed, world);
    let envelope_selector = read_selector!("#mmail_outer", MoogleMailOperation::Detail, world);
    let form_selector = read_selector!("form#mailform", MoogleMailOperation::Detail, world);
    let panes_selector = read_selector!("#mmail_attachpanes", MoogleMailOperation::Detail, world);
    let (Ok(envelope_selector), Ok(form_selector), Ok(panes_selector)) =
        (envelope_selector, form_selector, panes_selector)
    else {
        return unavailable_observation(world, row);
    };
    let envelope =
        unique_element(parsed.select(envelope_selector), MoogleMailOperation::Detail, world).ok();
    let form =
        unique_element(parsed.select(form_selector), MoogleMailOperation::Detail, world).ok();
    let panes =
        unique_element(parsed.select(panes_selector), MoogleMailOperation::Detail, world).ok();
    let (Some(envelope), Some(form), Some(_panes)) = (envelope, form, panes) else {
        return unavailable_observation(world, row);
    };
    let fields = parse_detail_fields_for(form, world, MoogleMailOperation::Detail);
    // 字段错误只决定本封未判；观察保留原定位供上层隔离，错误原文不进入任何输出。
    //
    // 观察表 `c4_observation_text_ck` 要求 sender/recipient 为“安全观察文本”（无行分隔符、
    // 不含 /equip/、/equip?、key=）；解析层的 valid_line 更宽，不满足时按“字段读不出”处理，
    // 交 `list_detail_consistent` 失败关闭进入隔离，而不是让观察写入失败卡住收件（不变量 6）。
    // 通用解析此时可能仍然成功，网关据空发件人把这封信按未解析候选交出（见 reader/inbox.rs）。
    let fields = fields.ok().filter(|fields| {
        valid_observation_text(&fields.recipient, MAX_OBSERVED_PARTY_BYTES)
            && valid_observation_text(&fields.sender, MAX_OBSERVED_PARTY_BYTES)
    });
    let (recipient, sender, subject, fields_proven) = if let Some(fields) = fields {
        (fields.recipient, fields.sender, fields.subject, true)
    } else {
        // 主题沿用列表行投影，使同一封邮件在不同降级路径下持久化同一 subject/subject_digest；
        // `fields_proven=false` 仍由 `list_detail_consistent` 失败关闭。
        (String::new(), String::new(), row.subject.clone(), false)
    };
    let body = read_selector!("textarea", MoogleMailOperation::Detail, world)
        .ok()
        .and_then(|selector| {
            unique_element(form.select(selector), MoogleMailOperation::Detail, world).ok()
        })
        .map(|textarea| textarea.text().collect::<String>())
        .filter(|body| valid_message_body(body));
    let body_proven = body.is_some();
    let body = body.unwrap_or_default();
    let (returnable, claimable, actions_proven) = parse_detail_actions_lenient(envelope, world);
    let raw = parse_raw_attachment_manifest(&parsed, world);
    let wanted =
        raw.entries.iter().filter_map(|entry| entry.raw_eid.clone()).collect::<HashSet<_>>();
    // 一次性宽容提取：单次扫描正文与全部脚本，个别附件读不出 key 时只把它标为未判，
    // 不再逐 ID 重跑整段正文（正文与附件数由对方控制，逐 ID 重扫可放大到 GiB 级）。
    let mut keys = match equipment_keys_partial(&parsed, &body, &wanted, world) {
        Ok(keys) => keys,
        Err(diagnostic_cause) => {
            // 脚本键清单解码失败或含重复键是安全相关信号；降级为未判前留下脱敏诊断，
            // 使被篡改的键清单与单纯不可读可区分。正文链接与脚本 key 不一致不再报错，
            // 由 equipment_keys_partial 内的 body_equipment_key_mismatch 诊断留痕。
            safe_diagnostics::warn_world(
                "mooglemail_consignment",
                "equipment_keys_partial",
                &diagnostic_cause,
                world.as_str(),
            );
            Default::default()
        }
    };

    // 观察表约束与解析层保证的对照（c4_observation_text_ck / c4_valid_manifest / amount_ck）：
    // - sender、recipient 安全文本 ≤256：上面的 fields 过滤；
    // - 清单 ≤200 项、序号 1..=200 唯一：take(MAX_OBSERVED_ITEMS) 与从 1 起的 enumerate；
    // - kind 闭集：EnvelopeItemKind 只有四种；
    // - name 为 null 或安全文本 ≤256、raw_eid 为 null 或安全文本 ≤64：storable 降级加
    //   observation.rs 的写库过滤；
    // - Equipment 必须有规范 EID（≤32 位正数）且 amount 为 null：storable 要求，解析不产出 amount；
    // - Credits 必须 0..=1e9 的 amount 且无规范 EID：金额降级，Credits 条目无原文 EID；
    // - credits/cod 列 0..=1e9：recordable_amount；raw_count 1..=200：write.rs 限幅。
    let mut items = Vec::with_capacity(raw.entries.len().min(MAX_OBSERVED_ITEMS));
    let mut raw_seen = HashSet::new();
    let mut canonical_seen = HashSet::new();
    let mut duplicate_raw_eid = false;
    let mut canonical_alias_ambiguous = false;
    let mut unknown_attachment = raw.unknown;
    // 清单超过观察表上限（c4_valid_manifest 的 200 项）时只保留前 200 项并置未判；
    // asset_count_unknown 因项数与上报数不符为真，不静默丢项当作完整清单（不变量 6）。
    if raw.entries.len() > MAX_OBSERVED_ITEMS {
        unknown_attachment = true;
    }
    for (index, entry) in raw.entries.into_iter().take(MAX_OBSERVED_ITEMS).enumerate() {
        let kind = match entry.kind {
            RawAttachmentKind::Equipment => EnvelopeItemKind::Equipment,
            RawAttachmentKind::Credits => EnvelopeItemKind::Credits,
            RawAttachmentKind::Unknown => {
                unknown_attachment = true;
                EnvelopeItemKind::Unknown
            }
        };
        // 超出可记录范围的 Credits 金额不可截断或当 0（不变量 6、8）：改记未判附件，
        // 走既有隔离；否则 manifest 的 credits 项会违反 c4_valid_manifest。
        let (kind, amount) = match (kind, entry.amount) {
            (EnvelopeItemKind::Credits, Some(amount)) if amount > MAX_OBSERVED_AMOUNT => {
                unknown_attachment = true;
                (EnvelopeItemKind::Unknown, None)
            }
            (kind, amount) => (kind, amount),
        };
        let canonical_eid = entry.raw_eid.as_deref().and_then(canonical_positive_eid);
        // 名称、原文 EID 或装备规范 EID 存不进观察清单时同样改记未判附件、交既有隔离；
        // 只改 kind 与 amount，原名与原文 EID 仍留在对象里参与清单摘要（不变量 6、8），
        // 写库时由 observation.rs 过滤 display_name 与 raw_eid。
        let storable = valid_observation_text(&entry.name, MAX_OBSERVED_NAME_BYTES)
            && entry
                .raw_eid
                .as_deref()
                .is_none_or(|raw_eid| valid_observation_text(raw_eid, MAX_OBSERVED_RAW_EID_BYTES))
            && (kind != EnvelopeItemKind::Equipment
                || canonical_eid.as_deref().is_some_and(valid_decimal_id));
        let (kind, amount) = if storable {
            (kind, amount)
        } else {
            unknown_attachment = true;
            (EnvelopeItemKind::Unknown, None)
        };
        if kind == EnvelopeItemKind::Equipment {
            if let Some(raw_eid) = entry.raw_eid.as_deref()
                && !raw_seen.insert(raw_eid.to_owned())
            {
                duplicate_raw_eid = true;
            }
            match canonical_eid.as_deref() {
                Some(eid) if !valid_decimal_id(eid) => unknown_attachment = true,
                Some(eid) => {
                    if !canonical_seen.insert(eid.to_owned()) {
                        canonical_alias_ambiguous = true;
                    }
                }
                None => unknown_attachment = true,
            }
        }
        let key = entry.raw_eid.as_deref().and_then(|raw_eid| keys.remove(raw_eid));
        if kind == EnvelopeItemKind::Equipment && key.is_none() {
            // key 缺失仍保留装备身份；调用方会在隔离/重读流程中补证，不把整封当空信。
            unknown_attachment = true;
        }
        items.push(ConsignmentAttachmentObservation {
            ordinal: u32::try_from(index + 1).unwrap_or(u32::MAX),
            kind,
            raw_eid: entry.raw_eid,
            canonical_eid,
            amount,
            name: entry.name,
            key,
        });
    }
    let list_detail_consistent = fields_proven
        && body_proven
        && actions_proven
        && world_marker == Some(world)
        && row.world_marker == Some(world)
        && subject_expectation.matches(&subject)
        && subject_is_list_projection(&row.sender, &sender);
    let body_digest = canonical_mail_body_digest(&body);
    let subject_digest: [u8; 32] = Sha256::digest(subject.as_bytes()).into();
    let mut observation = ConsignmentDetailObservation {
        external_mail_id: row.external_mail_id.clone(),
        world,
        world_marker,
        list_world_marker: row.world_marker,
        recipient,
        sender,
        subject,
        body,
        body_digest,
        subject_digest,
        received_minute_raw: row.received_minute_raw.clone(),
        received_at: row.received_at,
        reported_attachment_count: raw.reported_count,
        credits: recordable_amount(raw.credits),
        cod: recordable_amount(raw.cod),
        returnable,
        claimable,
        actions_proven,
        list_detail_consistent,
        duplicate_raw_eid,
        canonical_alias_ambiguous,
        unknown_attachment,
        asset_count_unknown: raw.count.is_none()
            || raw.count.and_then(|count| usize::try_from(count).ok()) != Some(items.len()),
        mail_state: raw.mail_state,
        items,
        parser_version: CONSIGNMENT_PARSER_VERSION,
    };
    if observation.reported_attachment_count.is_none() {
        observation.asset_count_unknown = true;
    }
    observation
}

/// 超过 `MAX_OBSERVED_AMOUNT` 的金额如实记为“未证明”（None），由领域规则隔离；
/// 不截断成上限，也不放宽 `c4_observation_amount_ck`（不变量 6、8）。
fn recordable_amount(amount: Option<u64>) -> Option<u64> {
    amount.filter(|value| *value <= MAX_OBSERVED_AMOUNT)
}

pub(super) fn unavailable_observation(
    world: MoogleMailWorld,
    row: &ConsignmentListRow,
) -> ConsignmentDetailObservation {
    ConsignmentDetailObservation {
        external_mail_id: row.external_mail_id.clone(),
        world,
        world_marker: None,
        list_world_marker: row.world_marker,
        recipient: String::new(),
        sender: String::new(),
        subject: row.subject.clone(),
        body: String::new(),
        body_digest: canonical_mail_body_digest(""),
        subject_digest: Sha256::digest(row.subject.as_bytes()).into(),
        received_minute_raw: row.received_minute_raw.clone(),
        received_at: row.received_at,
        reported_attachment_count: None,
        credits: None,
        cod: None,
        returnable: false,
        claimable: false,
        actions_proven: false,
        list_detail_consistent: false,
        duplicate_raw_eid: false,
        canonical_alias_ambiguous: false,
        unknown_attachment: true,
        asset_count_unknown: true,
        mail_state: None,
        items: Vec::new(),
        parser_version: CONSIGNMENT_PARSER_VERSION,
    }
}

fn protocol(world: MoogleMailWorld) -> MoogleMailError {
    MoogleMailError::protocol_drift(MoogleMailOperation::ReadMail, world)
}

#[cfg(test)]
mod tests {
    use auction_test_support::mooglemail::consign_fixture;
    use auction_time::Timestamp;
    use sha2::{Digest, Sha256};

    use super::super::ConsignmentListRow;
    use super::super::observe_take_receipt;
    use super::{
        DetailSubjectExpectation, parse_consignment_detail, parse_frozen_consignment_detail,
    };
    use crate::clients::mooglemail::MoogleMailWorld;

    const DETAIL_SINGLE: &str =
        include_str!("../../../../../tests/fixtures/mooglemail/consign-detail-main-single.html");
    const DETAIL_MISSING: &str =
        include_str!("../../../../../tests/fixtures/mooglemail/inboxdetail-missing.html");

    fn row(mid: &str, subject: &str) -> ConsignmentListRow {
        ConsignmentListRow {
            external_mail_id: mid.to_owned(),
            world: MoogleMailWorld::Main,
            world_marker: Some(MoogleMailWorld::Main),
            sender: "FixtureSeller".to_owned(),
            subject: subject.to_owned(),
            received_minute_raw: "2026-11-02 03:45".to_owned(),
            received_at: Timestamp::UNIX_EPOCH,
        }
    }

    fn sha256(text: &str) -> [u8; 32] {
        Sha256::digest(text.as_bytes()).into()
    }

    #[test]
    fn exact_digest_accepts_only_the_identical_subject_bytes() {
        let digest = sha256("consign");
        let expectation = DetailSubjectExpectation::ExactDigest(&digest);
        assert!(expectation.matches("consign"));
        assert!(!expectation.matches("Consign"), "仅大小写不同");
        assert!(!expectation.matches("consign "), "仅尾随空格不同");
        assert!(!expectation.matches("consig"), "前缀不算一致");
        assert!(!expectation.matches(""));
    }

    #[test]
    fn frozen_detail_matches_by_subject_digest_and_refuses_case_variants() {
        let received = parse_consignment_detail(
            DETAIL_SINGLE.as_bytes(),
            MoogleMailWorld::Main,
            &row("900001", "consign"),
        );
        assert_eq!(received.subject_digest, sha256("consign"));
        let frozen = received.frozen_manifest().expect("收件观察可冻结");
        assert_eq!(frozen.subject_digest, received.subject_digest);

        let reread = parse_frozen_consignment_detail(
            DETAIL_SINGLE.as_bytes(),
            MoogleMailWorld::Main,
            &frozen,
        );
        assert!(reread.list_detail_consistent);
        assert_eq!(reread.frozen_manifest().as_ref(), Some(&frozen));

        let changed = DETAIL_SINGLE.replace(r#"value="consign""#, r#"value="Consign""#);
        let reread =
            parse_frozen_consignment_detail(changed.as_bytes(), MoogleMailWorld::Main, &frozen);
        assert_eq!(reread.subject, "Consign");
        assert!(!reread.list_detail_consistent, "仅大小写不同也不一致");
        assert!(reread.frozen_manifest().is_none());
    }

    #[test]
    fn frozen_detail_on_degraded_page_is_inconsistent_and_not_freezable() {
        let frozen = parse_consignment_detail(
            DETAIL_SINGLE.as_bytes(),
            MoogleMailWorld::Main,
            &row("900001", "consign"),
        )
        .frozen_manifest()
        .expect("收件观察可冻结");
        for page in [DETAIL_MISSING, "", "<html><body>drift</body></html>"] {
            let reread =
                parse_frozen_consignment_detail(page.as_bytes(), MoogleMailWorld::Main, &frozen);
            assert!(!reread.list_detail_consistent);
            assert!(reread.frozen_manifest().is_none());
            // 降级页没有可证明的主题：合成行主题为空，不会把冻结摘要当成已读到的主题。
            assert_eq!(reread.subject, "");
            assert_ne!(reread.subject_digest, frozen.subject_digest);
        }
    }

    #[test]
    fn list_projection_keeps_truncated_prefix_and_ellipsis_rules() {
        let full = "[RTS] Consignment equipment handoff [0f3c2a9e-1f0d-4c6b-9a7e-3d2f1e0c9b8a]";
        let truncated = &full[..35];
        assert!(DetailSubjectExpectation::ListProjection(full).matches(full));
        assert!(DetailSubjectExpectation::ListProjection(truncated).matches(full));
        let with_ellipsis = format!("{truncated}...");
        assert!(DetailSubjectExpectation::ListProjection(&with_ellipsis).matches(full));
        let with_marker = format!("{truncated}\u{2026}");
        assert!(DetailSubjectExpectation::ListProjection(&with_marker).matches(full));
        assert!(!DetailSubjectExpectation::ListProjection("[rts] Consignment").matches(full));
        assert!(!DetailSubjectExpectation::ListProjection("").matches(full));
        assert!(!DetailSubjectExpectation::ListProjection("other").matches(full));

        // 收件入口沿用列表投影：截断的列表行主题仍与详情一致。
        let page = DETAIL_SINGLE.replace(r#"value="consign""#, &format!(r#"value="{full}""#));
        let observation = parse_consignment_detail(
            page.as_bytes(),
            MoogleMailWorld::Main,
            &row("900001", truncated),
        );
        assert!(observation.list_detail_consistent);
        assert_eq!(observation.subject_digest, sha256(full));
    }

    /// 带 COD 的寄售 Take 在处置准备阶段即被拒（见网关 `preflight_action`），端到端走不到回执；
    /// “CoD Paid 金额必须等于领取前 COD”的回执判定在这里直接覆盖。
    #[test]
    fn take_receipt_cod_paid_amount_must_equal_the_pre_take_cod() {
        let before = parse_consignment_detail(
            consign_fixture("consign-detail-main-cod").as_bytes(),
            MoogleMailWorld::Main,
            &row("900009", "consign"),
        );
        assert_eq!(before.cod, Some(1_234));
        let removed = "Removed attachment: Fixture Blade";
        let after = |receipt: &str| {
            consign_fixture("consign-take-after-main-single")
                .replace(removed, &format!("{removed}{receipt}"))
        };
        let observe =
            |page: String| observe_take_receipt(&before, page.as_bytes(), MoogleMailWorld::Main);
        assert!(observe(after("\nCoD Paid: 1,234 Credits")).receipt_direction_matches);
        assert!(!observe(after("\nCoD Paid: 999 Credits")).receipt_direction_matches, "金额不符");
        assert!(!observe(after("")).receipt_direction_matches, "缺少 COD 回执");

        // 对照：领取前 COD 为 0 时，出现任何 CoD Paid 回执都判方向不符。
        let free = parse_consignment_detail(
            DETAIL_SINGLE.as_bytes(),
            MoogleMailWorld::Main,
            &row("900001", "consign"),
        );
        let observe_free =
            |page: String| observe_take_receipt(&free, page.as_bytes(), MoogleMailWorld::Main);
        assert!(observe_free(after("")).receipt_direction_matches);
        assert!(!observe_free(after("\nCoD Paid: 10 Credits")).receipt_direction_matches);
    }
}
