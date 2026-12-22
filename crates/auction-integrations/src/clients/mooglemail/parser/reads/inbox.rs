//! Inbox 与 Read Mail 的真实收件列表解析；页签来源由调用方明确指定。

use std::collections::HashSet;

use auction_application::settlement::SYSTEM_RETURN_SENDER;
use scraper::Html;

use crate::clients::mooglemail::parser::{
    MAX_INBOX_ROWS_PER_PAGE, MAX_SUMMARY_SUBJECT_BYTES, MoogleMailActionState, MoogleMailInboxPage,
    MoogleMailParser, MoogleMailSummary, extract_mid, normalize_text, parse_next_page,
    parse_page_time, parse_world_marker, protocol, read_selector, unique_element,
    valid_inbox_header,
};
use crate::clients::mooglemail::protocol::valid_line;
use crate::clients::mooglemail::{MoogleMailError, MoogleMailOperation, MoogleMailWorld};
use crate::safe_diagnostics;

impl MoogleMailParser {
    /// 严格解析一页 inbox，去重已见 MID；非空页若全部重复仍按协议漂移处理。
    pub fn scan_inbox_page(
        &self,
        document: &[u8],
        world: MoogleMailWorld,
        page: usize,
        seen: &mut HashSet<String>,
    ) -> Result<MoogleMailInboxPage, MoogleMailError> {
        self.scan_received_page(document, world, page, seen, MoogleMailOperation::Inbox)
    }

    /// Read Mail 只供已知邮件恢复和普通观测，不能从历史列表创建新业务指令。
    pub fn scan_read_mail_page(
        &self,
        document: &[u8],
        world: MoogleMailWorld,
        page: usize,
        seen: &mut HashSet<String>,
    ) -> Result<MoogleMailInboxPage, MoogleMailError> {
        self.scan_received_page(document, world, page, seen, MoogleMailOperation::ReadMail)
    }

    fn scan_received_page(
        &self,
        document: &[u8],
        world: MoogleMailWorld,
        page: usize,
        seen: &mut HashSet<String>,
        operation: MoogleMailOperation,
    ) -> Result<MoogleMailInboxPage, MoogleMailError> {
        let filter = match operation {
            MoogleMailOperation::Inbox => "inbox",
            MoogleMailOperation::ReadMail => "read",
            _ => return Err(protocol(operation, world)),
        };
        let source = str::from_utf8(document).map_err(safe_diagnostics::warn_map_world(
            "mooglemail_read",
            "decode_inbox_page",
            world.as_str(),
            || protocol(operation, world),
        ))?;
        if source.trim().is_empty() {
            return Err(protocol(operation, world));
        }
        let document = Html::parse_document(source);
        let table_selector = read_selector!("table#mmail_list", operation, world)?;
        let table = unique_element(document.select(table_selector), operation, world)?;
        let row_selector = read_selector!("tr", operation, world)?;
        // 多保留一行用于拒绝超限；不先为所有异常行分配临时索引。
        let rows = table.select(row_selector).take(MAX_INBOX_ROWS_PER_PAGE + 2).collect::<Vec<_>>();
        if rows.is_empty() || rows.len().saturating_sub(1) > MAX_INBOX_ROWS_PER_PAGE {
            return Err(protocol(operation, world));
        }
        if !valid_inbox_header(rows[0]) {
            return Err(protocol(operation, world));
        }

        let cell_selector = read_selector!("td", operation, world)?;
        let empty_selector = read_selector!("td#mmail_nnm", operation, world)?;
        let world_marker = parse_world_marker(&document, world);
        let mut summaries = Vec::with_capacity(rows.len().saturating_sub(1));
        let mut empty_row = false;
        for row in rows.iter().skip(1) {
            let cells = row.select(cell_selector).take(5).collect::<Vec<_>>();
            let is_empty = row.select(empty_selector).take(2).count() == 1;
            if is_empty {
                if cells.len() != 1 || empty_row || !summaries.is_empty() {
                    return Err(protocol(operation, world));
                }
                empty_row = true;
                continue;
            }
            if empty_row || cells.len() != 4 {
                return Err(protocol(operation, world));
            }
            let onclick = row.value().attr("onclick").ok_or_else(|| protocol(operation, world))?;
            let external_mail_id =
                extract_mid(onclick).ok_or_else(|| protocol(operation, world))?;
            // 翻页期间新邮件到达可能重复 MID，跳过已见行；去重不等于远端一致性快照，
            // 调用方必须读到末页才允许详情 GET 改变列表成员关系。
            if !seen.insert(external_mail_id.clone()) {
                continue;
            }
            let sender = normalize_text(cells[0].text().collect::<String>());
            let mut subject = normalize_text(cells[1].text().collect::<String>());
            // 列表主题只是投影，业务只采信详情原文：玩家写入的控制字符换成可见替换符，不让整页
            // 失败；系统发件人的主题不改写，仍失败关闭。
            if sender != SYSTEM_RETURN_SENDER && subject.contains(char::is_control) {
                subject = subject.replace(char::is_control, "\u{FFFD}");
            }
            let received_minute_raw = normalize_text(cells[2].text().collect::<String>());
            let received_at = parse_page_time(&received_minute_raw, operation, world)?;
            if !valid_line(&sender, 256, false)
                || !valid_line(&subject, MAX_SUMMARY_SUBJECT_BYTES, true)
            {
                return Err(protocol(operation, world));
            }
            summaries.push(MoogleMailSummary {
                external_mail_id,
                world,
                sender,
                subject,
                received_at,
                received_minute_raw,
                world_marker,
            });
        }
        if !empty_row && summaries.is_empty() {
            return Err(protocol(operation, world));
        }
        let has_next_page = parse_next_page(&document, world, page, filter, operation)?;
        Ok(MoogleMailInboxPage { summaries, has_next_page })
    }

    /// 缺失只有完整的远端邮件不存在提示才能证明；列表缺席、登录页和结构漂移均不等价。
    pub(crate) fn parse_action_state_or_missing(
        &self,
        document: &[u8],
        world: MoogleMailWorld,
    ) -> Result<Option<MoogleMailActionState>, MoogleMailError> {
        let error = match self.parse_action_state(document, world) {
            Ok(state) => return Ok(Some(state)),
            Err(error) => error,
        };
        self.confirm_mail_missing(document, world, error)
    }

    /// 完整的“邮件不存在”提示才证明缺失，否则原样返回给定错误；Inbox 与 Sent 详情共用。
    pub(crate) fn confirm_mail_missing(
        &self,
        document: &[u8],
        world: MoogleMailWorld,
        error: MoogleMailError,
    ) -> Result<Option<MoogleMailActionState>, MoogleMailError> {
        let source = str::from_utf8(document).map_err(safe_diagnostics::warn_map_world(
            "mooglemail_read",
            "decode_missing_detail",
            world.as_str(),
            || error,
        ))?;
        let html = Html::parse_document(source);
        let content = read_selector!(
            "#mmail_outer, form#mailform, #mmail_attachpanes",
            MoogleMailOperation::Detail,
            world,
        )?;
        if html.select(content).next().is_some() {
            return Err(error);
        }
        let message_selector =
            read_selector!("#messagebox_inner", MoogleMailOperation::Detail, world)?;
        let mut messages = html.select(message_selector);
        let Some(message) = messages.next() else { return Err(error) };
        let hidden = read_selector!(
            "script, style, noscript, textarea",
            MoogleMailOperation::Detail,
            world
        )?;
        // 只接受完整的邮件缺失提示；其他对象不存在、隐藏正文或残缺详情都不能证明 Take。
        // 线上提示带 MoogleMail 的语气词（`, kupo!`），旧页面没有；两个完整形态之外不放宽。
        let text = normalize_text(message.text().collect::<String>());
        let text = text.trim_end_matches('.');
        let missing = text.eq_ignore_ascii_case("Mail does not exist")
            || text.eq_ignore_ascii_case("Mail does not exist, kupo!");
        if messages.next().is_none()
            && !matches!(message.value().name(), "script" | "style" | "noscript" | "textarea")
            && message.select(hidden).next().is_none()
            && missing
        {
            Ok(None)
        } else {
            Err(error)
        }
    }
}
