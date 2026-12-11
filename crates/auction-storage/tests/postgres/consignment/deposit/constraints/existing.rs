//! 000134 改造既有表时新增的命名约束违反行。

use super::support::{Case, cases, updates};

pub fn cases() -> Vec<Case> {
    cases![
        updates(
            "23514",
            "consignment_commands",
            "command_id='41000000-0000-5000-8000-000000000002'",
            &[
                ("c4_command_schema_version_ck", "schema_version=3"),
                ("c4_command_typed_target_ck", "target_bot_uid=NULL"),
            ]
        ),
        updates(
            "23514",
            "deliveries",
            "id='8a000000-0000-0000-0000-000000000001'",
            &[
                ("c4_delivery_consignment_payload_ck", "payload='{}'::jsonb"),
                ("c4_delivery_consignment_notice_payload_ck", "origin_kind='consignment_notice'"),
            ]
        ),
    ]
}

pub const EXCEPTIONS: &[(&str, &str)] = &[
    ("c4_listing_identity_uq", "元组含主键 id；PK 先拦截"),
    ("c4_event_command_listing_version_uq", "元组含 (listing_id,state_version) 主键；PK 先拦截"),
    ("c4_inbound_mail_identity_uq", "元组含主键 id；PK 先拦截"),
];
