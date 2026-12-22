//! 告警台投影与命令边界：只验证纯应用层闭集、分页校验和幂等摘要，
//! 不连接数据库、不发送通知。

use std::assert_matches;
use std::collections::BTreeSet;

use auction_application::operations::{
    OperationsAlertConsoleEntry, OperationsAlertConsolePage, OperationsAlertConsoleQuery,
    OperationsAlertError, OperationsAlertFilter, OperationsAlertKind,
    OperationsAlertOperatorCommand, OperationsAlertSource, parse_alert_id,
};
use auction_time::{Duration, Timestamp};
use uuid::Uuid;

#[test]
fn every_alert_kind_has_a_unique_runbook_anchor_per_source() {
    let mut anchors = BTreeSet::new();
    for kind in OperationsAlertKind::ALL {
        assert_eq!(OperationsAlertKind::parse(kind.as_str()), Some(kind));
    }
    for source in OperationsAlertSource::ALL {
        assert_eq!(OperationsAlertSource::parse(source.as_str()), Some(source));
        assert!(
            anchors.insert(source.runbook_anchor()),
            "source {source} repeats a runbook anchor"
        );
        assert!(source.runbook_anchor().starts_with("alert-runbook-"));
    }
    assert!(OperationsAlertKind::parse("unknown_kind").is_none());
    assert!(OperationsAlertSource::parse("unknown_source").is_none());
}

#[test]
fn filter_and_pagination_are_fail_closed() {
    assert_eq!(OperationsAlertFilter::parse("active"), Some(OperationsAlertFilter::Active));
    assert_eq!(OperationsAlertFilter::parse("resolved"), Some(OperationsAlertFilter::Resolved));
    assert_eq!(OperationsAlertFilter::parse("all"), Some(OperationsAlertFilter::All));
    assert_eq!(OperationsAlertFilter::parse(""), None);
    assert_eq!(OperationsAlertFilter::default(), OperationsAlertFilter::Active);

    let query = OperationsAlertConsoleQuery {
        filter: OperationsAlertFilter::Active,
        source: Some(OperationsAlertSource::Delivery),
        page: 2,
        page_size: 25,
    };
    assert_eq!(query.validate(), Ok(()));
    assert_eq!(query.offset(), Ok(25));

    let entry = OperationsAlertConsoleEntry {
        fingerprint: [7; 32],
        kind: OperationsAlertKind::DeliveryManualReconcile,
        scope: "delivery".to_owned(),
        source: OperationsAlertSource::Delivery,
        active: true,
        incident_generation: 1,
        count: 2,
        age_seconds: 90,
        first_seen_at: Timestamp::now() - Duration::minutes(5),
        last_seen_at: Timestamp::now(),
        resolved_at: None,
        last_notified_at: None,
        next_notify_at: Some(Timestamp::now() + Duration::minutes(30)),
        acknowledged_at: None,
        acknowledged_by: None,
        silenced_until: None,
    };
    assert_eq!(entry.validate(), Ok(()));
    assert_eq!(entry.runbook_anchor(), "alert-runbook-delivery");
    assert_eq!(parse_alert_id(&entry.alert_id()), Some(entry.fingerprint));

    let page = OperationsAlertConsolePage {
        entries: vec![entry.clone()],
        page: 1,
        page_size: 25,
        total: 1,
        active_total: 1,
        resolved_total: 0,
    };
    // 响应页必须与请求身份一致；错页不能静默展示。
    assert_eq!(page.validate(&query), Err(OperationsAlertError::StoredResultCorrupt));

    // 活动视图的 total 只计活动类别，历史告警存在时也必须通过（此前要求两类之和而必然 503）。
    let first_page = OperationsAlertConsoleQuery { page: 1, ..query };
    let with_history = OperationsAlertConsolePage { resolved_total: 4, ..page.clone() };
    assert_eq!(with_history.validate(&first_page), Ok(()));
    let summed = OperationsAlertConsolePage { total: 5, ..with_history.clone() };
    assert_eq!(summed.validate(&first_page), Err(OperationsAlertError::StoredResultCorrupt));
    let all_query =
        OperationsAlertConsoleQuery { filter: OperationsAlertFilter::All, ..first_page };
    assert_eq!(summed.validate(&all_query), Ok(()));
    let resolved_query =
        OperationsAlertConsoleQuery { filter: OperationsAlertFilter::Resolved, ..first_page };
    // 条目必须属于所选类别：活动条目不得出现在历史视图。
    let mislabeled = OperationsAlertConsolePage { total: 4, ..with_history };
    assert_eq!(
        mislabeled.validate(&resolved_query),
        Err(OperationsAlertError::StoredResultCorrupt)
    );
    let overflow = OperationsAlertConsolePage {
        entries: Vec::new(),
        total: 0,
        active_total: i64::MAX,
        resolved_total: 1,
        ..page
    };
    assert_eq!(overflow.validate(&all_query), Err(OperationsAlertError::StoredResultCorrupt));

    // 活动周期与恢复时间必须互斥；伪造的历史条目失败关闭。
    let mut inconsistent = entry;
    inconsistent.active = false;
    inconsistent.resolved_at = None;
    assert_eq!(inconsistent.validate(), Err(OperationsAlertError::StoredResultCorrupt));
}

#[test]
fn silence_hash_binds_action_duration_actor_and_reason() {
    let fingerprint = [3; 32];
    let base =
        OperationsAlertOperatorCommand::request_hash(&fingerprint, 1, Some(3_600), "admin", "note");
    assert_eq!(
        base,
        OperationsAlertOperatorCommand::request_hash(&fingerprint, 1, Some(3_600), "admin", "note")
    );
    for other in [
        OperationsAlertOperatorCommand::request_hash(&fingerprint, 1, Some(7_200), "admin", "note"),
        OperationsAlertOperatorCommand::request_hash(&fingerprint, 1, Some(3_600), "other", "note"),
        OperationsAlertOperatorCommand::request_hash(
            &fingerprint,
            1,
            Some(3_600),
            "admin",
            "other",
        ),
    ] {
        assert_ne!(base, other);
    }

    assert_matches!(
        OperationsAlertOperatorCommand::new(Uuid::new_v4(), [0; 32], 1, Some(3_600), "admin", ""),
        Err(OperationsAlertError::Invalid)
    );
    assert_matches!(
        OperationsAlertOperatorCommand::new(Uuid::nil(), fingerprint, 1, Some(3_600), "admin", ""),
        Err(OperationsAlertError::Invalid)
    );
}
