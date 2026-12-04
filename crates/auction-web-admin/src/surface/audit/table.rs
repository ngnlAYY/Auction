//! Admin 审计历史页面表格与行展示。

use std::cmp::Ordering;

use auction_web_shared::{AsyncState, AsyncStateKind, Time, TruncatedText, t};
use dioxus::prelude::*;

use super::super::sort::{MobileSortControl, SortDirection, SortableTh, sort_rows};
use crate::api::{AdminAuditPage, AdminAuditRecord};

#[component]
pub(super) fn AuditTable(
    page: AdminAuditPage,
    /// 当前排序列（空串 = 服务端原始顺序，即发生时间倒序）与方向。
    sort: String,
    direction: SortDirection,
    on_sort_change: EventHandler<(String, SortDirection)>,
) -> Element {
    let empty = page.records.is_empty();
    let mut records = page.records;
    sort_audit_records(&mut records, &sort, direction);
    rsx! {
        MobileSortControl {
            columns: vec![
                ("at", t!("admin-audit-at")),
                ("actor", t!("admin-audit-actor")),
                ("action", t!("admin-audit-action")),
                ("entity", t!("admin-audit-entity")),
                ("source", t!("admin-audit-source")),
                ("result", t!("admin-audit-result")),
            ],
            sort: sort.clone(),
            direction,
            on_sort_change,
        }
        div { class: "admin-shell__table-wrap admin-audit-table-wrap",
            table { class: "admin-shell__table admin-audit-table",
                aria_label: t!("page-audit-title"),
                auction_web_shared::TableColumns { layout: "admin-audit", widths: vec![17, 12, 18, 15, 6, 6, 10, 16] }
                thead {
                    tr {
                        SortableTh {
                            column: "at",
                            label: t!("admin-audit-at"),
                            active: sort.clone(),
                            direction,
                            on_sort: on_sort_change,
                            class: "admin-audit-table__time",
                        }
                        SortableTh {
                            column: "actor",
                            label: t!("admin-audit-actor"),
                            active: sort.clone(),
                            direction,
                            on_sort: on_sort_change,
                        }
                        SortableTh {
                            column: "action",
                            label: t!("admin-audit-action"),
                            active: sort.clone(),
                            direction,
                            on_sort: on_sort_change,
                        }
                        SortableTh {
                            column: "entity",
                            label: t!("admin-audit-entity"),
                            active: sort.clone(),
                            direction,
                            on_sort: on_sort_change,
                        }
                        SortableTh {
                            column: "source",
                            label: t!("admin-audit-source"),
                            active: sort.clone(),
                            direction,
                            on_sort: on_sort_change,
                        }
                        SortableTh {
                            column: "result",
                            label: t!("admin-audit-result"),
                            active: sort,
                            direction,
                            on_sort: on_sort_change,
                        }
                        th { scope: "col", {t!("admin-audit-request-id")} }
                        th { class: "admin-audit-table__metadata", scope: "col", {t!("admin-audit-metadata")} }
                    }
                }
                tbody {
                    for record in records {
                        AuditRow { key: "{record.id}", record }
                    }
                }
            }
        }
        if empty {
            AsyncState {
                kind: AsyncStateKind::Empty,
                title: t!("admin-audit-empty"),
                detail: "",
            }
        }
    }
}

#[component]
fn AuditRow(record: AdminAuditRecord) -> Element {
    let actor_type = audit_actor_type_label(&record.actor_type);
    let source = audit_source_label(&record.source);
    let result = audit_result_label(&record.result);
    let result_class = match record.result.as_str() {
        "success" => "admin-audit-result admin-audit-result--success",
        "rejected" => "admin-audit-result admin-audit-result--rejected",
        "failure" => "admin-audit-result admin-audit-result--failure",
        _ => "admin-audit-result admin-audit-result--neutral",
    };
    let request_id = record.request_id.unwrap_or_else(|| t!("value-empty"));
    let metadata = metadata_text(&record.metadata);
    let actor_identity = format!("{}({actor_type})", record.actor_id);
    let entity_identity = format!("{}({})", record.entity_id, record.entity_type);
    rsx! {
        tr { class: "admin-audit__row",
            td {
                class: "admin-audit-table__time",
                "data-label": t!("admin-audit-at"),
                Time { value: record.occurred_at.clone() }
            }
            td {
                "data-label": t!("admin-audit-actor"),
                TruncatedText {
                    value: actor_identity,
                    class_name: "admin-audit-table__value admin-audit-identity",
                }
            }
            td {
                "data-label": t!("admin-audit-action"),
                TruncatedText {
                    value: record.action,
                    class_name: "admin-audit-table__value",
                }
            }
            td {
                "data-label": t!("admin-audit-entity"),
                TruncatedText {
                    value: entity_identity,
                    class_name: "admin-audit-table__value admin-audit-identity admin-audit-code",
                }
            }
            td {
                "data-label": t!("admin-audit-source"),
                span { class: "admin-audit-source", "{source}" }
            }
            td {
                "data-label": t!("admin-audit-result"),
                span { class: result_class, "{result}" }
            }
            td {
                "data-label": t!("admin-audit-request-id"),
                TruncatedText {
                    value: request_id,
                    class_name: "admin-audit-table__value admin-audit-code",
                }
            }
            td {
                class: "admin-audit-table__metadata admin-audit-metadata",
                "data-label": t!("admin-audit-metadata"),
                TruncatedText {
                    value: metadata,
                    size: "wide",
                    class_name: "admin-audit-table__value admin-audit-code",
                }
            }
        }
    }
}

fn metadata_text(value: &serde_json::Value) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| "{}".to_owned())
}

pub(super) fn audit_actor_type_label(value: &str) -> String {
    match value {
        "public_user" => t!("admin-audit-actor-public-user"),
        "admin" => t!("admin-audit-actor-admin"),
        "worker" => t!("admin-audit-actor-worker"),
        "system" => t!("admin-audit-actor-system"),
        _ => value.to_owned(),
    }
}

pub(super) fn audit_source_label(value: &str) -> String {
    match value {
        "public" => t!("admin-audit-source-public"),
        "admin" => t!("admin-audit-source-admin"),
        "cli" => t!("admin-audit-source-cli"),
        "worker" => t!("admin-audit-source-worker"),
        "system" => t!("admin-audit-source-system"),
        _ => value.to_owned(),
    }
}

pub(super) fn audit_result_label(value: &str) -> String {
    match value {
        "success" => t!("admin-audit-result-success"),
        "rejected" => t!("admin-audit-result-rejected"),
        "failure" => t!("admin-audit-result-failure"),
        _ => value.to_owned(),
    }
}

/// 对当前页审计记录排序；`column` 为空或不在允许集合时保持服务端原始顺序（发生时间倒序）。
fn sort_audit_records(records: &mut [AdminAuditRecord], column: &str, direction: SortDirection) {
    sort_rows(records, column, direction, |left, right, column| match column {
        "at" => left.occurred_at.cmp(&right.occurred_at),
        "actor" => left.actor_id.cmp(&right.actor_id),
        "action" => left.action.cmp(&right.action),
        "entity" => left.entity_id.cmp(&right.entity_id),
        "source" => left.source.cmp(&right.source),
        "result" => left.result.cmp(&right.result),
        _ => Ordering::Equal,
    });
}
