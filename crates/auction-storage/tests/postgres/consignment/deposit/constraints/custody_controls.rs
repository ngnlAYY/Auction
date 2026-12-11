//! 代管控制事实的命名约束违反行。

use super::support::{Case, cases, unique, updates};

pub fn cases() -> Vec<Case> {
    cases![
        updates(
            "23514",
            "consignment_custody_controls",
            "id='a0000000-0000-4000-8000-000000000001'",
            &[
                ("c4_control_id_ck", "id='00000000-0000-0000-0000-000000000000'"),
                ("c4_control_kind_ck", "kind='bogus'"),
                ("c4_control_actor_ck", "actor_ref=''"),
                ("c4_control_version_ck", "version=0"),
                ("c4_control_time_ck", "occurred_at='infinity'"),
            ]
        ),
        updates(
            "23505",
            "consignment_custody_controls",
            "id='a2000000-0000-4000-8000-000000000001'",
            &[("c4_control_version_uq", "version=2"),]
        ),
        unique(
            "consignment_custody_controls",
            "c4_control_predecessor_uq",
            "INSERT INTO public.consignment_custody_controls
            (id, position_id, kind, predecessor_id, command_id, actor_ref, version, occurred_at)
         SELECT 'a2000000-0000-4000-8000-000000000099', position_id, kind, predecessor_id,
                command_id, actor_ref, 4, occurred_at
         FROM public.consignment_custody_controls WHERE id='a2000000-0000-4000-8000-000000000001';",
        ),
    ]
}
