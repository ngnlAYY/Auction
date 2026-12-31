//! 论坛竞价命令、通知选项和金额解析。

use std::collections::HashSet;

use auction_application::admin::{
    AdminForumBidPost, AdminForumCommand, MAX_FORUM_COMMAND_LOT_CODES, MAX_FORUM_LINE_BYTES,
    MAX_FORUM_POST_ITEMS,
};
use auction_domain::valid_text;

use super::CREDIT_GRID;
use super::model::ParsedPost;

/// 任何玩家都能写出超限的行或帖子；超限只降级为本行或本帖的告警，不得让整场主题解析失败。
/// 行号始终取自原文，降级不改变其余命令派生的命令身份。
pub(super) fn parse_bid_post(post: ParsedPost, lot_codes: &HashSet<&str>) -> AdminForumBidPost {
    let post_id = post.id.clone();
    if post.edited {
        let warning = super::results::warning(
            0,
            "edited_post_ignored",
            "edited posts cannot create bids or commands",
            None,
            Some(post_id),
        );
        return AdminForumBidPost {
            post: super::results::map_post(post),
            commands: Vec::new(),
            warnings: vec![warning],
            ignored: true,
        };
    }

    let mut commands = Vec::new();
    let mut warnings = Vec::new();
    let actor = post
        .author_id
        .clone()
        .or_else(|| post.author.clone())
        .filter(|value| valid_text(value, 256));
    for (line_index, line) in super::text::normalized_lines(&post.text).enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        match parse_command_line(trimmed, line_index + 1, lot_codes, actor.as_deref()) {
            Ok(Some(_)) if commands.len() == MAX_FORUM_POST_ITEMS => {
                // 只在首个被丢弃的命令行记一次，并保证告警已满时这条说明仍在。
                warnings.truncate(MAX_FORUM_POST_ITEMS - 1);
                warnings.push(super::results::warning(
                    line_index + 1,
                    "too_many_commands",
                    "the post exceeds the command limit; this and later lines are not applied",
                    Some(trimmed),
                    Some(post_id),
                ));
                break;
            }
            Ok(Some(command)) => commands.push(command),
            // 论坛只接受普通出价；代理命令属于 Web 专属能力，且按产品约定不写入系统更新楼。
            Ok(None) => {}
            Err((code, message)) => {
                if warnings.len() < MAX_FORUM_POST_ITEMS {
                    warnings.push(super::results::warning(
                        line_index + 1,
                        code,
                        message,
                        Some(trimmed),
                        Some(post_id.clone()),
                    ));
                }
            }
        }
    }
    AdminForumBidPost { post: super::results::map_post(post), commands, warnings, ignored: false }
}

fn parse_command_line(
    line: &str,
    line_number: usize,
    lot_codes: &HashSet<&str>,
    actor: Option<&str>,
) -> Result<Option<AdminForumCommand>, (&'static str, &'static str)> {
    let mut tokens = line.split_whitespace().peekable();
    let mut codes = Vec::new();
    let mut unknown_lot = false;
    let mut too_many_lots = false;
    while let Some(raw) = tokens.peek().copied() {
        let Some(code) = super::results::normalize_lot_code(raw) else {
            break;
        };
        if !lot_codes.contains(code.as_str()) {
            unknown_lot = true;
        }
        if codes.len() < MAX_FORUM_COMMAND_LOT_CODES {
            codes.push(code);
        } else {
            too_many_lots = true;
        }
        tokens.next();
    }
    if codes.is_empty() {
        return Err(("invalid_command", "a command must start with one or more lot codes"));
    }
    let action = tokens
        .next()
        .ok_or(("missing_action", "a lot code must be immediately followed by a bid or command"))?
        .to_ascii_lowercase();
    if action == "proxy" {
        return Ok(None);
    }
    if unknown_lot {
        return Err(("unknown_lot", "lot code is not present in the catalog"));
    }
    if too_many_lots {
        return Err(("too_many_lots", "a command line lists too many lot codes"));
    }
    if line.len() > MAX_FORUM_LINE_BYTES {
        return Err(("line_too_long", "the command line is too long"));
    }
    let mut command = AdminForumCommand {
        line: line_number,
        text: line.to_owned(),
        actor: actor.map(str::to_owned),
        lot_codes: codes,
        kind: String::new(),
        amount: None,
        notify: None,
    };
    match action.as_str() {
        "start" => command.kind = "start".to_owned(),
        "cancel" => command.kind = "cancel".to_owned(),
        "notify" => {
            command.kind = "notify".to_owned();
            command.notify = Some(parse_notify_mode(&mut tokens)?);
        }
        _ => {
            command.kind = "bid".to_owned();
            command.amount = Some(parse_amount(&action).map_err(|_| {
                ("invalid_action", "the action is not start, cancel, notify, or a credits amount")
            })?);
        }
    }
    if command.kind != "notify"
        && tokens.peek().is_some_and(|token| token.eq_ignore_ascii_case("notify"))
    {
        tokens.next();
        command.notify = Some(parse_notify_mode(&mut tokens)?);
    }
    if tokens.next().is_some() {
        return Err(("extra_words", "other words are not allowed in a forum bid line"));
    }
    Ok(Some(command))
}

fn parse_notify_mode<'a>(
    tokens: &mut impl Iterator<Item = &'a str>,
) -> Result<String, (&'static str, &'static str)> {
    let Some(mode) = tokens.next() else {
        return Ok("both".to_owned());
    };
    match mode.to_ascii_lowercase().as_str() {
        "pm" if tokens.next().is_none() => Ok("pm".to_owned()),
        "mm" if tokens.next().is_none() => Ok("mm".to_owned()),
        _ => Err(("invalid_notify", "notify must optionally be followed by pm or mm")),
    }
}

pub(super) fn parse_amount(raw: &str) -> Result<i64, ()> {
    parse_positive_amount(raw, true)
}

pub(super) fn parse_catalog_amount(raw: &str) -> Result<i64, ()> {
    parse_positive_amount(raw, false)
}

fn parse_positive_amount(raw: &str, require_credit_grid: bool) -> Result<i64, ()> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Err(());
    }
    let (number, multiplier) = match raw.as_bytes().last().copied() {
        Some(b'k' | b'K') => (&raw[..raw.len() - 1], 1_000_i128),
        Some(b'm' | b'M') => (&raw[..raw.len() - 1], 1_000_000_i128),
        _ => (raw, 1_i128),
    };
    let (whole, fraction) = number.split_once('.').unwrap_or((number, ""));
    if whole.is_empty()
        || (number.contains('.') && fraction.is_empty())
        || !whole.bytes().all(|byte| byte.is_ascii_digit())
        || !fraction.bytes().all(|byte| byte.is_ascii_digit())
        || fraction.len() > 6
    {
        return Err(());
    }
    let denominator = 10_i128.checked_pow(fraction.len() as u32).ok_or(())?;
    let whole = whole.parse::<i128>().map_err(|_| ())?;
    let fractional =
        if fraction.is_empty() { 0 } else { fraction.parse::<i128>().map_err(|_| ())? };
    let scaled =
        whole.checked_mul(denominator).and_then(|value| value.checked_add(fractional)).ok_or(())?;
    let total = scaled.checked_mul(multiplier).ok_or(())?;
    if total <= 0 || total % denominator != 0 {
        return Err(());
    }
    let amount = total / denominator;
    if require_credit_grid && amount % i128::from(CREDIT_GRID) != 0 {
        return Err(());
    }
    i64::try_from(amount).map_err(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn forum_proxy_lines_are_silently_ignored() {
        let lot_codes = HashSet::from(["One01"]);
        let post = ParsedPost {
            id: "6956801".to_owned(),
            author_id: Some("1000001".to_owned()),
            author: Some("FixtureBot".to_owned()),
            text: "One01 proxy 2m fast\nOne01 proxy lower 1.5m\nBad99 proxy 3m\nOne01 200k"
                .to_owned(),
            edited: false,
        };

        let parsed = parse_bid_post(post, &lot_codes);
        let warnings = &parsed.warnings;

        assert!(warnings.is_empty());
        assert_eq!(parsed.commands.len(), 1);
        assert_eq!(parsed.commands[0].kind, "bid");
        assert_eq!(parsed.commands[0].amount, Some(200_000));
    }

    /// 编号内部的连字符是区间写法：整行拒绝，不拼成另一个已上架编号；前缀后的连字符仍不敏感。
    #[test]
    fn forum_lot_ranges_do_not_collapse_into_another_lot() {
        let lot_codes = HashSet::from(["Hea01", "Hea102"]);
        let post = ParsedPost {
            id: "6956804".to_owned(),
            author_id: Some("1000001".to_owned()),
            author: Some("FixtureBot".to_owned()),
            text: "Hea01-02 100k\nHea-01 100k".to_owned(),
            edited: false,
        };

        let parsed = parse_bid_post(post, &lot_codes);

        assert_eq!(parsed.commands.len(), 1);
        assert_eq!(parsed.commands[0].lot_codes, ["Hea01"]);
        assert_eq!(parsed.warnings.len(), 1);
        assert_eq!(
            (parsed.warnings[0].line, parsed.warnings[0].code.as_str()),
            (1, "invalid_command")
        );
    }

    /// `start` 不带金额，可跟 notify；金额由 Worker 按 lot 起拍价计算，带金额或多余词整行拒绝。
    #[test]
    fn forum_start_lines_parse_without_amount() {
        let lot_codes = HashSet::from(["One01", "Two02"]);
        let post = ParsedPost {
            id: "6956803".to_owned(),
            author_id: Some("1000001".to_owned()),
            author: Some("FixtureBot".to_owned()),
            text: "One01 start\nOne01 Two02 START notify mm\nTwo02 start 50k".to_owned(),
            edited: false,
        };

        let parsed = parse_bid_post(post, &lot_codes);
        let warnings = &parsed.warnings;

        let forms = parsed
            .commands
            .iter()
            .map(|command| {
                (
                    command.kind.as_str(),
                    command.lot_codes.len(),
                    command.amount,
                    command.notify.as_deref(),
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(forms, [("start", 1, None, None), ("start", 2, None, Some("mm"))]);
        assert_eq!(warnings.len(), 1);
        assert_eq!((warnings[0].line, warnings[0].code.as_str()), (3, "extra_words"));
    }

    /// 首帖规则与玩家文档公布的 notify 写法都被接受；mm/pm 只按闭集记录，不在解析层决定渠道，
    /// 闭集外的参数整行拒绝。
    #[test]
    fn forum_notify_forms_from_published_rules_are_accepted() {
        let lot_codes = HashSet::from(["One01", "Two02"]);
        let post = ParsedPost {
            id: "6956802".to_owned(),
            author_id: Some("1000001".to_owned()),
            author: Some("FixtureBot".to_owned()),
            text: "One01 notify\nOne01 Two02 notify mm\nTwo02 notify PM\nOne01 200k notify\n\
                   One01 notify sms"
                .to_owned(),
            edited: false,
        };

        let parsed = parse_bid_post(post, &lot_codes);
        let warnings = &parsed.warnings;

        let forms = parsed
            .commands
            .iter()
            .map(|command| (command.kind.as_str(), command.amount, command.notify.as_deref()))
            .collect::<Vec<_>>();
        assert_eq!(
            forms,
            [
                ("notify", None, Some("both")),
                ("notify", None, Some("mm")),
                ("notify", None, Some("pm")),
                ("bid", Some(200_000), Some("both")),
            ]
        );
        assert_eq!(parsed.commands[1].lot_codes, ["One01", "Two02"]);
        assert_eq!(warnings.len(), 1);
        assert_eq!((warnings[0].line, warnings[0].code.as_str()), (5, "invalid_notify"));
    }
}
