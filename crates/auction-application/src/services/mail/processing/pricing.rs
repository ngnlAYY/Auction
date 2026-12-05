//! MoogleMail 起拍价指令与装备身份解析。

use std::collections::HashMap;

use auction_domain::MAX_BID_AMOUNT;

use crate::ports::core::decimal_identity;
use crate::ports::mail::{EquipmentRejectionReason, MailEquipmentAttachment};

/// 起拍价解析失败时用于审计的安全诊断；只允许固定代码和数字上下文。
#[derive(Debug, Clone, Copy)]
pub(super) struct PricingFailure {
    /// 写入拒收说明的原因，只取起拍价系列。
    pub(super) reason: EquipmentRejectionReason,
    pub(super) detail_code: &'static str,
    pub(super) body_bytes: usize,
    pub(super) token_count: usize,
    pub(super) field_index: Option<usize>,
    pub(super) attachment_count: usize,
}

struct PricingToken<'a> {
    value: &'a str,
    index: usize,
    is_line_start: bool,
    is_line_end: bool,
}

fn pricing_failure(
    reason: EquipmentRejectionReason,
    detail_code: &'static str,
    body: &str,
    token_count: usize,
    field_index: Option<usize>,
    attachment_count: usize,
) -> PricingFailure {
    PricingFailure {
        reason,
        detail_code,
        body_bytes: body.len(),
        token_count,
        field_index,
        attachment_count,
    }
}

/// 解析拍卖邮件中的兼容起拍价指令。
/// 未填写明确起拍价的附件使用邮件配置默认价；统一 `start amount` 仍可覆盖全部附件，逐件
/// `URL start amount` 指令允许夹在网页说明中并可跨行提取。空行、显式 `#` 注释和普通说明
/// 不计入指令字段，但装备 ID 与 key 仍会和详情页附件交叉校验，避免只凭正文 URL 录入资产。
pub(super) fn resolve_start_price_plan(
    body: &str,
    attachments: &[MailEquipmentAttachment],
    default_price: i64,
) -> Result<Vec<i64>, PricingFailure> {
    let attachment_count = attachments.len();
    let tokens = collect_pricing_tokens(body);
    // 正文已受 64 KiB 边界限制，诊断记录完整分词数量，而不是首次超限时的数量下界。
    let token_count = tokens.len();

    // 无效默认价按拒收说明处理；上限与合法出价一致，避免持久化无法被任何出价命中的拍品。
    if !(1..=MAX_BID_AMOUNT).contains(&default_price) {
        return Err(pricing_failure(
            EquipmentRejectionReason::StartPriceInvalid,
            "invalid_default_price",
            body,
            token_count,
            None,
            attachment_count,
        ));
    }
    if attachments.is_empty() {
        return Err(pricing_failure(
            EquipmentRejectionReason::StartPriceInvalid,
            "invalid_attachment_count",
            body,
            token_count,
            None,
            attachment_count,
        ));
    }
    let mut index_by_id = HashMap::with_capacity(attachments.len());
    for (index, attachment) in attachments.iter().enumerate() {
        if !decimal_identity(&attachment.external_equipment_id)
            || index_by_id.insert(attachment.external_equipment_id.as_str(), index).is_some()
        {
            return Err(pricing_failure(
                EquipmentRejectionReason::StartPriceInvalid,
                "invalid_attachment_id",
                body,
                token_count,
                None,
                attachment_count,
            ));
        }
    }
    let mut prices = vec![default_price; attachments.len()];
    if !tokens.iter().enumerate().any(|(index, _)| is_explicit_start_token(&tokens, index)) {
        return Ok(prices);
    }
    // 网页复制的 Attachment 说明不能改变指令字段计数；明确的 URL/start 指令允许跨行，
    // 但其余显式 start 形态仍须失败，避免一条合法指令掩盖另一条畸形指令。
    let mut consumed = vec![false; tokens.len()];
    let mut explicit_fields = Vec::new();
    let mut explicit_indices = Vec::new();
    for index in 0..tokens.len() {
        if consumed[index]
            || !tokens[index].value.contains("/equip/")
            || !tokens.get(index + 1).is_some_and(|token| token.value.eq_ignore_ascii_case("start"))
        {
            continue;
        }
        let Some(amount) = tokens.get(index + 2).filter(|amount| {
            !amount.is_line_start
                && !amount.value.contains("/equip/")
                && !is_explicit_start_token(&tokens, index + 2)
        }) else {
            return Err(pricing_failure(
                EquipmentRejectionReason::StartPriceInvalid,
                "invalid_amount",
                body,
                token_count,
                Some(tokens[index + 1].index + 1),
                attachment_count,
            ));
        };
        consumed[index] = true;
        consumed[index + 1] = true;
        consumed[index + 2] = true;
        explicit_fields.extend([tokens[index].value, tokens[index + 1].value, amount.value]);
        explicit_indices.extend([tokens[index].index, tokens[index + 1].index, amount.index]);
    }
    if !explicit_fields.is_empty() {
        for (index, token) in tokens.iter().enumerate() {
            if !consumed[index] && is_explicit_start_token(&tokens, index) {
                let detail_code = if token.value.eq_ignore_ascii_case("start") {
                    "mixed_pricing_directives"
                } else {
                    "invalid_amount"
                };
                return Err(pricing_failure(
                    EquipmentRejectionReason::StartPriceInvalid,
                    detail_code,
                    body,
                    token_count,
                    Some(token.index),
                    attachment_count,
                ));
            }
        }
    }
    let (fields, field_indices) = if !explicit_fields.is_empty() {
        (explicit_fields, explicit_indices)
    } else {
        // 统一起拍价只消费独立的 start/金额指令，附件说明和其它说明行仍保留在原正文中。
        // 扫描完整分词列表，避免合法指令掩盖后续重复、混合或畸形的 start。
        let mut fields = Vec::with_capacity(2);
        let mut field_indices = Vec::with_capacity(2);
        for (index, token) in tokens.iter().enumerate() {
            if !is_explicit_start_token(&tokens, index) {
                continue;
            }
            let detail_code = if !token.value.eq_ignore_ascii_case("start") {
                Some("invalid_amount")
            } else if !fields.is_empty() {
                Some("mixed_pricing_directives")
            } else if !token.is_line_start {
                Some("invalid_field_count")
            } else {
                None
            };
            if let Some(detail_code) = detail_code {
                return Err(pricing_failure(
                    EquipmentRejectionReason::StartPriceInvalid,
                    detail_code,
                    body,
                    token_count,
                    Some(token.index),
                    attachment_count,
                ));
            }
            let amount = tokens
                .get(index + 1)
                .filter(|amount| !token.is_line_end && !amount.is_line_start)
                .ok_or_else(|| {
                    pricing_failure(
                        EquipmentRejectionReason::StartPriceInvalid,
                        "invalid_amount",
                        body,
                        token_count,
                        Some(token.index + 1),
                        attachment_count,
                    )
                })?;
            if !amount.is_line_end {
                return Err(pricing_failure(
                    EquipmentRejectionReason::StartPriceInvalid,
                    "invalid_field_count",
                    body,
                    token_count,
                    Some(amount.index + 1),
                    attachment_count,
                ));
            }
            fields.extend([token.value, amount.value]);
            field_indices.extend([token.index, amount.index]);
        }
        (fields, field_indices)
    };
    if fields.len() == 2 && fields[0].eq_ignore_ascii_case("start") {
        let price = parse_start_price_amount(fields[1]).ok_or_else(|| {
            pricing_failure(
                EquipmentRejectionReason::StartPriceInvalid,
                "invalid_amount",
                body,
                token_count,
                Some(field_indices[1]),
                attachment_count,
            )
        })?;
        prices.fill(price);
        return Ok(prices);
    }
    let (directives, remainder) = fields.as_chunks::<3>();
    if !remainder.is_empty() {
        let detail_code =
            if fields.len() == 2 { "expected_start_keyword" } else { "invalid_field_count" };
        return Err(pricing_failure(
            EquipmentRejectionReason::StartPriceInvalid,
            detail_code,
            body,
            token_count,
            Some(field_indices[fields.len().saturating_sub(remainder.len())]),
            attachment_count,
        ));
    }

    let mut seen = vec![false; attachments.len()];
    for (index, directive) in directives.iter().enumerate() {
        if !directive[1].eq_ignore_ascii_case("start") {
            return Err(pricing_failure(
                EquipmentRejectionReason::StartPriceInvalid,
                "expected_start_keyword",
                body,
                token_count,
                Some(field_indices[index * 3 + 1]),
                attachment_count,
            ));
        }
        let (equipment_id, equipment_key) = parse_start_equipment_reference(directive[0])
            .ok_or_else(|| {
                pricing_failure(
                    EquipmentRejectionReason::StartPriceInvalid,
                    "invalid_equipment_reference",
                    body,
                    token_count,
                    Some(field_indices[index * 3]),
                    attachment_count,
                )
            })?;
        let target = *index_by_id.get(equipment_id).ok_or_else(|| {
            pricing_failure(
                EquipmentRejectionReason::StartPriceAttachmentNotFound,
                "attachment_not_found",
                body,
                token_count,
                Some(field_indices[index * 3]),
                attachment_count,
            )
        })?;
        let matched = attachments[target]
            .key
            .with_bytes(|key| key.eq_ignore_ascii_case(equipment_key.as_bytes()))
            .unwrap_or(false);
        if !matched {
            return Err(pricing_failure(
                EquipmentRejectionReason::StartPriceIdentityMismatch,
                "identity_mismatch",
                body,
                token_count,
                Some(field_indices[index * 3]),
                attachment_count,
            ));
        }
        if seen[target] {
            return Err(pricing_failure(
                EquipmentRejectionReason::StartPriceDuplicate,
                "duplicate_attachment",
                body,
                token_count,
                Some(field_indices[index * 3]),
                attachment_count,
            ));
        }
        prices[target] = parse_start_price_amount(directive[2]).ok_or_else(|| {
            pricing_failure(
                EquipmentRejectionReason::StartPriceInvalid,
                "invalid_amount",
                body,
                token_count,
                Some(field_indices[index * 3 + 2]),
                attachment_count,
            )
        })?;
        seen[target] = true;
    }
    Ok(prices)
}

fn collect_pricing_tokens(body: &str) -> Vec<PricingToken<'_>> {
    let mut tokens = Vec::new();
    // 直接借用原文；CRLF 多出的空行不产生 token，保留原换行规范化后的首尾标记。
    for line in body.split(['\r', '\n']) {
        let mut fields = strip_start_price_comment(line).split_whitespace().peekable();
        let mut is_line_start = true;
        while let Some(value) = fields.next() {
            tokens.push(PricingToken {
                value,
                index: tokens.len(),
                is_line_start,
                is_line_end: fields.peek().is_none(),
            });
            is_line_start = false;
        }
    }
    tokens
}

/// 识别明确的 start 形态；普通说明中的 starting/starter 或非金额句子不触发定价。
fn is_explicit_start_token(tokens: &[PricingToken<'_>], index: usize) -> bool {
    let value = tokens[index].value;
    let marker = value
        .trim_start_matches(['"', '\'', '`', '[', '('])
        .trim_end_matches(['"', '\'', '`', ']', ')']);
    let Some(prefix) = marker.get(..5) else {
        return false;
    };
    if !prefix.eq_ignore_ascii_case("start") {
        return false;
    }
    let Some(suffix) = marker.get(5..) else {
        return false;
    };
    let compact_amount = suffix
        .trim_start_matches(['+', '-', '.', ','])
        .starts_with(|character: char| character.is_ascii_digit());
    suffix.starts_with(['=', ':'])
        || compact_amount
        || (suffix.is_empty()
            && (index
                .checked_sub(1)
                .and_then(|previous| tokens.get(previous))
                .is_some_and(|token| token.value.contains("/equip/"))
                || tokens.get(index + 1).is_some_and(|token| {
                    token.value.starts_with(|character: char| {
                        character.is_ascii_digit() || matches!(character, '+' | '-' | '.')
                    })
                })
                || (tokens[index].is_line_start
                    && (tokens[index].is_line_end || tokens.len() == 2 && index == 0))))
}

/// 只有行首或空白后的 `#` 才开始注释，装备 URL 自身的 fragment 仍属于 URL token。
fn strip_start_price_comment(value: &str) -> &str {
    value
        .char_indices()
        .find_map(|(index, character)| {
            (character == '#'
                && (index == 0
                    || value[..index].chars().next_back().is_some_and(char::is_whitespace)))
            .then_some(&value[..index])
        })
        .unwrap_or(value)
}

fn parse_start_equipment_reference(value: &str) -> Option<(&str, &str)> {
    let value = value.trim_end_matches(equipment_reference_sentence_punctuation);
    let value = if value.starts_with('<') || value.ends_with('>') {
        value.strip_circumfix('<', '>')?
    } else {
        value
    };
    if value.is_empty() || value.chars().any(char::is_control) {
        return None;
    }
    let without_fragment = value.split_once('#').map_or(value, |(prefix, _)| prefix);
    let path = without_fragment.split_once('?').map_or(without_fragment, |(prefix, _)| prefix);
    let marker = "/equip/";
    let suffix = path.rsplit_once(marker)?.1;
    let mut fields = suffix.split('/');
    let equipment_id = fields.next()?;
    let equipment_key = fields.next()?;
    if fields.next().is_some()
        || !decimal_identity(equipment_id)
        || equipment_key.len() != 10
        || !equipment_key.bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        return None;
    }
    Some((equipment_id, equipment_key))
}

fn parse_start_price_amount(value: &str) -> Option<i64> {
    if value.is_empty() || value.len() > 32 {
        return None;
    }
    let (numeric, factor, decimal_allowed) = if let Some(numeric) = value.strip_suffix(['k', 'K']) {
        (numeric, 1_000_i128, true)
    } else if let Some(numeric) = value.strip_suffix(['m', 'M']) {
        (numeric, 1_000_000_i128, true)
    } else {
        (value, 1_i128, false)
    };
    let (integer, fraction) = numeric
        .split_once('.')
        .map_or((numeric, None), |(integer, fraction)| (integer, Some(fraction)));
    let integer = parse_grouped_amount_integer(integer)?;
    let mut amount = integer.checked_mul(factor)?;
    if let Some(fraction) = fraction {
        if !decimal_allowed
            || fraction.is_empty()
            || fraction.contains('.')
            || !fraction.bytes().all(|byte| byte.is_ascii_digit())
        {
            return None;
        }
        let scale = 10_i128.checked_pow(u32::try_from(fraction.len()).ok()?)?;
        let scaled_fraction = parse_ascii_amount_digits(fraction)?.checked_mul(factor)?;
        if scaled_fraction % scale != 0 {
            return None;
        }
        amount = amount.checked_add(scaled_fraction / scale)?;
    }
    i64::try_from(amount).ok().filter(|amount| (1..=MAX_BID_AMOUNT).contains(amount))
}

fn equipment_reference_sentence_punctuation(character: char) -> bool {
    matches!(character, '.' | ',' | ';' | '!' | '?' | '。' | '，' | '；' | '！' | '？')
}

fn parse_grouped_amount_integer(value: &str) -> Option<i128> {
    if !value.contains(',') {
        return parse_ascii_amount_digits(value);
    }
    let mut groups = value.split(',');
    let first = groups.next()?;
    if first.is_empty() || first.len() > 3 {
        return None;
    }
    let mut amount = parse_ascii_amount_digits(first)?;
    for group in groups {
        if group.len() != 3 {
            return None;
        }
        amount = amount.checked_mul(1_000)?.checked_add(parse_ascii_amount_digits(group)?)?;
    }
    Some(amount)
}

fn parse_ascii_amount_digits(value: &str) -> Option<i128> {
    if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    value.bytes().try_fold(0_i128, |amount, digit| {
        amount.checked_mul(10)?.checked_add(i128::from(digit - b'0'))
    })
}

#[cfg(test)]
mod tests {
    use auction_domain::EquipmentKey;

    use super::{parse_start_price_amount, resolve_start_price_plan};
    use crate::ports::mail::{
        EquipmentRejectionReason, MailEquipmentAttachment, MailNotificationFields,
        MailNotificationTemplate,
    };

    const ATTACHED: &str = "https://hentaiverse.org/equip/900000001/0123456789";

    fn rejection(body: &str, default_price: i64) -> EquipmentRejectionReason {
        let attachment = MailEquipmentAttachment {
            external_equipment_id: "900000001".to_owned(),
            key: EquipmentKey::new("0123456789").expect("固定装备 key"),
        };
        resolve_start_price_plan(body, &[attachment], default_price)
            .expect_err("起拍价指令必须被拒收")
            .reason
    }

    /// 起拍价解析的每条失败路径都产出模板表闭集内的原因，说明信能够入队；从闭集删掉任一原因，
    /// 这里失败，而不是让生产环境的入站邮件反复重试。
    #[test]
    fn pricing_failures_produce_bound_rejection_reasons() {
        let binding = MailNotificationTemplate::AuctionEquipmentRejected.binding();
        let cases = [
            (String::new(), 0, EquipmentRejectionReason::StartPriceInvalid),
            ("start abc".to_owned(), 50_000, EquipmentRejectionReason::StartPriceInvalid),
            (
                "https://hentaiverse.org/equip/999/0123456789 start 5k".to_owned(),
                50_000,
                EquipmentRejectionReason::StartPriceAttachmentNotFound,
            ),
            (
                "https://hentaiverse.org/equip/900000001/abcdefabcd start 5k".to_owned(),
                50_000,
                EquipmentRejectionReason::StartPriceIdentityMismatch,
            ),
            (
                format!("{ATTACHED} start 5k\n{ATTACHED} start 6k"),
                50_000,
                EquipmentRejectionReason::StartPriceDuplicate,
            ),
        ];
        for (body, default_price, expected) in cases {
            let reason = rejection(&body, default_price);
            assert_eq!(reason, expected, "{body}");
            assert!(
                binding.admits(MailNotificationFields {
                    origin: binding.origin.as_str(),
                    world: "main",
                    result_code: Some(reason.as_str()),
                    user_key_user_id: None,
                    body: None,
                }),
                "{reason:?} 不在拒收说明的结果码闭集内"
            );
        }
    }

    fn attachment(id: &str, key: &str) -> MailEquipmentAttachment {
        MailEquipmentAttachment {
            external_equipment_id: id.to_owned(),
            key: EquipmentKey::new(key).expect("固定装备 key"),
        }
    }

    const FIRST: &str = "https://hentaiverse.org/equip/900000001/0123456789";
    const SECOND: &str = "https://hentaiverse.org/isekai/equip/900000002/abcdef0123";

    fn plan(
        body: &str,
        default_price: i64,
    ) -> Result<Vec<i64>, (EquipmentRejectionReason, &'static str)> {
        let attachments =
            [attachment("900000001", "0123456789"), attachment("900000002", "abcdef0123")];
        resolve_start_price_plan(body, &attachments, default_price)
            .map_err(|failure| (failure.reason, failure.detail_code))
    }

    #[test]
    fn start_price_directives_resolve_to_per_attachment_prices() {
        let default = 50_000;
        let cases: [(String, [i64; 2]); 14] = [
            (String::new(), [default; 2]),
            ("starting soon, starter pack".to_owned(), [default; 2]),
            ("# start 5k\n  # start nonsense".to_owned(), [default; 2]),
            ("start 5k".to_owned(), [5_000; 2]),
            ("START 1,234".to_owned(), [1_234; 2]),
            ("start 1.5k".to_owned(), [1_500; 2]),
            ("note\r\nstart 2m\r\n".to_owned(), [2_000_000; 2]),
            ("start 1000000000".to_owned(), [1_000_000_000; 2]),
            (format!("{FIRST} start 5k"), [5_000, default]),
            (format!("{FIRST} start 5k\n{SECOND} start 7k"), [5_000, 7_000]),
            (format!("{SECOND} START 7k # 备注\nAttachment: {FIRST}"), [default, 7_000]),
            (format!("<{SECOND}>. start 9k"), [default, 9_000]),
            (format!("{SECOND}?ref=1 start 9k"), [default, 9_000]),
            (
                "https://hentaiverse.org/equip/900000002/ABCDEF0123 start 3k".to_owned(),
                [default, 3_000],
            ),
        ];
        for (body, expected) in cases {
            assert_eq!(plan(&body, default), Ok(expected.to_vec()), "{body}");
        }
    }

    #[test]
    fn malformed_start_price_directives_fail_closed_with_detail_codes() {
        use EquipmentRejectionReason::{
            StartPriceAttachmentNotFound, StartPriceDuplicate, StartPriceIdentityMismatch,
            StartPriceInvalid,
        };
        let cases: [(String, i64, (EquipmentRejectionReason, &str)); 24] = [
            ("start 5k".to_owned(), 0, (StartPriceInvalid, "invalid_default_price")),
            (String::new(), 1_000_000_001, (StartPriceInvalid, "invalid_default_price")),
            ("start abc".to_owned(), 5, (StartPriceInvalid, "invalid_amount")),
            ("start 0".to_owned(), 5, (StartPriceInvalid, "invalid_amount")),
            ("start 1.5".to_owned(), 5, (StartPriceInvalid, "invalid_amount")),
            ("start 1,23".to_owned(), 5, (StartPriceInvalid, "invalid_amount")),
            ("start 1000000001".to_owned(), 5, (StartPriceInvalid, "invalid_amount")),
            ("start 99999999999999999999999".to_owned(), 5, (StartPriceInvalid, "invalid_amount")),
            ("start".to_owned(), 5, (StartPriceInvalid, "invalid_amount")),
            ("start5k".to_owned(), 5, (StartPriceInvalid, "invalid_amount")),
            ("start=5k".to_owned(), 5, (StartPriceInvalid, "invalid_amount")),
            ("start 5k 6k".to_owned(), 5, (StartPriceInvalid, "invalid_field_count")),
            ("note start 5k".to_owned(), 5, (StartPriceInvalid, "invalid_field_count")),
            ("start 5k\nstart 6k".to_owned(), 5, (StartPriceInvalid, "mixed_pricing_directives")),
            (
                format!("{FIRST} start 5k\nstart 6k"),
                5,
                (StartPriceInvalid, "mixed_pricing_directives"),
            ),
            (format!("{FIRST} start 5k\nstart=7"), 5, (StartPriceInvalid, "invalid_amount")),
            (format!("{FIRST} start"), 5, (StartPriceInvalid, "invalid_amount")),
            (format!("{FIRST} start 0"), 5, (StartPriceInvalid, "invalid_amount")),
            (
                "https://x/equip/abc/0123456789 start 5k".to_owned(),
                5,
                (StartPriceInvalid, "invalid_equipment_reference"),
            ),
            (
                "https://x/equip/900000001/012345678 start 5k".to_owned(),
                5,
                (StartPriceInvalid, "invalid_equipment_reference"),
            ),
            (
                "https://x/equip/900000009/0123456789 start 5k".to_owned(),
                5,
                (StartPriceAttachmentNotFound, "attachment_not_found"),
            ),
            (
                "https://x/equip/900000001/abcdef0123 start 5k".to_owned(),
                5,
                (StartPriceIdentityMismatch, "identity_mismatch"),
            ),
            (
                format!("{FIRST} start 5k\n{FIRST} start 6k"),
                5,
                (StartPriceDuplicate, "duplicate_attachment"),
            ),
            (format!("{FIRST} start 5k\n{SECOND} start"), 5, (StartPriceInvalid, "invalid_amount")),
        ];
        for (body, default, expected) in cases {
            assert_eq!(plan(&body, default), Err(expected), "{body}");
        }
    }

    #[test]
    fn attachments_must_be_present_with_unique_decimal_ids() {
        let key = |id: &str| attachment(id, "0123456789");
        let run = |attachments: &[MailEquipmentAttachment]| {
            resolve_start_price_plan("start 5k", attachments, 5)
                .map_err(|failure| (failure.reason, failure.detail_code, failure.attachment_count))
        };
        assert_eq!(
            run(&[]),
            Err((EquipmentRejectionReason::StartPriceInvalid, "invalid_attachment_count", 0))
        );
        for ids in [["abc", "1"], ["1", "1"], ["", "2"]] {
            let attachments = ids.map(key);
            assert_eq!(
                run(&attachments),
                Err((EquipmentRejectionReason::StartPriceInvalid, "invalid_attachment_id", 2)),
                "{ids:?}"
            );
        }
    }

    #[test]
    fn amount_parser_accepts_grouped_and_suffixed_integers_only() {
        let accepted = [
            ("5", 5),
            ("1,000", 1_000),
            ("12,345,678", 12_345_678),
            ("5k", 5_000),
            ("1.5K", 1_500),
            ("0.001m", 1_000),
            ("1,234.5k", 1_234_500),
            ("1000000000", 1_000_000_000),
            ("1000m", 1_000_000_000),
        ];
        for (value, expected) in accepted {
            assert_eq!(parse_start_price_amount(value), Some(expected), "{value}");
        }
        for value in [
            "",
            "0",
            "-5",
            "+5",
            "1.5",
            "5.k",
            ".5k",
            "1.2.3k",
            "1.2345k",
            "1,00",
            ",100",
            "1,0000",
            "1,,000",
            "٣",
            "5kk",
            "k",
            "1000000001",
            "1001m",
            "1.001m1",
            &"9".repeat(33),
        ] {
            assert_eq!(parse_start_price_amount(value), None, "{value}");
        }
    }
}
