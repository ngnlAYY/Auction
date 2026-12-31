//! 外部账号与通知面的阈值评估。

use super::super::OperationsAlertError;
use super::super::model::{
    OperationsAlertCredentialSnapshot, OperationsAlertForumSnapshot, OperationsAlertMailSnapshot,
    OperationsAlertNotificationSnapshot, OperationsAlertSourceObservation,
};
use super::super::signals::thresholds::reached;
use super::super::signals::{
    OPERATIONS_ALERT_MAIL_POLL_STALL_AGE, OperationsAlertKind, OperationsAlertSource, SignalSet,
};
use super::inconsistent_watermark;

pub(super) fn evaluate_mail(
    snapshot: Option<OperationsAlertMailSnapshot>,
) -> Result<OperationsAlertSourceObservation, OperationsAlertError> {
    let Some(snapshot) = snapshot else {
        return OperationsAlertSourceObservation::unavailable(OperationsAlertSource::Mail);
    };
    if snapshot.last_poll_age_seconds < 0
        || snapshot.consecutive_failures < 0
        || snapshot.sent_pages_scanned.is_some_and(|pages| pages < 0)
        || snapshot.sent_page_limit.is_some_and(|limit| !(1..=1_000).contains(&limit))
        || snapshot.sent_pages_scanned.is_some() != snapshot.sent_page_limit.is_some()
    {
        return Err(OperationsAlertError::Invalid);
    }
    let mut signals = SignalSet::new(OperationsAlertSource::Mail);
    // 显式暂停的邮箱已在读取层排除；这里只判断失败计数与水位超限。
    signals.raise(
        snapshot.consecutive_failures > 0
            || reached(snapshot.last_poll_age_seconds, OPERATIONS_ALERT_MAIL_POLL_STALL_AGE),
        OperationsAlertKind::MailPollStalled,
        "mail",
        snapshot.consecutive_failures,
        snapshot.last_poll_age_seconds,
    )?;
    if let (Some(pages), Some(limit)) = (snapshot.sent_pages_scanned, snapshot.sent_page_limit)
        && pages > 0
        && pages.saturating_mul(100) >= limit.saturating_mul(80)
    {
        signals.raise(true, OperationsAlertKind::MailSentPageLimitApproaching, "mail", pages, 0)?;
    }
    signals.available()
}

pub(super) fn evaluate_credential(
    snapshot: Option<OperationsAlertCredentialSnapshot>,
) -> Result<OperationsAlertSourceObservation, OperationsAlertError> {
    let Some(snapshot) = snapshot else {
        return OperationsAlertSourceObservation::unavailable(OperationsAlertSource::Credential);
    };
    if snapshot.invalid_mail_cookie < 0 || snapshot.invalid_external_api < 0 {
        return Err(OperationsAlertError::Invalid);
    }
    let mut signals = SignalSet::new(OperationsAlertSource::Credential);
    for (scope, count) in [
        ("mail_cookie", snapshot.invalid_mail_cookie),
        ("external_api", snapshot.invalid_external_api),
    ] {
        signals.raise(count > 0, OperationsAlertKind::CredentialInvalid, scope, count, 0)?;
    }
    signals.available()
}

pub(super) fn evaluate_forum(
    snapshot: Option<OperationsAlertForumSnapshot>,
) -> Result<OperationsAlertSourceObservation, OperationsAlertError> {
    let Some(snapshot) = snapshot else {
        return OperationsAlertSourceObservation::unavailable(OperationsAlertSource::Forum);
    };
    if inconsistent_watermark(snapshot.sync_failed_count, snapshot.oldest_sync_failed_age_seconds)
        || inconsistent_watermark(
            snapshot.message_failed_count,
            snapshot.oldest_message_failed_age_seconds,
        )
        || snapshot.remote_page_count.is_some_and(|pages| pages < 0)
        || snapshot.remote_page_limit.is_some_and(|limit| !(1..=1_000).contains(&limit))
        || snapshot.remote_page_count.is_some() != snapshot.remote_page_limit.is_some()
    {
        return Err(OperationsAlertError::Invalid);
    }
    let mut signals = SignalSet::new(OperationsAlertSource::Forum);
    signals.raise(
        snapshot.sync_failed_count > 0,
        OperationsAlertKind::ForumSyncFailed,
        "forum",
        snapshot.sync_failed_count,
        snapshot.oldest_sync_failed_age_seconds,
    )?;
    signals.raise(
        snapshot.message_failed_count > 0,
        OperationsAlertKind::ForumMessageFailed,
        "forum",
        snapshot.message_failed_count,
        snapshot.oldest_message_failed_age_seconds,
    )?;
    if let (Some(pages), Some(limit)) = (snapshot.remote_page_count, snapshot.remote_page_limit)
        && pages > 0
        && pages.saturating_mul(100) >= limit.saturating_mul(80)
    {
        signals.raise(
            true,
            OperationsAlertKind::ForumTopicPageLimitApproaching,
            "forum",
            pages,
            0,
        )?;
    }
    signals.available()
}

pub(super) fn evaluate_notification(
    snapshot: Option<OperationsAlertNotificationSnapshot>,
) -> Result<OperationsAlertSourceObservation, OperationsAlertError> {
    let Some(snapshot) = snapshot else {
        return OperationsAlertSourceObservation::unavailable(OperationsAlertSource::Notification);
    };
    if inconsistent_watermark(snapshot.failed_count, snapshot.oldest_failed_age_seconds)
        || inconsistent_watermark(
            snapshot.postage_insufficient_count,
            snapshot.oldest_postage_age_seconds,
        )
        || snapshot.postage_insufficient_count > snapshot.failed_count
        || inconsistent_watermark(
            snapshot.stalled_watch_event_count,
            snapshot.oldest_stalled_watch_event_age_seconds,
        )
    {
        return Err(OperationsAlertError::Invalid);
    }
    let mut signals = SignalSet::new(OperationsAlertSource::Notification);
    // 邮资不足是失败的一个子集，仍计入总失败水位，不互相替代。
    signals.raise(
        snapshot.postage_insufficient_count > 0,
        OperationsAlertKind::NotificationPostageInsufficient,
        "notification",
        snapshot.postage_insufficient_count,
        snapshot.oldest_postage_age_seconds,
    )?;
    // 停滞的关注事件意味着提醒没有发出，并入同一信号：计数相加、年龄取最久。
    let undelivered = snapshot
        .failed_count
        .checked_add(snapshot.stalled_watch_event_count)
        .ok_or(OperationsAlertError::Invalid)?;
    signals.raise(
        undelivered > 0,
        OperationsAlertKind::NotificationDeliveryFailed,
        "notification",
        undelivered,
        snapshot.oldest_failed_age_seconds.max(snapshot.oldest_stalled_watch_event_age_seconds),
    )?;
    signals.available()
}
