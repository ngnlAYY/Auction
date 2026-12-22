//! 邮件、原信、隔离与旧 owner 交接表的命名约束违反行。

use super::support::{Case, cases, updates};

pub fn cases() -> Vec<Case> {
    cases![
    updates("23514", "consignment_season_windows", "id='8d000000-0000-0000-0000-000000000001'", &[
("c4_season_id_nonzero", "id='00000000-0000-0000-0000-000000000000'"),
("c4_season_world_ck", "world_id='main'"),
("c4_season_text_ck", "season_id=''"),
("c4_season_time_ck", "start_utc=end_utc"),
("c4_season_digest_ck", "calendar_version=decode('11', 'hex')"),
("c4_season_preclose_ck", "preclose_days=0"),
]),
    Case {
        table: "consignment_season_windows",
        constraint: "c4_season_world_season_uq",
        state: "23505",
        sql: "INSERT INTO public.consignment_season_windows
                (id, season_id, world_id, timezone, start_utc, end_utc,
                 admission_cutoff_utc, calendar_version, preclose_days)
              SELECT '8d000000-0000-0000-0000-000000000099', season_id, world_id, timezone,
                     start_utc, end_utc, admission_cutoff_utc, calendar_version, preclose_days
              FROM public.consignment_season_windows WHERE id='8d000000-0000-0000-0000-000000000001';",
    },
    updates("23514", "mail_evidence_sessions", "id='81000000-0000-0000-0000-000000000001'", &[
("c4_session_id_nonzero", "id='00000000-0000-0000-0000-000000000000'"),
("c4_session_credential_nonzero", "credential_id='00000000-0000-0000-0000-000000000000'"),
("c4_session_bot_uid_ck", "bot_uid='0'"),
("c4_session_world_ck", "world_id='bogus'"),
("c4_session_text_ck", "player_name=''"),
("c4_session_versions_ck", "credential_version=0"),
("c4_session_observed_ck", "observed_at='infinity'"),
("c4_session_digest_ck", "binding_digest=decode('11', 'hex')"),
]),
    Case {
        table: "mail_evidence_sessions",
        constraint: "c4_session_binding_uq",
        state: "23505",
        sql: "ALTER TABLE public.mail_evidence_sessions DISABLE TRIGGER USER;
              INSERT INTO public.mail_evidence_sessions
                (id, bot_uid, world_id, player_name, credential_id, credential_version,
                 runtime_generation, observed_at, protocol_version, binding_digest)
              SELECT '81000000-0000-0000-0000-000000000099', bot_uid, world_id, player_name,
                     credential_id, credential_version, runtime_generation, observed_at,
                     protocol_version, binding_digest
              FROM public.mail_evidence_sessions WHERE id='81000000-0000-0000-0000-000000000001';",
    },
    updates("23514", "consignment_mail_readiness", "world_id='main'", &[
("c4_readiness_world_ck", "world_id='bogus'"),
]),
    updates("23503", "consignment_mail_readiness", "world_id='main'", &[
("c4_readiness_session_fk", "session_id='deadbeef-0000-4000-8000-000000000001'"),
]),
    updates("23514", "consignment_mail_readiness", "world_id='main'", &[
("c4_readiness_mode_ck", "allowlist_mode='bogus'"),
("c4_readiness_senders_ck", "allowed_senders=ARRAY[NULL]::text[]"),
("c4_readiness_validators_ck", "validator_versions=ARRAY[NULL]::text[]"),
("c4_readiness_epoch_ck", "service_epoch=0"),
("c4_readiness_version_ck", "version=0"),
("c4_readiness_digest_ck", "policy_digest=decode('11', 'hex')"),
("c4_readiness_time_ck", "valid_until=checked_at"),
]),
    updates("23514", "mail_originals", "bot_uid='12345' AND external_mid='555'", &[
("c4_original_bot_uid_ck", "bot_uid='0'"),
("c4_original_mid_ck", "external_mid='0'"),
("c4_original_text_ck", "received_minute_raw=''"),
("c4_original_time_ck", "first_seen_at='infinity'"),
("c4_original_season_shape_ck", "season_window_id='8d000000-0000-0000-0000-000000000001'"),
]),
    updates("23503", "mail_originals", "bot_uid='12345' AND external_mid='555'", &[
("c4_original_session_fk", "first_session_id='deadbeef-0000-4000-8000-000000000002'"),
]),
    Case {
        table: "mail_originals",
        constraint: "c4_original_season_fk",
        state: "23503",
        sql: "ALTER TABLE public.mail_evidence_sessions DISABLE TRIGGER USER;
              INSERT INTO public.mail_evidence_sessions
                (id, bot_uid, world_id, player_name, credential_id, credential_version,
                 runtime_generation, observed_at, protocol_version, binding_digest)
              SELECT '81000000-0000-0000-0000-000000000099', bot_uid, 'isekai', player_name,
                     credential_id, credential_version, runtime_generation, observed_at,
                     protocol_version, decode(repeat('e1', 32), 'hex')
              FROM public.mail_evidence_sessions WHERE id='81000000-0000-0000-0000-000000000001';
              INSERT INTO public.mail_originals
                (bot_uid, world_id, external_mid, first_session_id, received_minute_raw,
                 received_timezone, first_seen_at, season_window_id)
              VALUES ('12345', 'isekai', '557', '81000000-0000-0000-0000-000000000099',
                      '2026-01-01T03:00', 'UTC', '2026-01-01T03:00:00Z',
                      'deadbeef-0000-4000-8000-000000000003');",
    },
    updates("23514", "mail_evidence_envelopes", "id='83000000-0000-0000-0000-000000000001'", &[
("c4_envelope_id_nonzero", "id='00000000-0000-0000-0000-000000000000'"),
("c4_envelope_text_ck", "purpose=''"),
("c4_envelope_times_ck", "updated_at='2025-12-31T00:00:00Z'"),
("c4_envelope_shape_ck", "nonce=decode('11', 'hex')"),
]),
    updates("23514", "mail_envelope_observations", "id='84000000-0000-0000-0000-000000000001'", &[
("c4_observation_id_nonzero", "id='00000000-0000-0000-0000-000000000000'"),
("c4_observation_bot_uid_ck", "bot_uid='0'"),
("c4_observation_mid_ck", "external_mid='0'"),
]),
    updates("23503", "mail_envelope_observations", "id='84000000-0000-0000-0000-000000000001'", &[
("c4_observation_session_fk", "session_id='deadbeef-0000-4000-8000-000000000004'"),
]),
    Case {
        table: "mail_envelope_observations",
        constraint: "c4_observation_season_fk",
        state: "23503",
        sql: "ALTER TABLE public.mail_evidence_sessions DISABLE TRIGGER USER;
              INSERT INTO public.mail_evidence_sessions
                (id, bot_uid, world_id, player_name, credential_id, credential_version,
                 runtime_generation, observed_at, protocol_version, binding_digest)
              SELECT '81000000-0000-0000-0000-000000000098', bot_uid, 'isekai', player_name,
                     credential_id, credential_version, runtime_generation, observed_at,
                     protocol_version, decode(repeat('e2', 32), 'hex')
              FROM public.mail_evidence_sessions WHERE id='81000000-0000-0000-0000-000000000001';
              INSERT INTO public.mail_envelope_observations
                (id, bot_uid, world_id, external_mid, remote_observation_id, session_id,
                 mailbox_key, quarantine_id, quarantine_version, observed_at, parser_version,
                 evidence_ref, subject_digest, body_digest, manifest_digest, sender, recipient,
                 returnable, takeable, credits, cod, raw_count, manifest, derived_facts,
                 season_window_id)
              SELECT '84000000-0000-0000-0000-000000000099', '12345', 'isekai', '558',
                     'obs-isekai', '81000000-0000-0000-0000-000000000098', mailbox_key,
                     NULL, NULL, observed_at, parser_version, evidence_ref, subject_digest,
                     body_digest, manifest_digest, sender, recipient, returnable, takeable,
                     credits, cod, raw_count, manifest, derived_facts,
                     'deadbeef-0000-4000-8000-000000000005'
              FROM public.mail_envelope_observations WHERE id='84000000-0000-0000-0000-000000000001';",
    },
    updates("23514", "mail_envelope_observations", "id='84000000-0000-0000-0000-000000000001'", &[
("c4_observation_text_ck", "remote_observation_id=''"),
("c4_observation_time_ck", "observed_at='infinity'"),
("c4_observation_digest_ck", "subject_digest=decode('11', 'hex')"),
("c4_observation_quarantine_ck", "quarantine_version=0"),
("c4_observation_amount_ck", "raw_count=0"),
("c4_observation_body_codes_ck", "body_code_digests=decode('11', 'hex')"),
("c4_observation_manifest_ck", "manifest='[{\"ordinal\":0,\"kind\":\"equipment\"}]'::jsonb"),
("c4_observation_derived_ck", "derived_facts='{}'::jsonb"),
("c4_observation_season_shape_ck", "season_window_id='8d000000-0000-0000-0000-000000000001'"),
]),
    Case {
        table: "mail_envelope_observations",
        constraint: "c4_observation_remote_uq",
        state: "23505",
        sql: "INSERT INTO public.mail_envelope_observations
                (id, bot_uid, world_id, external_mid, remote_observation_id, session_id,
                 mailbox_key, quarantine_id, quarantine_version, observed_at, parser_version,
                 evidence_ref, subject_digest, body_digest, manifest_digest, sender, recipient,
                 returnable, takeable, credits, cod, raw_count, manifest, derived_facts,
                 season_window_id)
              SELECT '84000000-0000-0000-0000-000000000098', bot_uid, world_id, external_mid,
                     remote_observation_id, session_id, mailbox_key, quarantine_id,
                     quarantine_version, observed_at, parser_version, evidence_ref,
                     subject_digest, body_digest, manifest_digest, sender, recipient,
                     returnable, takeable, credits, cod, raw_count, manifest, derived_facts,
                     season_window_id
              FROM public.mail_envelope_observations WHERE id='84000000-0000-0000-0000-000000000001';",
    },
    Case {
        table: "mail_envelope_observations",
        constraint: "c4_observation_quarantine_id_fk",
        state: "23503",
        sql: "INSERT INTO public.mail_envelope_observations
              SELECT (jsonb_populate_record(NULL::public.mail_envelope_observations,
                      to_jsonb(src) || '{\"id\":\"8f000000-0000-0000-0000-000000000099\",\"remote_observation_id\":\"obs-q-3\"}'::jsonb)).*
              FROM public.mail_envelope_observations src
              WHERE id='8f000000-0000-0000-0000-000000000002';
              UPDATE public.mail_envelope_observations
              SET quarantine_id='deadbeef-0000-4000-8000-000000000006'
              WHERE id='8f000000-0000-0000-0000-000000000099';",
    },
    Case {
        table: "mail_original_links",
        constraint: "c4_link_mailbox_uq",
        state: "23505",
        sql: "INSERT INTO public.inbound_mail
              SELECT (jsonb_populate_record(NULL::public.inbound_mail,
                      to_jsonb(src) || '{\"id\":\"8e000000-0000-0000-0000-000000000099\",\"mailbox_key\":\"other-mailbox\"}'::jsonb)).*
              FROM public.inbound_mail src WHERE id='8e000000-0000-0000-0000-000000000001';
              INSERT INTO public.mail_original_links
                (inbound_id, mailbox_key, external_mid, bot_uid, world_id, auth_observation_id)
              VALUES ('8e000000-0000-0000-0000-000000000099', 'fake-mailbox', '555',
                      '12345', 'main', '84000000-0000-0000-0000-000000000001');",
    },
    Case {
        table: "mail_original_links",
        constraint: "c4_link_key_fk",
        state: "23503",
        sql: "INSERT INTO public.mail_evidence_sessions
                (id, bot_uid, world_id, player_name, credential_id, credential_version,
                 runtime_generation, observed_at, protocol_version, binding_digest)
              SELECT '81000000-0000-0000-0000-000000000097', '999', world_id, player_name,
                     credential_id, credential_version, runtime_generation, observed_at,
                     protocol_version, decode(repeat('e3', 32), 'hex')
              FROM public.mail_evidence_sessions WHERE id='81000000-0000-0000-0000-000000000001';
              INSERT INTO public.mail_envelope_observations
                (id, bot_uid, world_id, external_mid, remote_observation_id, session_id,
                 mailbox_key, quarantine_id, quarantine_version, observed_at, parser_version,
                 evidence_ref, subject_digest, body_digest, manifest_digest, sender, recipient,
                 returnable, takeable, credits, cod, raw_count, manifest, derived_facts,
                 season_window_id)
              SELECT '84000000-0000-0000-0000-000000000097', '999', world_id, '555',
                     'obs-999', '81000000-0000-0000-0000-000000000097', mailbox_key,
                     NULL, NULL, observed_at, parser_version, evidence_ref, subject_digest,
                     body_digest, manifest_digest, sender, recipient, returnable, takeable,
                     credits, cod, raw_count, manifest, derived_facts, NULL
              FROM public.mail_envelope_observations WHERE id='84000000-0000-0000-0000-000000000001';
              UPDATE public.mail_original_links
              SET bot_uid='999', auth_observation_id='84000000-0000-0000-0000-000000000097'
              WHERE inbound_id='8e000000-0000-0000-0000-000000000001';",
    },
    updates("23503", "mail_original_links", "inbound_id='8e000000-0000-0000-0000-000000000001'", &[
("c4_link_observation_fk", "auth_observation_id='deadbeef-0000-4000-8000-000000000007'"),
]),
    Case {
        table: "mail_original_links",
        constraint: "c4_link_inbound_identity_fk",
        state: "23503",
        sql: "INSERT INTO public.inbound_mail
              SELECT (jsonb_populate_record(NULL::public.inbound_mail,
                      to_jsonb(src) || '{\"id\":\"8e000000-0000-0000-0000-000000000098\",\"mailbox_key\":\"third-mailbox\",\"external_mail_id\":\"999\"}'::jsonb)).*
              FROM public.inbound_mail src WHERE id='8e000000-0000-0000-0000-000000000001';
              UPDATE public.mail_original_links
              SET inbound_id='8e000000-0000-0000-0000-000000000098'
              WHERE inbound_id='8e000000-0000-0000-0000-000000000001';",
    },
    updates("23514", "mail_original_links", "inbound_id='8e000000-0000-0000-0000-000000000001'", &[
("c4_link_text_ck", "mailbox_key=''"),
]),
    updates("23514", "mail_observation_conflicts", "observation_id='84000000-0000-0000-0000-000000000001'", &[
("c4_conflict_digest_ck", "conflicting_digest=decode('11', 'hex')"),
("c4_conflict_evidence_ck", "evidence_ref=''"),
("c4_conflict_time_ck", "observed_at='infinity'"),
]),
    updates("23514", "mail_initial_decisions", "id='86000000-0000-0000-0000-000000000001'", &[
("c4_initial_decision_kind_ck", "kind='bogus'"),
("c4_initial_decision_quarantine_ck", "quarantine_id='91000000-0000-0000-0000-000000000001'"),
("c4_initial_decision_id_ck", "id='00000000-0000-0000-0000-000000000000'"),
("c4_initial_decision_time_ck", "decided_at='infinity'"),
]),
    updates("23503", "mail_initial_decisions", "id='86000000-0000-0000-0000-000000000001'", &[
("c4_initial_decision_observation_fk", "observation_id='deadbeef-0000-4000-8000-000000000008'"),
("c4_initial_quarantine_fk", "quarantine_id='deadbeef-0000-4000-8000-000000000009' WHERE bot_uid='12346'"),
]),
    updates("23505", "mail_initial_decisions", "id='86000000-0000-0000-0000-000000000001'", &[
("c4_initial_decision_id_uq", "id='90000000-0000-0000-0000-000000000001'"),
]),
    updates("23514", "mail_quarantines", "id='91000000-0000-0000-0000-000000000001'", &[
("c4_quarantine_id_ck", "id='00000000-0000-0000-0000-000000000000'"),
("c4_quarantine_state_ck", "state='bogus'"),
("c4_quarantine_responsibility_ck", "responsibility_code='bogus'"),
("c4_quarantine_version_ck", "version=0"),
("c4_quarantine_text_ck", "reread_locator=''"),
("c4_quarantine_time_ck", "updated_at='2025-12-31T00:00:00Z'"),
]),
    updates("23503", "mail_quarantines", "id='91000000-0000-0000-0000-000000000001'", &[
("c4_quarantine_initial_fk", "initial_decision_id='deadbeef-0000-4000-8000-00000000000a'"),
]),
    updates("23514", "mail_quarantine_rechecks", "id='93000000-0000-0000-0000-000000000001'", &[
("c4_recheck_id_ck", "id='00000000-0000-0000-0000-000000000000'"),
("c4_recheck_version_ck", "requested_version=0"),
("c4_recheck_time_ck", "available_at='infinity'"),
("c4_recheck_shape_ck", "state='leased'"),
("c4_recheck_counts_ck", "fence=-1"),
]),
    Case {
        table: "mail_quarantine_rechecks",
        constraint: "c4_recheck_command_uq",
        state: "23505",
        sql: "INSERT INTO public.mail_quarantine_rechecks
                (id, quarantine_id, requested_version, command_id, state, available_at,
                 lease_token, lease_until, fence, attempt_count, completed_at)
              SELECT '93000000-0000-0000-0000-000000000099', quarantine_id, 2, command_id,
                     'done', available_at, NULL, NULL, fence, attempt_count, '2026-01-01T03:00:00Z'
              FROM public.mail_quarantine_rechecks WHERE id='93000000-0000-0000-0000-000000000001';",
    },
    updates("23514", "mail_final_dispositions", "id='87000000-0000-0000-0000-000000000001'", &[
("c4_final_kind_ck", "kind='bogus'"),
("c4_final_id_ck", "id='00000000-0000-0000-0000-000000000000'"),
("c4_final_time_ck", "decided_at='infinity'"),
]),
    updates("23503", "mail_final_dispositions", "id='87000000-0000-0000-0000-000000000001'", &[
("c4_final_observation_fk", "source_observation_id='deadbeef-0000-4000-8000-00000000000b'"),
]),
    updates("23505", "mail_final_dispositions", "id='87000000-0000-0000-0000-000000000001'", &[
("c4_final_id_uq", "id='9e000000-0000-4000-8000-000000000001'"),
]),
    ]
}

pub const EXCEPTIONS: &[(&str, &str)] = &[
    ("c4_season_id_world_uq", "主键 id 已唯一，无法在无主键冲突时重复 (id, world_id)"),
    ("c4_season_id_season_uq", "主键 id 已唯一，无法在无主键冲突时重复 (id, season_id)"),
    (
        "c4_original_world_ck",
        "world_id 非 main/isekai 时 c4_original_season_shape_ck 同时为假并先失败",
    ),
    (
        "c4_observation_world_ck",
        "world_id 非 main/isekai 时 c4_observation_season_shape_ck 同时为假并先失败",
    ),
    ("c4_session_identity_uq", "主键 id 已唯一，复合唯一键只服务 FK"),
    ("c4_session_world_uq", "主键 id 已唯一，复合唯一键只服务 FK"),
    ("c4_observation_id_uq", "主键 id 已唯一，复合唯一键只服务 FK"),
    ("c4_observation_quarantine_id_uq", "元组包含主键 id，重复必先触发主键"),
    ("c4_initial_decision_key_id_uq", "元组包含 id；id 唯一约束先拦截"),
    ("c4_initial_decision_key_id_kind_uq", "元组包含 id；id 唯一约束先拦截"),
    (
        "c4_quarantine_decision_uq",
        "不可达：c4_initial_decision_id_uq 使首决定 id 全局唯一，重复 initial_decision_id 必属同一 K（c4_quarantine_initial_fk），同时违反 c4_quarantine_key_uq；实测后者先被报告",
    ),
    ("c4_quarantine_key_id_uq", "元组含 K；c4_quarantine_key_uq 已限制每 K 一行"),
    ("c4_quarantine_id_version_uq", "元组含主键 id；PK 先拦截"),
    ("c4_recheck_state_ck", "state 非闭集时 c4_recheck_shape_ck 的 CASE 也返回 NULL 而先失败"),
    ("c4_final_key_id_uq", "元组包含 id；id 唯一约束先拦截"),
    ("c4_final_key_id_kind_uq", "元组包含 id；id 唯一约束先拦截"),
    ("c4_handoff_key_id_uq", "元组包含主键 id；PK 先拦截"),
    (
        "c4_release_decision_uq",
        "不可达：同一 decision_id 只属于一个 K（终局主键 + c4_release_decision_fk），重复 decision 必同时重复 K；实测 c4_release_key_uq 先被报告",
    ),
    (
        "c4_release_case_evidence_fk",
        "settlement_return_cases.return_mail_id 的 FK 保证案件必先有证据，branch 又要求 case_evidence_id 等于 case_return_mail_id，因此无法单独违反",
    ),
];
