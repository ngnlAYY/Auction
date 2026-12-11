-- 寄售第 6 期：购买、资金、退件接管与拒收。
-- owner: auction-storage（购买状态机、资金收款与费用、派发轮次、退件接管与消费、拒收与处罚、维护授权）
-- 不变量 1、2、3、4、5、6、8、10：命令账本与回执形状闭集；购买事实（合同、义务图、挂单与 position 迁移）同事务绑定；
-- 买家确领原件才释放实物占用（新证明表只追加）；金额守恒 G = A + U、0 <= A <= G，每段 opening 份额只消费一次；
-- 现金退件未核清前该 UID 不得建立 opening；同一退件、同一起写、同一轮只发生一次；获证判阈值的处罚与新购阻断同事务。
-- 等级：breaking。放宽挂单、position、代管事件与交接边的守卫，改写资金分配唯一键并新增来源种类，
-- 旧程序读不懂新态与新键，须在停机门禁下与同版程序一起切换。
--
-- 守卫函数 c4_guard_position、c4_guard_claim_fact、consignment_guard_listing、consignment_check_listing_event、
-- c4_valid_v2_receipt 的终态文本位于各自首次定义处（见 000132 / 000134，0.1.9 发布前已就地收敛，中间版本不再保留）。consignment_check_listing_event 的 v2 回执 closed 分支
-- 为新增 prove_handoff 而把括号移到外层；withdraw / admin_delist 仍与 000134 一样核对 result_body 的
-- listing_id、listing_version、state 与 disposition = 'closed'，语义等价。
-- 开工前核实：
--   1. 资金 allocations 的 ON CONFLICT (uid,purpose,lot_id) 目标随唯一键改为四列，存储层 ledger.rs 同步。
--   2. 单实物同一挂单只有一份合同（c5_contract_generation_uq），购买“消耗销售代”由合同行表达，不新增代表列。
--   3. v2 回执的目标种类沿 request_target = target_id::text；周期与实收业务键使用确定性 UUIDv5。
-- 6B3 返工登记（未发布迁移原地修改）：record_only 寄售载体本金首封的 record_carrier 来源可验。
-- 000120 的 settlement_record_carrier_source_valid_000120 只认拍卖 lot 与载体义务，寄售义务没有 lot，判定恒为假；
-- 本文件新增 settlement_record_carrier_consignment_valid_000136，并只在 enforce_settlement_funding_issue_limit_000120
-- 的 record_carrier 分支追加 OR 它；拍卖分支（对 000120 函数的调用）与其余分支逐字不变。
-- 6B2 返工登记（未发布迁移原地修改）：c6_guard_opening_slice() 改为 SECURITY DEFINER 并固定 search_path，
-- 因运行账号登记 opening 份额时，守卫要读写运行账号无权直接改写的行；与 000131 的同类守卫先例一致。

LOCK TABLE
    public.settlement_obligations,
    public.settlement_funding_allocations,
    public.settlement_funding_entries,
    public.settlement_funding_sources,
    public.settlement_funding_receipts,
    public.consignment_contracts,
    public.consignment_sales,
    public.consignment_commands,
    public.consignment_listings,
    public.consignment_events,
    public.consignment_custody_positions,
    public.consignment_custody_events,
    public.consignment_equipment_handoffs,
    public.delivery_sent_bindings,
    public.mail_disposition_proofs,
    public.mail_final_dispositions,
    public.mail_initial_decisions,
    public.mail_quarantine_releases
IN SHARE ROW EXCLUSIVE MODE;

-- ① 既有表上的支撑唯一约束：只为新表的复合外键服务，不改变旧列、旧约束或旧写入语义。
ALTER TABLE public.settlement_obligations
    ADD CONSTRAINT c6_obligation_contract_identity_uq UNIQUE (id, contract_id);
ALTER TABLE public.consignment_contracts
    ADD CONSTRAINT c6_contract_position_generation_uq UNIQUE (contract_id, position_id, generation);
ALTER TABLE public.delivery_sent_bindings
    ADD CONSTRAINT c6_sent_binding_identity_uq
        UNIQUE (world_id, external_mail_id, delivery_id, fencing_version);
ALTER TABLE public.settlement_funding_receipts
    ADD CONSTRAINT c6_receipt_identity_uq
        UNIQUE (source_id, uid, payment_obligation_id, delivery_id);
ALTER TABLE public.mail_disposition_proofs
    ADD CONSTRAINT c6_proof_take_identity_uq UNIQUE (id, work_id, delivery_id, fence);

-- ② 买家确领原件的证明：只追加，对 (合同, 义务) 唯一；占用释放与 handed_over 迁移只认本表。
CREATE TABLE public.consignment_handoff_proofs (
    id uuid NOT NULL CONSTRAINT c6_handoff_proof_pk PRIMARY KEY,
    position_id uuid NOT NULL,
    generation bigint NOT NULL,
    contract_id uuid NOT NULL,
    obligation_id uuid NOT NULL,
    delivery_id uuid NOT NULL,
    fence bigint NOT NULL,
    validator_version text NOT NULL,
    proof_digest bytea NOT NULL,
    observed_at timestamptz NOT NULL,
    recorded_at timestamptz NOT NULL DEFAULT transaction_timestamp(),
    CONSTRAINT c6_handoff_proof_obligation_uq UNIQUE (contract_id, obligation_id),
    CONSTRAINT c6_handoff_proof_contract_fk FOREIGN KEY (contract_id, position_id, generation)
        REFERENCES public.consignment_contracts (contract_id, position_id, generation)
        ON DELETE RESTRICT,
    CONSTRAINT c6_handoff_proof_obligation_fk FOREIGN KEY (obligation_id, contract_id)
        REFERENCES public.settlement_obligations (id, contract_id) ON DELETE RESTRICT,
    CONSTRAINT c6_handoff_proof_attempt_fk FOREIGN KEY (delivery_id, fence)
        REFERENCES public.delivery_send_attempts (delivery_id, fencing_version)
        ON DELETE RESTRICT,
    CONSTRAINT c6_handoff_proof_id_ck CHECK (public.c4_valid_uuid(id)),
    CONSTRAINT c6_handoff_proof_fence_ck CHECK (fence BETWEEN 1 AND 9007199254740991),
    CONSTRAINT c6_handoff_proof_validator_ck CHECK (public.consignment_valid_text(validator_version, 64)),
    CONSTRAINT c6_handoff_proof_digest_ck CHECK (public.c4_valid_digest(proof_digest)),
    CONSTRAINT c6_handoff_proof_time_ck CHECK (isfinite(observed_at))
);
CREATE INDEX c6_handoff_proof_position_idx
    ON public.consignment_handoff_proofs (position_id, generation);

CREATE FUNCTION public.c6_guard_handoff_proof() RETURNS trigger
LANGUAGE plpgsql SET search_path = pg_catalog
AS $function$
BEGIN
    -- 原件确领只对 main 的 WinnerEquipmentCod 与 isekai 的 WinnerEquipmentHandoff 成立。
    IF NOT EXISTS (
        SELECT 1 FROM public.settlement_obligations AS obligation
        WHERE obligation.id = NEW.obligation_id
          AND obligation.contract_id = NEW.contract_id
          AND obligation.obligation_kind IN ('winner_equipment_cod', 'winner_equipment_handoff')
    ) THEN
        RAISE EXCEPTION '确领证明只能绑定原件义务'
            USING ERRCODE = '23514', CONSTRAINT = 'c6_handoff_proof_obligation_kind';
    END IF;
    RETURN NEW;
END
$function$;
CREATE TRIGGER c6_handoff_proof_binding
BEFORE INSERT ON public.consignment_handoff_proofs
FOR EACH ROW EXECUTE FUNCTION public.c6_guard_handoff_proof();
CREATE TRIGGER c6_handoff_proofs_append_only
BEFORE UPDATE OR DELETE ON public.consignment_handoff_proofs
FOR EACH ROW EXECUTE FUNCTION public.consignment_reject_fact_mutation();
CREATE TRIGGER c6_handoff_proofs_no_truncate
BEFORE TRUNCATE ON public.consignment_handoff_proofs
FOR EACH STATEMENT EXECUTE FUNCTION public.consignment_reject_fact_mutation();

-- 交接边放宽 consignment_delivered（consignment_withdrawn / consignment_recovered 留第 7 期）。
ALTER TABLE public.consignment_equipment_handoffs
    DROP CONSTRAINT c4_handoff_edge_phase4_ck,
    ADD CONSTRAINT c6_handoff_edge_kinds_ck CHECK (kind IN (
        'custody_acquired', 'auction_winner_collected', 'auction_unsold_returned',
        'auction_withdrawn_returned', 'consignment_delivered'
    )),
    ADD CONSTRAINT c6_handoff_edge_position_kind_ck CHECK (
        kind <> 'consignment_delivered' OR position_id IS NOT NULL
    );

-- 代管事件：新增已承诺 / 在途 / 已交付三种事件，handed_over 事件绑定确领证明（不是邮件证明）；
-- 季末终态额外允许 awaiting_take（未起写的取得工作在季末关闭）。lost 仍由第 7 期放开。
ALTER TABLE public.consignment_custody_events
    ADD COLUMN handoff_proof_id uuid CONSTRAINT c6_custody_event_handoff_proof_fk
        REFERENCES public.consignment_handoff_proofs(id) ON DELETE RESTRICT
        DEFERRABLE INITIALLY DEFERRED;
ALTER TABLE public.consignment_custody_events
    DROP CONSTRAINT c5_custody_event_kinds_ck,
    DROP CONSTRAINT c5_custody_event_season_ended_ck,
    DROP CONSTRAINT c4_custody_event_state_ck,
    ADD CONSTRAINT c6_custody_event_kinds_ck CHECK (
        event_kind IN ('accepted', 'in_custody', 'reconcile', 'committed', 'in_transit',
                       'handed_over', 'season_ended')
    ),
    ADD CONSTRAINT c4_custody_event_state_ck CHECK ((
        CASE event_kind
            WHEN 'accepted' THEN from_state IS NULL AND to_state = 'awaiting_take'
            WHEN 'in_custody' THEN from_state IN ('awaiting_take', 'reconcile')
                AND to_state = 'in_custody'
            WHEN 'reconcile' THEN from_state IN ('in_custody', 'committed', 'in_transit')
                AND to_state = 'reconcile'
            WHEN 'committed' THEN from_state IN ('in_custody', 'in_transit', 'reconcile')
                AND to_state = 'committed'
            WHEN 'in_transit' THEN from_state IN ('committed', 'reconcile')
                AND to_state = 'in_transit'
            WHEN 'handed_over' THEN from_state IN ('in_transit', 'committed')
                AND to_state = 'handed_over'
            WHEN 'season_ended' THEN from_state IS NOT NULL AND to_state = 'season_ended'
            WHEN 'lost' THEN from_state IS NOT NULL AND to_state = 'lost'
        END
    ) IS TRUE),
    ADD CONSTRAINT c6_custody_event_season_ended_ck CHECK (
        event_kind <> 'season_ended'
        OR (from_state IN ('awaiting_take', 'in_custody', 'reconcile') AND proof_id IS NULL)
    ),
    ADD CONSTRAINT c6_custody_event_handoff_ck CHECK (
        (event_kind = 'handed_over') = (handoff_proof_id IS NOT NULL)
        AND (event_kind <> 'handed_over' OR proof_id IS NULL)
    );

-- ③ 派发轮次、尝试与证据。尝试复用 delivery_send_attempts / delivery_sent_bindings（冻结 Send 身份与跨来源
-- 唯一 Sent MID 绑定），本节只加寄售的轮、冻结身份与追加证据。
CREATE TABLE public.consignment_dispatch_rounds (
    contract_id uuid NOT NULL,
    obligation_id uuid NOT NULL,
    round integer NOT NULL,
    round_id uuid NOT NULL,
    delivery_id uuid NOT NULL CONSTRAINT c6_round_delivery_fk
        REFERENCES public.deliveries(id) ON DELETE RESTRICT,
    rights_holder_identity text NOT NULL,
    bot_uid text NOT NULL,
    world_id text NOT NULL,
    subject text NOT NULL,
    template text NOT NULL,
    body_digest bytea NOT NULL,
    round_ref text NOT NULL,
    d0 timestamptz NOT NULL,
    credits bigint NOT NULL,
    cod bigint NOT NULL,
    prior_round integer,
    authorized_by_intake uuid,
    authorized_by_consumption uuid,
    created_at timestamptz NOT NULL DEFAULT transaction_timestamp(),
    CONSTRAINT c6_round_pk PRIMARY KEY (contract_id, obligation_id, round),
    CONSTRAINT c6_round_id_uq UNIQUE (round_id),
    CONSTRAINT c6_round_delivery_uq UNIQUE (delivery_id),
    CONSTRAINT c6_round_identity_uq UNIQUE (contract_id, obligation_id, round, delivery_id),
    CONSTRAINT c6_round_obligation_fk FOREIGN KEY (obligation_id, contract_id)
        REFERENCES public.settlement_obligations (id, contract_id) ON DELETE RESTRICT,
    CONSTRAINT c6_round_id_ck CHECK (public.c4_valid_uuid(round_id)),
    CONSTRAINT c6_round_number_ck CHECK (round BETWEEN 1 AND 100),
    -- 首轮没有授权来源；新轮必须引用封闭上轮的退件接管与消费（同一合同、义务，轮号相邻）。
    CONSTRAINT c6_round_authorization_ck CHECK (
        (round = 1 AND prior_round IS NULL AND authorized_by_intake IS NULL
            AND authorized_by_consumption IS NULL)
        OR (round > 1 AND prior_round = round - 1 AND authorized_by_intake IS NOT NULL
            AND authorized_by_consumption IS NOT NULL)
    ),
    CONSTRAINT c6_round_identity_text_ck CHECK (
        public.consignment_valid_text(rights_holder_identity, 128)
        AND public.consignment_valid_text(subject, 512)
        AND public.consignment_valid_text(template, 64)
        AND public.consignment_valid_text(round_ref, 64)
        AND round_ref = round_id::text
    ),
    CONSTRAINT c6_round_world_ck CHECK (world_id IN ('main', 'isekai')),
    CONSTRAINT c6_round_bot_uid_ck CHECK (bot_uid COLLATE "C" ~ '^[1-9][0-9]{0,31}$'),
    CONSTRAINT c6_round_digest_ck CHECK (public.c4_valid_digest(body_digest)),
    CONSTRAINT c6_round_amount_ck CHECK (credits >= 0 AND cod >= 0),
    CONSTRAINT c6_round_time_ck CHECK (isfinite(d0) AND isfinite(created_at))
);

CREATE TABLE public.consignment_dispatch_attempts (
    delivery_id uuid NOT NULL,
    fence bigint NOT NULL,
    attempt_id uuid NOT NULL,
    contract_id uuid NOT NULL,
    obligation_id uuid NOT NULL,
    round integer NOT NULL,
    leg text NOT NULL,
    started_at timestamptz NOT NULL,
    CONSTRAINT c6_attempt_pk PRIMARY KEY (delivery_id, fence),
    CONSTRAINT c6_attempt_id_uq UNIQUE (attempt_id),
    CONSTRAINT c6_attempt_identity_uq UNIQUE (attempt_id, delivery_id, fence),
    CONSTRAINT c6_attempt_round_fk FOREIGN KEY (contract_id, obligation_id, round, delivery_id)
        REFERENCES public.consignment_dispatch_rounds (contract_id, obligation_id, round, delivery_id)
        ON DELETE RESTRICT,
    CONSTRAINT c6_attempt_send_fk FOREIGN KEY (delivery_id, fence)
        REFERENCES public.delivery_send_attempts (delivery_id, fencing_version)
        ON DELETE RESTRICT,
    CONSTRAINT c6_attempt_id_ck CHECK (public.c4_valid_uuid(attempt_id)),
    CONSTRAINT c6_attempt_fence_ck CHECK (fence BETWEEN 1 AND 9007199254740991),
    CONSTRAINT c6_attempt_leg_ck CHECK (leg IN (
        'original', 'carrier', 'cash_payout', 'cash_refund')),
    CONSTRAINT c6_attempt_time_ck CHECK (isfinite(started_at))
);

CREATE TABLE public.consignment_dispatch_evidence (
    id uuid NOT NULL CONSTRAINT c6_evidence_pk PRIMARY KEY,
    attempt_id uuid NOT NULL CONSTRAINT c6_evidence_attempt_fk
        REFERENCES public.consignment_dispatch_attempts (attempt_id) ON DELETE RESTRICT,
    category text NOT NULL,
    remote_observation_id text NOT NULL,
    validator_version text NOT NULL,
    digest bytea NOT NULL,
    observed_at timestamptz NOT NULL,
    CONSTRAINT c6_evidence_observation_uq UNIQUE (attempt_id, category, remote_observation_id),
    CONSTRAINT c6_evidence_id_ck CHECK (public.c4_valid_uuid(id)),
    CONSTRAINT c6_evidence_category_ck CHECK (category IN (
        'sent_binding', 'original_claim', 'carrier_payment', 'cash_claim', 'rts')),
    CONSTRAINT c6_evidence_observation_ck CHECK (
        public.consignment_safe_observation_text(remote_observation_id, 128)),
    CONSTRAINT c6_evidence_validator_ck CHECK (public.consignment_valid_text(validator_version, 64)),
    CONSTRAINT c6_evidence_digest_ck CHECK (public.c4_valid_digest(digest)),
    CONSTRAINT c6_evidence_time_ck CHECK (isfinite(observed_at))
);

-- ④ 退件接管：按 RTS 的原信键 K 恰一个 intake，同一合同、义务、原轮、同一应退腿只接一件。
CREATE TABLE public.consignment_return_intakes (
    id uuid NOT NULL CONSTRAINT c6_intake_pk PRIMARY KEY,
    bot_uid text NOT NULL,
    world_id text NOT NULL,
    external_mid text NOT NULL,
    decision_id uuid NOT NULL,
    decision_kind text NOT NULL DEFAULT 'acquire_return',
    contract_id uuid NOT NULL,
    obligation_id uuid NOT NULL,
    original_round integer NOT NULL,
    original_delivery_id uuid NOT NULL,
    original_fence bigint NOT NULL,
    sent_mid text NOT NULL,
    leg text NOT NULL,
    rts_observation_id uuid NOT NULL CONSTRAINT c6_intake_observation_fk
        REFERENCES public.mail_envelope_observations(id) ON DELETE RESTRICT,
    rts_returned_at timestamptz NOT NULL,
    manifest_digest bytea NOT NULL,
    session_id uuid NOT NULL CONSTRAINT c6_intake_session_fk
        REFERENCES public.mail_evidence_sessions(id) ON DELETE RESTRICT,
    take_work_id uuid NOT NULL CONSTRAINT c6_intake_work_fk
        REFERENCES public.mail_disposition_work(id) ON DELETE RESTRICT,
    take_delivery_id uuid NOT NULL CONSTRAINT c6_intake_take_delivery_fk
        REFERENCES public.deliveries(id) ON DELETE RESTRICT,
    created_at timestamptz NOT NULL DEFAULT transaction_timestamp(),
    CONSTRAINT c6_intake_key_uq UNIQUE (bot_uid, world_id, external_mid),
    CONSTRAINT c6_intake_decision_uq UNIQUE (decision_id),
    CONSTRAINT c6_intake_work_uq UNIQUE (take_work_id),
    CONSTRAINT c6_intake_take_delivery_uq UNIQUE (take_delivery_id),
    CONSTRAINT c6_intake_leg_uq UNIQUE (contract_id, obligation_id, original_round, leg),
    CONSTRAINT c6_intake_identity_uq UNIQUE (id, contract_id, obligation_id, original_round, leg),
    CONSTRAINT c6_intake_round_uq UNIQUE (id, contract_id, obligation_id, original_round),
    CONSTRAINT c6_intake_decision_fk FOREIGN KEY (bot_uid, world_id, external_mid, decision_id, decision_kind)
        REFERENCES public.mail_final_dispositions (bot_uid, world_id, external_mid, id, kind)
        ON DELETE RESTRICT,
    CONSTRAINT c6_intake_round_fk FOREIGN KEY (contract_id, obligation_id, original_round, original_delivery_id)
        REFERENCES public.consignment_dispatch_rounds (contract_id, obligation_id, round, delivery_id)
        ON DELETE RESTRICT,
    CONSTRAINT c6_intake_sent_fk FOREIGN KEY (world_id, sent_mid, original_delivery_id, original_fence)
        REFERENCES public.delivery_sent_bindings (world_id, external_mail_id, delivery_id, fencing_version)
        ON DELETE RESTRICT,
    CONSTRAINT c6_intake_kind_ck CHECK (decision_kind = 'acquire_return'),
    CONSTRAINT c6_intake_key_ck CHECK (
        bot_uid COLLATE "C" ~ '^[1-9][0-9]{0,31}$'
        AND external_mid COLLATE "C" ~ '^[1-9][0-9]{0,31}$'
        AND sent_mid COLLATE "C" ~ '^[1-9][0-9]{0,31}$'
        AND world_id IN ('main', 'isekai')
    ),
    CONSTRAINT c6_intake_mail_distinct_ck CHECK (external_mid <> sent_mid),
    CONSTRAINT c6_intake_leg_ck CHECK (leg IN (
        'original', 'carrier', 'cash_refund', 'cash_payout', 'cash_principal')),
    CONSTRAINT c6_intake_round_ck CHECK (original_round BETWEEN 1 AND 100
        AND original_fence BETWEEN 1 AND 9007199254740991),
    CONSTRAINT c6_intake_digest_ck CHECK (public.c4_valid_digest(manifest_digest)),
    CONSTRAINT c6_intake_time_ck CHECK (isfinite(rts_returned_at) AND isfinite(created_at))
);

-- 第二个不同 MID 主张同一轮同一腿：进冲突案，不接管。
CREATE TABLE public.consignment_return_conflicts (
    bot_uid text NOT NULL,
    world_id text NOT NULL,
    external_mid text NOT NULL,
    intake_id uuid NOT NULL CONSTRAINT c6_conflict_intake_fk
        REFERENCES public.consignment_return_intakes(id) ON DELETE RESTRICT,
    observation_id uuid NOT NULL CONSTRAINT c6_conflict_observation_fk
        REFERENCES public.mail_envelope_observations(id) ON DELETE RESTRICT,
    created_at timestamptz NOT NULL DEFAULT transaction_timestamp(),
    CONSTRAINT c6_conflict_pk PRIMARY KEY (bot_uid, world_id, external_mid),
    CONSTRAINT c6_conflict_key_ck CHECK (
        bot_uid COLLATE "C" ~ '^[1-9][0-9]{0,31}$'
        AND external_mid COLLATE "C" ~ '^[1-9][0-9]{0,31}$'
        AND world_id IN ('main', 'isekai')
    ),
    CONSTRAINT c6_conflict_time_ck CHECK (isfinite(created_at))
);

-- ⑤ 退件消费：唯一 K、唯一 intake、唯一原轮资产腿，复合绑定该 intake 的起写与 Take 证明。
CREATE TABLE public.consignment_return_consumptions (
    id uuid NOT NULL CONSTRAINT c6_consumption_pk PRIMARY KEY,
    intake_id uuid NOT NULL,
    contract_id uuid NOT NULL,
    obligation_id uuid NOT NULL,
    original_round integer NOT NULL,
    leg text NOT NULL,
    bot_uid text NOT NULL,
    world_id text NOT NULL,
    external_mid text NOT NULL,
    work_id uuid NOT NULL,
    delivery_id uuid NOT NULL,
    attempt_id uuid NOT NULL,
    fence bigint NOT NULL,
    proof_id uuid NOT NULL,
    consumed_at timestamptz NOT NULL DEFAULT transaction_timestamp(),
    CONSTRAINT c6_consumption_intake_uq UNIQUE (intake_id),
    CONSTRAINT c6_consumption_key_uq UNIQUE (bot_uid, world_id, external_mid),
    CONSTRAINT c6_consumption_leg_uq UNIQUE (contract_id, obligation_id, original_round, leg),
    CONSTRAINT c6_consumption_proof_uq UNIQUE (proof_id),
    CONSTRAINT c6_consumption_identity_uq UNIQUE (id, intake_id),
    CONSTRAINT c6_consumption_full_identity_uq UNIQUE (id, intake_id, contract_id, leg),
    CONSTRAINT c6_consumption_intake_fk
        FOREIGN KEY (intake_id, contract_id, obligation_id, original_round, leg)
        REFERENCES public.consignment_return_intakes (id, contract_id, obligation_id, original_round, leg)
        ON DELETE RESTRICT,
    CONSTRAINT c6_consumption_key_fk FOREIGN KEY (bot_uid, world_id, external_mid)
        REFERENCES public.consignment_return_intakes (bot_uid, world_id, external_mid)
        ON DELETE RESTRICT,
    CONSTRAINT c6_consumption_start_fk FOREIGN KEY (work_id, delivery_id, attempt_id, fence)
        REFERENCES public.mail_disposition_write_starts (work_id, delivery_id, attempt_id, fence)
        ON DELETE RESTRICT,
    CONSTRAINT c6_consumption_proof_fk FOREIGN KEY (proof_id, work_id, delivery_id, fence)
        REFERENCES public.mail_disposition_proofs (id, work_id, delivery_id, fence)
        ON DELETE RESTRICT,
    CONSTRAINT c6_consumption_time_ck CHECK (isfinite(consumed_at))
);

-- 新轮的授权来源在两表建好后补外键：round N+1 引用 round N 的 intake 与 consumption。
ALTER TABLE public.consignment_dispatch_rounds
    ADD CONSTRAINT c6_round_intake_fk
        FOREIGN KEY (authorized_by_intake, contract_id, obligation_id, prior_round)
        REFERENCES public.consignment_return_intakes (id, contract_id, obligation_id, original_round)
        ON DELETE RESTRICT,
    ADD CONSTRAINT c6_round_consumption_fk
        FOREIGN KEY (authorized_by_consumption, authorized_by_intake)
        REFERENCES public.consignment_return_consumptions (id, intake_id)
        ON DELETE RESTRICT;

CREATE FUNCTION public.c6_guard_return_consumption() RETURNS trigger
LANGUAGE plpgsql SET search_path = pg_catalog
AS $function$
BEGIN
    -- 消费必须在同一事务里引用该 intake 唯一 Take 工作上的 take_proven 证明与起写，
    -- 证明属于同一 K 的决定；只拿到邮件或处罚事实不足以消费。
    IF NOT EXISTS (
        SELECT 1
        FROM public.consignment_return_intakes AS intake
        JOIN public.mail_disposition_proofs AS proof ON proof.id = NEW.proof_id
        WHERE intake.id = NEW.intake_id
          AND intake.take_work_id = NEW.work_id
          AND intake.take_delivery_id = NEW.delivery_id
          AND intake.decision_id = proof.decision_id
          AND proof.work_id = NEW.work_id
          AND proof.kind = 'exact_take'
          AND proof.conclusion = 'take_proven'
          AND proof.xmin = pg_current_xact_id()::xid
    ) THEN
        RAISE EXCEPTION '退件消费缺少本事务写入的精确 Take 证明'
            USING ERRCODE = '23514', CONSTRAINT = 'c6_consumption_take_proof';
    END IF;
    RETURN NEW;
END
$function$;
CREATE TRIGGER c6_consumption_binding
BEFORE INSERT ON public.consignment_return_consumptions
FOR EACH ROW EXECUTE FUNCTION public.c6_guard_return_consumption();

-- ⑥ 拒收周期与拒收事实（返回事实不可变，裁决只追加）。
CREATE TABLE public.consignment_refusal_cycles (
    id uuid NOT NULL CONSTRAINT c6_cycle_pk PRIMARY KEY,
    buyer_user_id uuid NOT NULL CONSTRAINT c6_cycle_buyer_fk
        REFERENCES public.users(id) ON DELETE RESTRICT,
    ordinal bigint NOT NULL,
    state text NOT NULL DEFAULT 'open',
    opened_at timestamptz NOT NULL,
    closed_at timestamptz,
    close_reason text,
    CONSTRAINT c6_cycle_buyer_ordinal_uq UNIQUE (buyer_user_id, ordinal),
    CONSTRAINT c6_cycle_buyer_identity_uq UNIQUE (id, buyer_user_id),
    CONSTRAINT c6_cycle_id_ck CHECK (public.c4_valid_uuid(id)),
    CONSTRAINT c6_cycle_ordinal_ck CHECK (ordinal BETWEEN 1 AND 9007199254740991),
    CONSTRAINT c6_cycle_state_ck CHECK (
        (state = 'open' AND closed_at IS NULL AND close_reason IS NULL)
        OR (state = 'closed' AND closed_at IS NOT NULL
            AND public.consignment_valid_text(close_reason, 64))
    ),
    CONSTRAINT c6_cycle_time_ck CHECK (
        isfinite(opened_at) AND (closed_at IS NULL OR (isfinite(closed_at) AND closed_at >= opened_at))
    )
);
-- 买家同一时刻至多一个 open 周期。
CREATE UNIQUE INDEX c6_cycle_open_uq
    ON public.consignment_refusal_cycles (buyer_user_id) WHERE state = 'open';

CREATE TABLE public.consignment_return_facts (
    return_fact_id uuid NOT NULL CONSTRAINT c6_fact_pk PRIMARY KEY,
    intake_id uuid NOT NULL CONSTRAINT c6_fact_intake_fk
        REFERENCES public.consignment_return_intakes(id) ON DELETE RESTRICT,
    contract_id uuid NOT NULL,
    obligation_id uuid NOT NULL,
    original_round integer NOT NULL,
    leg text NOT NULL,
    kind text NOT NULL,
    buyer_user_id uuid NOT NULL CONSTRAINT c6_fact_buyer_fk
        REFERENCES public.users(id) ON DELETE RESTRICT,
    cycle_id uuid NOT NULL,
    returned_at timestamptz NOT NULL,
    returned_minute_end timestamptz NOT NULL,
    proven_at timestamptz NOT NULL,
    delivery_close_at timestamptz,
    CONSTRAINT c6_fact_intake_uq UNIQUE (intake_id),
    CONSTRAINT c6_fact_leg_uq UNIQUE (contract_id, obligation_id, original_round, leg),
    CONSTRAINT c6_fact_member_uq UNIQUE (return_fact_id, contract_id),
    CONSTRAINT c6_fact_cycle_fk FOREIGN KEY (cycle_id, buyer_user_id)
        REFERENCES public.consignment_refusal_cycles (id, buyer_user_id) ON DELETE RESTRICT,
    CONSTRAINT c6_fact_intake_identity_fk
        FOREIGN KEY (intake_id, contract_id, obligation_id, original_round, leg)
        REFERENCES public.consignment_return_intakes (id, contract_id, obligation_id, original_round, leg)
        ON DELETE RESTRICT,
    CONSTRAINT c6_fact_id_ck CHECK (public.c4_valid_uuid(return_fact_id)),
    CONSTRAINT c6_fact_kind_ck CHECK (kind IN ('main_cod_return', 'isekai_unpaid_carrier_return')),
    CONSTRAINT c6_fact_close_shape_ck CHECK (
        (kind = 'main_cod_return' AND delivery_close_at IS NULL)
        OR (kind = 'isekai_unpaid_carrier_return' AND delivery_close_at IS NOT NULL)
    ),
    CONSTRAINT c6_fact_time_ck CHECK (
        isfinite(returned_at) AND isfinite(proven_at)
        AND returned_minute_end = returned_at + interval '1 minute'
        AND (delivery_close_at IS NULL OR isfinite(delivery_close_at))
    )
);

CREATE TABLE public.consignment_return_fact_verdicts (
    id uuid NOT NULL CONSTRAINT c6_verdict_pk PRIMARY KEY,
    return_fact_id uuid NOT NULL CONSTRAINT c6_verdict_fact_fk
        REFERENCES public.consignment_return_facts(return_fact_id) ON DELETE RESTRICT,
    verdict text NOT NULL,
    reason text,
    evaluated_at timestamptz NOT NULL,
    CONSTRAINT c6_verdict_identity_uq UNIQUE (id, return_fact_id),
    CONSTRAINT c6_verdict_id_ck CHECK (public.c4_valid_uuid(id)),
    CONSTRAINT c6_verdict_shape_ck CHECK (
        (verdict = 'qualified' AND reason IS NULL)
        OR (verdict = 'not_counted' AND reason IN (
            'after_delivery_closed', 'paid_or_opposite', 'wrong_asset', 'duplicate'))
        OR (verdict = 'pending' AND reason IN (
            'boundary_minute_ambiguous', 'deliverability_disputed', 'ownership_unproven'))
    ),
    CONSTRAINT c6_verdict_time_ck CHECK (isfinite(evaluated_at))
);
-- 每个返回事实至多一次“合格”裁决；待判与不计可以随新观察追加。
CREATE UNIQUE INDEX c6_verdict_qualified_uq
    ON public.consignment_return_fact_verdicts (return_fact_id) WHERE verdict = 'qualified';

CREATE TABLE public.consignment_refusals (
    id uuid NOT NULL CONSTRAINT c6_refusal_pk PRIMARY KEY,
    return_fact_id uuid NOT NULL,
    verdict_id uuid NOT NULL,
    buyer_user_id uuid NOT NULL CONSTRAINT c6_refusal_buyer_fk
        REFERENCES public.users(id) ON DELETE RESTRICT,
    cycle_id uuid NOT NULL,
    contract_id uuid NOT NULL,
    kind text NOT NULL,
    qualified_at timestamptz NOT NULL,
    CONSTRAINT c6_refusal_fact_uq UNIQUE (return_fact_id),
    CONSTRAINT c6_refusal_fact_fk FOREIGN KEY (return_fact_id, contract_id)
        REFERENCES public.consignment_return_facts (return_fact_id, contract_id) ON DELETE RESTRICT,
    CONSTRAINT c6_refusal_verdict_fk FOREIGN KEY (verdict_id, return_fact_id)
        REFERENCES public.consignment_return_fact_verdicts (id, return_fact_id) ON DELETE RESTRICT,
    CONSTRAINT c6_refusal_cycle_fk FOREIGN KEY (cycle_id, buyer_user_id)
        REFERENCES public.consignment_refusal_cycles (id, buyer_user_id) ON DELETE RESTRICT,
    CONSTRAINT c6_refusal_id_ck CHECK (public.c4_valid_uuid(id)),
    CONSTRAINT c6_refusal_kind_ck CHECK (kind IN ('main_cod_return', 'isekai_unpaid_carrier_return')),
    CONSTRAINT c6_refusal_time_ck CHECK (isfinite(qualified_at))
);

CREATE FUNCTION public.c6_guard_refusal() RETURNS trigger
LANGUAGE plpgsql SET search_path = pg_catalog
AS $function$
BEGIN
    -- 拒收只能引用本事务可见、判为 qualified 的裁决，且买家、周期、种类与返回事实一致。
    IF NOT EXISTS (
        SELECT 1
        FROM public.consignment_return_fact_verdicts AS verdict
        JOIN public.consignment_return_facts AS fact ON fact.return_fact_id = verdict.return_fact_id
        WHERE verdict.id = NEW.verdict_id
          AND verdict.verdict = 'qualified'
          AND fact.buyer_user_id = NEW.buyer_user_id
          AND fact.cycle_id = NEW.cycle_id
          AND fact.kind = NEW.kind
    ) THEN
        RAISE EXCEPTION '拒收必须绑定合格裁决且与返回事实一致'
            USING ERRCODE = '23514', CONSTRAINT = 'c6_refusal_qualified';
    END IF;
    RETURN NEW;
END
$function$;
CREATE TRIGGER c6_refusal_binding
BEFORE INSERT ON public.consignment_refusals
FOR EACH ROW EXECUTE FUNCTION public.c6_guard_refusal();

-- ⑦ 处罚、构成项与唯一待执行账号工作。pending 的处罚就是新购阻断。
CREATE TABLE public.consignment_sanctions (
    id uuid NOT NULL CONSTRAINT c6_sanction_pk PRIMARY KEY,
    buyer_user_id uuid NOT NULL CONSTRAINT c6_sanction_buyer_fk
        REFERENCES public.users(id) ON DELETE RESTRICT,
    cycle_id uuid NOT NULL,
    rule text NOT NULL,
    t0 timestamptz NOT NULL,
    threshold smallint NOT NULL,
    window_from timestamptz,
    window_to timestamptz,
    trigger_return_fact_id uuid NOT NULL CONSTRAINT c6_sanction_trigger_fk
        REFERENCES public.consignment_return_facts(return_fact_id) ON DELETE RESTRICT,
    state text NOT NULL DEFAULT 'pending',
    version bigint NOT NULL DEFAULT 1,
    CONSTRAINT c6_sanction_cycle_uq UNIQUE (buyer_user_id, cycle_id),
    CONSTRAINT c6_sanction_identity_uq UNIQUE (id, buyer_user_id),
    CONSTRAINT c6_sanction_cycle_fk FOREIGN KEY (cycle_id, buyer_user_id)
        REFERENCES public.consignment_refusal_cycles (id, buyer_user_id) ON DELETE RESTRICT,
    CONSTRAINT c6_sanction_id_ck CHECK (public.c4_valid_uuid(id)),
    CONSTRAINT c6_sanction_rule_ck CHECK (rule IN (
        'main_cod_returns', 'isekai_unpaid_carrier_returns')),
    CONSTRAINT c6_sanction_threshold_ck CHECK (threshold BETWEEN 2 AND 100),
    CONSTRAINT c6_sanction_window_ck CHECK (
        (rule = 'main_cod_returns' AND window_from IS NULL AND window_to IS NULL)
        OR (rule = 'isekai_unpaid_carrier_returns' AND window_from IS NOT NULL
            AND window_to IS NOT NULL AND window_to = t0 AND window_from = t0 - interval '2160 hours')
    ),
    CONSTRAINT c6_sanction_state_ck CHECK (state IN ('pending', 'applied', 'cycle_closed')),
    CONSTRAINT c6_sanction_version_ck CHECK (version BETWEEN 1 AND 9007199254740991),
    CONSTRAINT c6_sanction_time_ck CHECK (isfinite(t0))
);
CREATE INDEX c6_sanction_pending_idx
    ON public.consignment_sanctions (buyer_user_id) WHERE state = 'pending';

CREATE TABLE public.consignment_sanction_members (
    sanction_id uuid NOT NULL CONSTRAINT c6_member_sanction_fk
        REFERENCES public.consignment_sanctions(id) ON DELETE RESTRICT,
    return_fact_id uuid NOT NULL CONSTRAINT c6_member_fact_fk
        REFERENCES public.consignment_return_facts(return_fact_id) ON DELETE RESTRICT,
    CONSTRAINT c6_member_pk PRIMARY KEY (sanction_id, return_fact_id),
    -- 构成项全局只用一次：一个返回事实不能凑数两个处罚。
    CONSTRAINT c6_member_fact_uq UNIQUE (return_fact_id)
);

-- 5. 处罚构成项与触发事实绑定处罚的买家、周期与规则种类。
CREATE OR REPLACE FUNCTION public.c6_check_sanction_members() RETURNS trigger
LANGUAGE plpgsql SET search_path = pg_catalog
AS $function$
DECLARE
    checked uuid;
    required smallint;
    present integer;
BEGIN
    IF TG_TABLE_NAME = 'consignment_sanctions' THEN
        checked := NEW.id;
    ELSE
        checked := NEW.sanction_id;
    END IF;
    SELECT sanction.threshold INTO required
    FROM public.consignment_sanctions AS sanction WHERE sanction.id = checked;
    SELECT count(*) INTO present
    FROM public.consignment_sanction_members AS member WHERE member.sanction_id = checked;
    -- 处罚、恰 threshold 个构成项、唯一账号工作在 COMMIT 前整体成形（触发返回事实必为构成项之一）；
    -- 每个构成项还必须属于处罚的买家与周期，且事实种类与规则一致。
    IF required IS NULL OR present <> required
       OR NOT EXISTS (
           SELECT 1 FROM public.consignment_sanctions AS sanction
           JOIN public.consignment_sanction_members AS member
             ON member.sanction_id = sanction.id
            AND member.return_fact_id = sanction.trigger_return_fact_id
           WHERE sanction.id = checked)
       OR NOT EXISTS (
           SELECT 1 FROM public.consignment_account_work AS work WHERE work.sanction_id = checked)
       OR EXISTS (
           SELECT 1
           FROM public.consignment_sanctions AS sanction
           JOIN public.consignment_sanction_members AS member
             ON member.sanction_id = sanction.id
           JOIN public.consignment_return_facts AS fact
             ON fact.return_fact_id = member.return_fact_id
           WHERE sanction.id = checked
             AND (fact.buyer_user_id IS DISTINCT FROM sanction.buyer_user_id
                  OR fact.cycle_id IS DISTINCT FROM sanction.cycle_id
                  OR NOT (
                      (sanction.rule = 'main_cod_returns'
                          AND fact.kind = 'main_cod_return')
                      OR (sanction.rule = 'isekai_unpaid_carrier_returns'
                          AND fact.kind = 'isekai_unpaid_carrier_return')
                  ))) THEN
        RAISE EXCEPTION '处罚必须同事务带齐构成项与唯一账号工作，且构成项属于同一买家、周期与规则'
            USING ERRCODE = '23514', CONSTRAINT = 'c6_sanction_shape';
    END IF;
    RETURN NULL;
END
$function$;

CREATE TABLE public.consignment_account_work (
    id uuid NOT NULL CONSTRAINT c6_account_work_pk PRIMARY KEY,
    sanction_id uuid NOT NULL,
    buyer_user_id uuid NOT NULL,
    state text NOT NULL DEFAULT 'pending',
    version bigint NOT NULL DEFAULT 1,
    created_at timestamptz NOT NULL DEFAULT transaction_timestamp(),
    CONSTRAINT c6_account_work_sanction_uq UNIQUE (sanction_id),
    CONSTRAINT c6_account_work_sanction_fk FOREIGN KEY (sanction_id, buyer_user_id)
        REFERENCES public.consignment_sanctions (id, buyer_user_id) ON DELETE RESTRICT,
    CONSTRAINT c6_account_work_id_ck CHECK (public.c4_valid_uuid(id)),
    CONSTRAINT c6_account_work_state_ck CHECK (state IN ('pending', 'claimed', 'completed', 'cancelled')),
    CONSTRAINT c6_account_work_version_ck CHECK (version BETWEEN 1 AND 9007199254740991),
    CONSTRAINT c6_account_work_time_ck CHECK (isfinite(created_at))
);
CREATE CONSTRAINT TRIGGER c6_sanction_shape
AFTER INSERT ON public.consignment_sanctions
DEFERRABLE INITIALLY DEFERRED
FOR EACH ROW EXECUTE FUNCTION public.c6_check_sanction_members();
CREATE CONSTRAINT TRIGGER c6_sanction_member_shape
AFTER INSERT ON public.consignment_sanction_members
DEFERRABLE INITIALLY DEFERRED
FOR EACH ROW EXECUTE FUNCTION public.c6_check_sanction_members();

-- 周期、处罚与账号工作是可变投影：只允许一步前进的状态迁移，身份列不可改。
CREATE FUNCTION public.c6_guard_projection_transition() RETURNS trigger
LANGUAGE plpgsql SET search_path = pg_catalog
AS $function$
BEGIN
    IF TG_TABLE_NAME = 'consignment_refusal_cycles' THEN
        IF OLD.state <> 'open' OR NEW.state <> 'closed'
           OR NEW.id <> OLD.id OR NEW.buyer_user_id <> OLD.buyer_user_id
           OR NEW.ordinal <> OLD.ordinal OR NEW.opened_at <> OLD.opened_at THEN
            RAISE EXCEPTION '拒收周期只能由 open 关闭一次'
                USING ERRCODE = '23514', CONSTRAINT = 'c6_cycle_transition';
        END IF;
    ELSIF TG_TABLE_NAME = 'consignment_sanctions' THEN
        IF OLD.state <> 'pending' OR NEW.state NOT IN ('applied', 'cycle_closed')
           OR NEW.version <> OLD.version + 1
           OR ROW(NEW.id, NEW.buyer_user_id, NEW.cycle_id, NEW.rule, NEW.t0, NEW.threshold,
                  NEW.window_from, NEW.window_to, NEW.trigger_return_fact_id)
              IS DISTINCT FROM
              ROW(OLD.id, OLD.buyer_user_id, OLD.cycle_id, OLD.rule, OLD.t0, OLD.threshold,
                  OLD.window_from, OLD.window_to, OLD.trigger_return_fact_id) THEN
            RAISE EXCEPTION '处罚只能由 pending 前进一次且规则与构成不可改'
                USING ERRCODE = '23514', CONSTRAINT = 'c6_sanction_transition';
        END IF;
    ELSE
        IF NEW.version <> OLD.version + 1 OR NEW.id <> OLD.id
           OR NEW.sanction_id <> OLD.sanction_id OR NEW.buyer_user_id <> OLD.buyer_user_id
           OR NEW.created_at <> OLD.created_at
           OR NOT (
               (OLD.state = 'pending' AND NEW.state IN ('claimed', 'cancelled'))
               OR (OLD.state = 'claimed' AND NEW.state IN ('pending', 'completed', 'cancelled'))
           ) THEN
            RAISE EXCEPTION '账号工作状态迁移不合法'
                USING ERRCODE = '23514', CONSTRAINT = 'c6_account_work_transition';
        END IF;
    END IF;
    RETURN NEW;
END
$function$;
CREATE TRIGGER c6_cycle_transition
BEFORE UPDATE ON public.consignment_refusal_cycles
FOR EACH ROW EXECUTE FUNCTION public.c6_guard_projection_transition();
CREATE TRIGGER c6_sanction_transition
BEFORE UPDATE ON public.consignment_sanctions
FOR EACH ROW EXECUTE FUNCTION public.c6_guard_projection_transition();
CREATE TRIGGER c6_account_work_transition
BEFORE UPDATE ON public.consignment_account_work
FOR EACH ROW EXECUTE FUNCTION public.c6_guard_projection_transition();

-- 新购阻断：买家有 pending 处罚时不得新建 Sale（与应用层的买家互斥互为兜底，不变量 2）。
CREATE FUNCTION public.c6_reject_sale_with_pending_sanction() RETURNS trigger
LANGUAGE plpgsql SET search_path = pg_catalog
AS $function$
BEGIN
    IF EXISTS (
        SELECT 1 FROM public.consignment_sanctions AS sanction
        WHERE sanction.buyer_user_id = NEW.buyer_user_id AND sanction.state = 'pending'
    ) THEN
        RAISE EXCEPTION '买家有待执行处罚，不能新购'
            USING ERRCODE = '23514', CONSTRAINT = 'c6_sale_buyer_sanction_pending';
    END IF;
    RETURN NEW;
END
$function$;
CREATE TRIGGER c6_sale_buyer_sanction
BEFORE INSERT ON public.consignment_sales
FOR EACH ROW EXECUTE FUNCTION public.c6_reject_sale_with_pending_sanction();

-- ⑧ 季末关闭未起写的取得工作（6D6）：只追加，且该工作确无起写事实。
CREATE TABLE public.consignment_work_closures (
    work_id uuid NOT NULL CONSTRAINT c6_closure_pk PRIMARY KEY
        CONSTRAINT c6_closure_work_fk REFERENCES public.mail_disposition_work(id) ON DELETE RESTRICT,
    position_id uuid NOT NULL CONSTRAINT c6_closure_position_fk
        REFERENCES public.consignment_custody_positions(id) ON DELETE RESTRICT,
    reason text NOT NULL,
    closed_at timestamptz NOT NULL DEFAULT transaction_timestamp(),
    CONSTRAINT c6_closure_reason_ck CHECK (reason = 'season_ended'),
    CONSTRAINT c6_closure_time_ck CHECK (isfinite(closed_at))
);
CREATE FUNCTION public.c6_guard_work_closure() RETURNS trigger
LANGUAGE plpgsql SET search_path = pg_catalog
AS $function$
BEGIN
    -- 已起写的工作不可关闭：起写后只能核对，不能终结（不变量 4）。
    IF EXISTS (SELECT 1 FROM public.mail_disposition_write_starts AS start
               WHERE start.work_id = NEW.work_id) THEN
        RAISE EXCEPTION '已起写的取得工作不能关闭'
            USING ERRCODE = '23514', CONSTRAINT = 'c6_closure_started_work';
    END IF;
    -- 关闭记录引用的取得工作与仓位必须属于同一最终决定，防止跨封冒名关闭（不变量 2、6）。
    IF NOT EXISTS (
        SELECT 1
        FROM public.mail_disposition_work AS work
        JOIN public.consignment_deposit_items AS item
          ON item.decision_id = work.decision_id
        JOIN public.consignment_custody_positions AS position
          ON position.item_id = item.id
        WHERE work.id = NEW.work_id
          AND work.action = 'take'
          AND position.id = NEW.position_id
    ) THEN
        RAISE EXCEPTION '取得工作关闭记录的工作与仓位必须属于同一决定'
            USING ERRCODE = '23514', CONSTRAINT = 'c6_closure_position_match';
    END IF;
    RETURN NEW;
END
$function$;
CREATE TRIGGER c6_closure_binding
BEFORE INSERT ON public.consignment_work_closures
FOR EACH ROW EXECUTE FUNCTION public.c6_guard_work_closure();

-- ⑨ 资金：寄售合同分配键、来源种类与收款事实。
-- 分配唯一键：账户用途两 FK 空，拍卖只带 lot，寄售只带合同；两个可空列均按 NULLS NOT DISTINCT 参与。
ALTER TABLE public.settlement_funding_allocations
    ADD COLUMN consignment_contract_id uuid CONSTRAINT c6_allocation_contract_fk
        REFERENCES public.consignment_contracts(contract_id) ON DELETE RESTRICT;
ALTER TABLE public.settlement_funding_allocations
    DROP CONSTRAINT settlement_funding_allocations_uid_purpose_lot_id_key,
    DROP CONSTRAINT settlement_funding_allocations_purpose_check,
    ADD CONSTRAINT c6_allocation_key_uq
        UNIQUE NULLS NOT DISTINCT (uid, purpose, lot_id, consignment_contract_id),
    ADD CONSTRAINT c6_allocation_owner_ck CHECK (
        lot_id IS NULL OR consignment_contract_id IS NULL
    ),
    ADD CONSTRAINT c6_allocation_purpose_ck CHECK (purpose IN (
        'proprietary', 'compensation', 'quarantine', 'seller', 'tax', 'retained', 'refund',
        'carrier', 'consignment_transit', 'fee', 'carrier_writeoff'
    )),
    -- 过渡、手续费与不可支用核销子账只属于某个寄售合同；寄售合同行只用下列用途。
    ADD CONSTRAINT c6_allocation_contract_purpose_ck CHECK (
        (consignment_contract_id IS NULL
            AND purpose NOT IN ('consignment_transit', 'fee', 'carrier_writeoff'))
        OR (consignment_contract_id IS NOT NULL AND purpose IN (
            'seller', 'fee', 'refund', 'carrier', 'retained', 'consignment_transit',
            'carrier_writeoff'))
    );

ALTER TABLE public.settlement_funding_entries
    DROP CONSTRAINT settlement_funding_entries_kind_check,
    ADD CONSTRAINT c6_entry_kind_ck CHECK (kind IN (
        'issue', 'transfer', 'reserve', 'in_flight', 'unknown', 'spent', 'return', 'claimed'
    ));

-- ㉑ PIWS5：寄售 record_only 载体首封的 record_carrier 来源对真实派发轮载荷可验（本节追加在授权重放之前）。
-- 000136 的 settlement_record_carrier_consignment_valid_000136 按通用投递载荷要求 `equipment_secret_refs = []`；
-- 寄售派发轮的投递载荷（首轮与补寄同形）只带 `equipment_ids`、没有该键，判定恒为假，record_only 的载体起写
-- 因而一律失败关闭。这里整函数重建，只把“无附件”判据改为：两个键至少出现一个，且出现的键都是空数组；
-- 其余条件逐字不变（不变量 6：仍只认 isekai 载体义务在 main 的冻结派发轮、1 Credit、COD P+1、同合同同义务的
-- carrier 分配，账户与成交都冻结为 record_only）。CREATE OR REPLACE 保留函数 OID，调用它的 issue 上限触发器不变。
CREATE OR REPLACE FUNCTION public.settlement_record_carrier_consignment_valid_000136(
    checked_source_id uuid,
    checked_credit_id uuid
)
RETURNS boolean
LANGUAGE sql
STABLE
SET search_path = pg_catalog, public
AS $function$
    SELECT EXISTS (
        SELECT 1
        FROM public.settlement_funding_sources AS source
        JOIN public.settlement_funding_accounts AS account ON account.uid = source.uid
        JOIN public.deliveries AS delivery ON delivery.id = source.source_key
        JOIN public.consignment_dispatch_rounds AS round ON round.delivery_id = delivery.id
        JOIN public.settlement_obligations AS obligation
          ON obligation.id = round.obligation_id AND obligation.contract_id = round.contract_id
        JOIN public.settlement_obligation_fulfillments AS fulfillment
          ON fulfillment.obligation_id = obligation.id
        JOIN public.consignment_sales AS sale ON sale.contract_id = obligation.contract_id
        JOIN public.settlement_funding_allocations AS credit
          ON credit.id = checked_credit_id
         AND credit.uid = source.uid
         AND credit.purpose = 'carrier'
         AND credit.consignment_contract_id = obligation.contract_id
         AND credit.obligation_id = obligation.id
        WHERE source.id = checked_source_id
          AND source.kind = 'record_carrier'
          AND source.amount = 1
          AND account.accounting_mode = 'record_only'
          AND sale.funding_uid = source.uid
          AND sale.funding_mode = 'record_only'
          AND obligation.obligation_kind = 'winner_payment_carrier_cod'
          AND obligation.world_id = 'isekai'
          AND obligation.carrier_credit = 1
          AND obligation.business_state = 'ready'
          AND fulfillment.dispatch_world = 'main'
          AND fulfillment.delivery_operation = 'send'
          AND round.world_id = 'main'
          AND round.credits = 1
          AND round.cod = obligation.amount::numeric + obligation.carrier_credit::numeric
          AND delivery.origin_kind = 'settlement'
          AND delivery.origin_id = obligation.id::text
          AND delivery.payload->>'operation' = 'send'
          AND delivery.payload->>'world' = 'main'
          AND delivery.payload->>'credits' = '1'
          AND delivery.payload->>'cod' =
              (obligation.amount::numeric + obligation.carrier_credit::numeric)::text
          AND (delivery.payload ? 'equipment_ids' OR delivery.payload ? 'equipment_secret_refs')
          AND COALESCE(delivery.payload->'equipment_ids', '[]'::jsonb) = '[]'::jsonb
          AND COALESCE(delivery.payload->'equipment_secret_refs', '[]'::jsonb) = '[]'::jsonb
    );
$function$;

-- 现行累计 issue 上限触发器（000131 版）整函数复制，只新增跨 source 守卫：
-- 贷入寄售合同分配的 issue 只能来自绑定了寄售收据的付款 source（上限即收据新发行额 U）或 record_carrier，
-- opening（reconciliation）不得直接向合同用途发行，只能经 transfer 借出已含部分。
CREATE OR REPLACE FUNCTION public.enforce_settlement_funding_issue_limit_000120()
RETURNS trigger
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = pg_catalog, public
AS $function$
DECLARE
    source_uid text;
    source_kind text;
    source_key uuid;
    source_amount bigint;
    source_proof_digest bytea;
    counted_source uuid;
BEGIN
    IF NEW.kind NOT IN ('issue', 'return') THEN
        RETURN NEW;
    END IF;
    SELECT source.uid, source.kind, source.source_key, source.amount, source.proof_digest
    INTO source_uid, source_kind, source_key, source_amount, source_proof_digest
    FROM public.settlement_funding_sources AS source
    WHERE source.id = NEW.source_id
    FOR UPDATE;
    IF NOT FOUND OR source_uid IS DISTINCT FROM NEW.uid THEN
        RAISE EXCEPTION '资金分录来源不存在或 UID 不匹配'
            USING ERRCODE = '23514';
    END IF;
    IF NEW.kind = 'issue'
       AND source_kind NOT IN ('reconciliation', 'collected_payment')
       AND NOT (
           (source_kind = 'record_carrier'
            AND NEW.amount = 1
            AND (public.settlement_record_carrier_source_valid_000120(NEW.source_id, true)
                 OR public.settlement_record_carrier_consignment_valid_000136(
                        NEW.source_id, NEW.credit_id)))
           OR (source_kind = 'record_opening'
               AND NEW.command_id = source_key
               AND NEW.proof_digest = source_proof_digest
               AND public.settlement_record_opening_credit_valid_000120(NEW.uid, NEW.credit_id))
           OR (
               source_kind IN (
                   'record_internal_purchase',
                   'record_operator_equipment_loss',
                   'record_compensation'
               )
               AND NEW.proof_digest = source_proof_digest
               AND public.settlement_record_only_source_valid_000120(
                   NEW.source_id, NEW.credit_id, true
               )
           )
       ) THEN
        RAISE EXCEPTION 'issue 来源必须匹配冻结结算与 record_only 责任事实'
            USING ERRCODE = '23514';
    END IF;
    -- 000136 新增：寄售合同分配只接受绑定了收据的付款 source 或 record_carrier 的发行。
    IF NEW.kind = 'issue' AND EXISTS (
        SELECT 1 FROM public.settlement_funding_allocations AS credit
        WHERE credit.id = NEW.credit_id AND credit.consignment_contract_id IS NOT NULL
    ) AND NOT (
        (source_kind = 'collected_payment' AND EXISTS (
            SELECT 1 FROM public.consignment_cod_receipts AS receipt
            WHERE receipt.source_id = NEW.source_id AND receipt.new_issue = source_amount))
        OR source_kind = 'record_carrier'
    ) THEN
        RAISE EXCEPTION '寄售合同分配只能由绑定收据的付款来源发行'
            USING ERRCODE = '23514', CONSTRAINT = 'c6_issue_cross_source';
    END IF;
    IF NEW.kind = 'return' THEN
        IF source_kind <> 'returned_delivery' OR NEW.amount <> source_amount
           OR EXISTS (
               SELECT 1 FROM public.settlement_funding_entries AS entry
               WHERE entry.source_id = NEW.source_id
           ) THEN
            RAISE EXCEPTION 'returned_delivery 来源必须唯一发行一笔完整 return'
                USING ERRCODE = '23514';
        END IF;
    END IF;
    UPDATE public.settlement_funding_sources AS source
    SET issued_amount = source.issued_amount + NEW.amount
    WHERE source.id = NEW.source_id
      AND source.uid = NEW.uid
      AND source.issued_amount::numeric + NEW.amount::numeric <= source.amount::numeric
    RETURNING source.id INTO counted_source;
    IF counted_source IS NULL THEN
        RAISE EXCEPTION '资金来源分录超过冻结额度'
            USING ERRCODE = '23514';
    END IF;
    RETURN NEW;
END
$function$;

-- COD 实收：一笔远端实收只有一份经济结果。主键仍是 source_id；经济键（原 UID、世界、原付款 Sent MID、
-- COD 腿）、付款义务、付款 delivery 各自唯一；单存 G、A、U，0 <= A <= G 且 U = G - A。
CREATE TABLE public.consignment_cod_receipts (
    source_id uuid NOT NULL CONSTRAINT c6_cod_receipt_pk PRIMARY KEY,
    uid text NOT NULL,
    contract_id uuid NOT NULL,
    payment_obligation_id uuid NOT NULL,
    delivery_id uuid NOT NULL,
    world_id text NOT NULL,
    sent_mid text NOT NULL,
    sent_fence bigint NOT NULL,
    cod_leg text NOT NULL,
    remote_payment_ref text,
    receipt_key_id uuid NOT NULL,
    gross bigint NOT NULL,
    opening_included bigint NOT NULL,
    new_issue bigint NOT NULL,
    CONSTRAINT c6_cod_receipt_key_uq UNIQUE (uid, world_id, sent_mid, cod_leg),
    CONSTRAINT c6_cod_receipt_key_id_uq UNIQUE (receipt_key_id),
    CONSTRAINT c6_cod_receipt_obligation_uq UNIQUE (payment_obligation_id),
    CONSTRAINT c6_cod_receipt_delivery_uq UNIQUE (delivery_id),
    CONSTRAINT c6_cod_receipt_contract_uq UNIQUE (source_id, contract_id),
    CONSTRAINT c6_cod_receipt_key_identity_uq UNIQUE (source_id, receipt_key_id),
    CONSTRAINT c6_cod_receipt_base_fk
        FOREIGN KEY (source_id, uid, payment_obligation_id, delivery_id)
        REFERENCES public.settlement_funding_receipts (source_id, uid, payment_obligation_id, delivery_id)
        ON DELETE RESTRICT,
    CONSTRAINT c6_cod_receipt_obligation_fk FOREIGN KEY (payment_obligation_id, contract_id)
        REFERENCES public.settlement_obligations (id, contract_id) ON DELETE RESTRICT,
    CONSTRAINT c6_cod_receipt_sent_fk FOREIGN KEY (world_id, sent_mid, delivery_id, sent_fence)
        REFERENCES public.delivery_sent_bindings (world_id, external_mail_id, delivery_id, fencing_version)
        ON DELETE RESTRICT,
    CONSTRAINT c6_cod_receipt_world_ck CHECK (world_id = 'main'),
    CONSTRAINT c6_cod_receipt_uid_ck CHECK (uid COLLATE "C" ~ '^[1-9][0-9]*$' AND length(uid) <= 19),
    CONSTRAINT c6_cod_receipt_leg_ck CHECK (cod_leg IN ('original', 'carrier')),
    CONSTRAINT c6_cod_receipt_ref_ck CHECK (
        remote_payment_ref IS NULL OR public.consignment_safe_observation_text(remote_payment_ref, 128)),
    -- 金额守恒：0 <= A <= G，U = G - A；付款 source 的可发行上限是 U，可为零。
    CONSTRAINT c6_cod_receipt_split_ck CHECK (
        gross > 0 AND opening_included >= 0 AND opening_included <= gross
        AND new_issue = gross - opening_included
    )
);
CREATE UNIQUE INDEX c6_cod_receipt_remote_ref_uq
    ON public.consignment_cod_receipts (uid, remote_payment_ref) WHERE remote_payment_ref IS NOT NULL;

-- opening 份额：对账 owner 以不可变份额指明原 UID、边界、opening source、实际 opening issue entry、
-- 原 allocation 与可归属金额区间；同一 entry 的区间不相交（触发器串行化后判定），每段只被一个实收业务键消费一次。
CREATE TABLE public.consignment_opening_slices (
    id uuid NOT NULL CONSTRAINT c6_slice_pk PRIMARY KEY,
    uid text NOT NULL,
    receipt_key_id uuid NOT NULL,
    boundary_at timestamptz NOT NULL,
    opening_source_id uuid NOT NULL CONSTRAINT c6_slice_source_fk
        REFERENCES public.settlement_funding_sources(id) ON DELETE RESTRICT,
    opening_issue_entry_id uuid NOT NULL CONSTRAINT c6_slice_entry_fk
        REFERENCES public.settlement_funding_entries(id) ON DELETE RESTRICT,
    original_allocation_id uuid NOT NULL CONSTRAINT c6_slice_allocation_fk
        REFERENCES public.settlement_funding_allocations(id) ON DELETE RESTRICT,
    amount_from bigint NOT NULL,
    amount_to bigint NOT NULL,
    basis text NOT NULL,
    created_at timestamptz NOT NULL DEFAULT transaction_timestamp(),
    CONSTRAINT c6_slice_key_uq UNIQUE (id, receipt_key_id),
    CONSTRAINT c6_slice_id_ck CHECK (public.c4_valid_uuid(id)),
    CONSTRAINT c6_slice_uid_ck CHECK (uid COLLATE "C" ~ '^[1-9][0-9]*$' AND length(uid) <= 19),
    CONSTRAINT c6_slice_range_ck CHECK (amount_from >= 0 AND amount_to > amount_from),
    CONSTRAINT c6_slice_basis_ck CHECK (public.consignment_safe_observation_text(basis, 256)),
    CONSTRAINT c6_slice_time_ck CHECK (isfinite(boundary_at) AND isfinite(created_at))
);
CREATE INDEX c6_slice_entry_idx
    ON public.consignment_opening_slices (opening_issue_entry_id, amount_from);

-- SECURITY DEFINER：运行账号对 settlement_funding_entries 只有 SELECT、INSERT，没有 UPDATE，
-- 而本触发器要 FOR UPDATE 锁 entry 行让同一 entry 的并发登记串行化（6B2 PG 例发现，未发布迁移原地修改）。
CREATE FUNCTION public.c6_guard_opening_slice() RETURNS trigger
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog
AS $function$
DECLARE
    entry_row public.settlement_funding_entries%ROWTYPE;
BEGIN
    -- 对 entry 行加锁，让同一 entry 上的并发登记串行化，再判区间相交（btree_gist 不作依赖）。
    SELECT * INTO entry_row
    FROM public.settlement_funding_entries WHERE id = NEW.opening_issue_entry_id FOR UPDATE;
    IF NOT FOUND OR entry_row.kind <> 'issue' OR entry_row.uid <> NEW.uid
       OR entry_row.source_id IS DISTINCT FROM NEW.opening_source_id
       OR entry_row.credit_id IS DISTINCT FROM NEW.original_allocation_id
       OR NEW.amount_to > entry_row.amount THEN
        RAISE EXCEPTION '份额必须落在同 UID opening 发行分录的正额范围内'
            USING ERRCODE = '23514', CONSTRAINT = 'c6_slice_entry_range';
    END IF;
    IF NOT EXISTS (
        SELECT 1 FROM public.settlement_funding_sources AS source
        WHERE source.id = NEW.opening_source_id AND source.uid = NEW.uid
          AND source.kind IN ('reconciliation', 'record_opening')
    ) THEN
        RAISE EXCEPTION '份额只能来自本 UID 的 opening 来源'
            USING ERRCODE = '23514', CONSTRAINT = 'c6_slice_source_kind';
    END IF;
    IF EXISTS (
        SELECT 1 FROM public.consignment_opening_slices AS other
        WHERE other.opening_issue_entry_id = NEW.opening_issue_entry_id
          AND other.amount_from < NEW.amount_to AND NEW.amount_from < other.amount_to
    ) THEN
        RAISE EXCEPTION '同一 opening 分录的份额区间不得相交'
            USING ERRCODE = '23514', CONSTRAINT = 'c6_slice_overlap';
    END IF;
    RETURN NEW;
END
$function$;
CREATE TRIGGER c6_slice_binding
BEFORE INSERT ON public.consignment_opening_slices
FOR EACH ROW EXECUTE FUNCTION public.c6_guard_opening_slice();

CREATE TABLE public.consignment_opening_slice_uses (
    slice_id uuid NOT NULL CONSTRAINT c6_slice_use_pk PRIMARY KEY,
    receipt_source_id uuid NOT NULL,
    receipt_key_id uuid NOT NULL,
    CONSTRAINT c6_slice_use_slice_fk FOREIGN KEY (slice_id, receipt_key_id)
        REFERENCES public.consignment_opening_slices (id, receipt_key_id) ON DELETE RESTRICT,
    CONSTRAINT c6_slice_use_receipt_fk FOREIGN KEY (receipt_source_id, receipt_key_id)
        REFERENCES public.consignment_cod_receipts (source_id, receipt_key_id) ON DELETE RESTRICT
);

-- 三条延迟校验（COMMIT 前）：重分类合计 = A、新发行合计 = U、最终用途合计 = G；
-- 付款 source 的额度 = U。任何一项不等整笔回滚，不留孤立 satisfied 或半笔收入。
CREATE FUNCTION public.c6_check_cod_receipt_balance() RETURNS trigger
LANGUAGE plpgsql SET search_path = pg_catalog
AS $function$
DECLARE
    receipt public.consignment_cod_receipts%ROWTYPE;
    source_amount bigint;
    reclassified numeric;
    issued numeric;
    transit_credit numeric;
    transit_debit numeric;
    transit_id uuid;
BEGIN
    SELECT * INTO receipt FROM public.consignment_cod_receipts WHERE source_id = NEW.source_id;
    SELECT source.amount INTO source_amount
    FROM public.settlement_funding_sources AS source
    WHERE source.id = receipt.source_id AND source.uid = receipt.uid
      AND source.kind = 'collected_payment';
    SELECT COALESCE(sum(slice.amount_to - slice.amount_from), 0) INTO reclassified
    FROM public.consignment_opening_slice_uses AS use
    JOIN public.consignment_opening_slices AS slice ON slice.id = use.slice_id
    WHERE use.receipt_source_id = receipt.source_id;
    SELECT COALESCE(sum(entry.amount), 0) INTO issued
    FROM public.settlement_funding_entries AS entry
    WHERE entry.source_id = receipt.source_id AND entry.kind = 'issue';
    SELECT allocation.id INTO transit_id
    FROM public.settlement_funding_allocations AS allocation
    WHERE allocation.uid = receipt.uid AND allocation.purpose = 'consignment_transit'
      AND allocation.lot_id IS NULL AND allocation.consignment_contract_id = receipt.contract_id;
    SELECT COALESCE(sum(entry.amount) FILTER (WHERE entry.credit_id = transit_id), 0),
           COALESCE(sum(entry.amount) FILTER (WHERE entry.debit_id = transit_id), 0)
    INTO transit_credit, transit_debit
    FROM public.settlement_funding_entries AS entry
    WHERE transit_id IS NOT NULL AND (entry.credit_id = transit_id OR entry.debit_id = transit_id);
    IF source_amount IS DISTINCT FROM receipt.new_issue
       OR reclassified <> receipt.opening_included
       OR issued <> receipt.new_issue
       OR transit_id IS NULL
       OR transit_credit <> receipt.gross
       OR transit_debit <> receipt.gross THEN
        RAISE EXCEPTION '实收分账必须满足 重分类合计=A、新发行合计=U、最终用途合计=G'
            USING ERRCODE = '23514', CONSTRAINT = 'c6_cod_receipt_balance';
    END IF;
    RETURN NULL;
END
$function$;
CREATE CONSTRAINT TRIGGER c6_cod_receipt_balance
AFTER INSERT ON public.consignment_cod_receipts
DEFERRABLE INITIALLY DEFERRED
FOR EACH ROW EXECUTE FUNCTION public.c6_check_cod_receipt_balance();

-- 费用事实：F>0 时 funded 恰一条 earned，全额退款恰一条 reversed；F=0 全无行（不占位）。
CREATE TABLE public.consignment_fee_facts (
    id uuid NOT NULL CONSTRAINT c6_fee_pk PRIMARY KEY,
    contract_id uuid NOT NULL,
    kind text NOT NULL,
    amount bigint NOT NULL,
    receipt_source_id uuid NOT NULL,
    fee_entry_id uuid NOT NULL CONSTRAINT c6_fee_entry_fk
        REFERENCES public.settlement_funding_entries(id) ON DELETE RESTRICT,
    earned_fact_id uuid,
    refund_obligation_id uuid,
    CONSTRAINT c6_fee_kind_uq UNIQUE (contract_id, kind),
    CONSTRAINT c6_fee_identity_uq UNIQUE (id, contract_id, amount),
    CONSTRAINT c6_fee_receipt_fk FOREIGN KEY (receipt_source_id, contract_id)
        REFERENCES public.consignment_cod_receipts (source_id, contract_id) ON DELETE RESTRICT,
    CONSTRAINT c6_fee_earned_fk FOREIGN KEY (earned_fact_id, contract_id, amount)
        REFERENCES public.consignment_fee_facts (id, contract_id, amount) ON DELETE RESTRICT,
    CONSTRAINT c6_fee_refund_fk FOREIGN KEY (refund_obligation_id, contract_id)
        REFERENCES public.settlement_obligations (id, contract_id) ON DELETE RESTRICT,
    CONSTRAINT c6_fee_id_ck CHECK (public.c4_valid_uuid(id)),
    CONSTRAINT c6_fee_amount_ck CHECK (amount > 0),
    CONSTRAINT c6_fee_shape_ck CHECK (
        (kind = 'earned' AND earned_fact_id IS NULL AND refund_obligation_id IS NULL)
        OR (kind = 'reversed' AND earned_fact_id IS NOT NULL AND refund_obligation_id IS NOT NULL)
    )
);

-- 本金结论：每 (合同, 载体义务, 原 delivery, 轮) 至多一个，付款本金与 RTS 本金互斥（同一行只有一种）。
CREATE TABLE public.consignment_principal_facts (
    id uuid NOT NULL CONSTRAINT c6_principal_pk PRIMARY KEY,
    contract_id uuid NOT NULL,
    carrier_obligation_id uuid NOT NULL,
    original_delivery_id uuid NOT NULL CONSTRAINT c6_principal_delivery_fk
        REFERENCES public.deliveries(id) ON DELETE RESTRICT,
    round integer NOT NULL,
    conclusion text NOT NULL,
    mode text NOT NULL,
    amount bigint NOT NULL,
    CONSTRAINT c6_principal_once_uq
        UNIQUE (contract_id, carrier_obligation_id, original_delivery_id, round),
    CONSTRAINT c6_principal_obligation_fk FOREIGN KEY (carrier_obligation_id, contract_id)
        REFERENCES public.settlement_obligations (id, contract_id) ON DELETE RESTRICT,
    CONSTRAINT c6_principal_round_fk FOREIGN KEY (contract_id, carrier_obligation_id, round, original_delivery_id)
        REFERENCES public.consignment_dispatch_rounds (contract_id, obligation_id, round, delivery_id)
        ON DELETE RESTRICT,
    CONSTRAINT c6_principal_id_ck CHECK (public.c4_valid_uuid(id)),
    CONSTRAINT c6_principal_conclusion_ck CHECK (conclusion IN ('payment_principal', 'rts_principal')),
    CONSTRAINT c6_principal_mode_ck CHECK (mode IN ('strict_cash', 'record_only')),
    CONSTRAINT c6_principal_amount_ck CHECK (amount = 1)
);

-- 现金退件的 UID 级 opening 阻断：最迟随现金 Take 的 write_started 同事务建立；
-- 只有经原资金消费（consignment_funding_returns）同事务才能解除。
CREATE TABLE public.consignment_cash_return_blocks (
    id uuid NOT NULL CONSTRAINT c6_block_pk PRIMARY KEY,
    uid text NOT NULL CONSTRAINT c6_block_account_fk
        REFERENCES public.settlement_funding_accounts(uid) ON DELETE RESTRICT,
    intake_id uuid NOT NULL CONSTRAINT c6_block_intake_fk
        REFERENCES public.consignment_return_intakes(id) ON DELETE RESTRICT,
    leg text NOT NULL,
    original_delivery_id uuid NOT NULL CONSTRAINT c6_block_delivery_fk
        REFERENCES public.deliveries(id) ON DELETE RESTRICT,
    amount bigint NOT NULL,
    original_mode text NOT NULL,
    state text NOT NULL DEFAULT 'open',
    opened_in_write_start uuid NOT NULL CONSTRAINT c6_block_start_fk
        REFERENCES public.mail_disposition_write_starts(work_id) ON DELETE RESTRICT,
    opened_at timestamptz NOT NULL DEFAULT transaction_timestamp(),
    cleared_by uuid,
    cleared_at timestamptz,
    CONSTRAINT c6_block_leg_uq UNIQUE (intake_id, leg),
    CONSTRAINT c6_block_id_ck CHECK (public.c4_valid_uuid(id)),
    CONSTRAINT c6_block_leg_ck CHECK (leg IN ('cash_refund', 'cash_payout', 'cash_principal')),
    CONSTRAINT c6_block_amount_ck CHECK (amount > 0),
    CONSTRAINT c6_block_mode_ck CHECK (original_mode IN ('strict_cash', 'record_only')),
    CONSTRAINT c6_block_state_ck CHECK (
        (state = 'open' AND cleared_by IS NULL AND cleared_at IS NULL)
        OR (state = 'cleared' AND cleared_by IS NOT NULL AND cleared_at IS NOT NULL)
    ),
    CONSTRAINT c6_block_time_ck CHECK (isfinite(opened_at))
);
CREATE INDEX c6_block_open_idx ON public.consignment_cash_return_blocks (uid) WHERE state = 'open';

-- 原资金消费：一笔 returned source 回原 UID / 合同 / 用途，金额等于原支出；每个旧 delivery 一次。
CREATE TABLE public.consignment_funding_returns (
    id uuid NOT NULL CONSTRAINT c6_funding_return_pk PRIMARY KEY,
    uid text NOT NULL,
    contract_id uuid NOT NULL,
    intake_id uuid NOT NULL,
    consumption_id uuid NOT NULL,
    leg text NOT NULL,
    source_id uuid NOT NULL,
    original_delivery_id uuid NOT NULL CONSTRAINT c6_funding_return_delivery_fk
        REFERENCES public.deliveries(id) ON DELETE RESTRICT,
    original_spent_entry_id uuid NOT NULL CONSTRAINT c6_funding_return_spent_fk
        REFERENCES public.settlement_funding_entries(id) ON DELETE RESTRICT,
    amount bigint NOT NULL,
    CONSTRAINT c6_funding_return_source_uq UNIQUE (source_id),
    CONSTRAINT c6_funding_return_consumption_uq UNIQUE (consumption_id),
    CONSTRAINT c6_funding_return_delivery_uq UNIQUE (original_delivery_id),
    CONSTRAINT c6_funding_return_leg_uq UNIQUE (intake_id, leg),
    CONSTRAINT c6_funding_return_identity_uq UNIQUE (id, intake_id, leg),
    CONSTRAINT c6_funding_return_consumption_fk FOREIGN KEY (consumption_id, intake_id, contract_id, leg)
        REFERENCES public.consignment_return_consumptions (id, intake_id, contract_id, leg)
        ON DELETE RESTRICT,
    CONSTRAINT c6_funding_return_source_fk FOREIGN KEY (uid, source_id)
        REFERENCES public.settlement_funding_sources (uid, id) ON DELETE RESTRICT,
    CONSTRAINT c6_funding_return_id_ck CHECK (public.c4_valid_uuid(id)),
    CONSTRAINT c6_funding_return_leg_ck CHECK (leg IN (
        'cash_refund', 'cash_payout', 'cash_principal')),
    CONSTRAINT c6_funding_return_amount_ck CHECK (amount > 0)
);
ALTER TABLE public.consignment_cash_return_blocks
    ADD CONSTRAINT c6_block_cleared_by_fk FOREIGN KEY (cleared_by, intake_id, leg)
        REFERENCES public.consignment_funding_returns (id, intake_id, leg) ON DELETE RESTRICT;

CREATE FUNCTION public.c6_guard_cash_block_transition() RETURNS trigger
LANGUAGE plpgsql SET search_path = pg_catalog
AS $function$
BEGIN
    -- 阻断只能 open -> cleared 一次，且清除时同事务必须写入对应的原资金消费；
    -- 只拿到 Take 证明、只消费邮件、仅有处罚事实都不能解除。
    IF OLD.state <> 'open' OR NEW.state <> 'cleared'
       OR ROW(NEW.id, NEW.uid, NEW.intake_id, NEW.leg, NEW.original_delivery_id, NEW.amount,
              NEW.original_mode, NEW.opened_in_write_start, NEW.opened_at)
          IS DISTINCT FROM
          ROW(OLD.id, OLD.uid, OLD.intake_id, OLD.leg, OLD.original_delivery_id, OLD.amount,
              OLD.original_mode, OLD.opened_in_write_start, OLD.opened_at)
       OR NOT EXISTS (
           SELECT 1 FROM public.consignment_funding_returns AS funding_return
           WHERE funding_return.id = NEW.cleared_by
             AND funding_return.intake_id = OLD.intake_id AND funding_return.leg = OLD.leg
             AND funding_return.uid = OLD.uid AND funding_return.amount = OLD.amount
             AND funding_return.original_delivery_id = OLD.original_delivery_id
             AND funding_return.xmin = pg_current_xact_id()::xid
       ) THEN
        RAISE EXCEPTION '现金退件阻断只能随同事务的原资金消费解除'
            USING ERRCODE = '23514', CONSTRAINT = 'c6_block_transition';
    END IF;
    RETURN NEW;
END
$function$;
CREATE TRIGGER c6_block_transition
BEFORE UPDATE ON public.consignment_cash_return_blocks
FOR EACH ROW EXECUTE FUNCTION public.c6_guard_cash_block_transition();

-- 同 UID 存在未核清的现金退件阻断时，不得建立 opening 来源（含零额建界与调整、结转）。
CREATE FUNCTION public.c6_reject_opening_during_cash_block() RETURNS trigger
LANGUAGE plpgsql SET search_path = pg_catalog
AS $function$
BEGIN
    IF EXISTS (
        SELECT 1 FROM public.consignment_cash_return_blocks AS block
        WHERE block.uid = NEW.uid AND block.state = 'open'
    ) THEN
        RAISE EXCEPTION '该 UID 有未核清的现金退件，不能建立 opening'
            USING ERRCODE = '23514', CONSTRAINT = 'c6_opening_blocked_by_cash_return';
    END IF;
    RETURN NEW;
END
$function$;
CREATE TRIGGER c6_opening_cash_block
BEFORE INSERT ON public.settlement_funding_sources
FOR EACH ROW WHEN (NEW.kind IN ('reconciliation', 'record_opening'))
EXECUTE FUNCTION public.c6_reject_opening_during_cash_block();

-- funded 投影：一份实收一个合同；F>0 恰一条 earned、F=0 零条（按冻结 F 判行数）。
CREATE TABLE public.consignment_funded_sales (
    contract_id uuid NOT NULL CONSTRAINT c6_funded_pk PRIMARY KEY
        CONSTRAINT c6_funded_sale_fk REFERENCES public.consignment_sales(contract_id) ON DELETE RESTRICT,
    uid text NOT NULL,
    payment_obligation_id uuid NOT NULL,
    receipt_source_id uuid NOT NULL,
    disposition text NOT NULL DEFAULT 'funded',
    version bigint NOT NULL DEFAULT 1,
    CONSTRAINT c6_funded_obligation_uq UNIQUE (payment_obligation_id),
    CONSTRAINT c6_funded_receipt_uq UNIQUE (receipt_source_id),
    CONSTRAINT c6_funded_receipt_fk FOREIGN KEY (receipt_source_id, contract_id)
        REFERENCES public.consignment_cod_receipts (source_id, contract_id) ON DELETE RESTRICT,
    CONSTRAINT c6_funded_disposition_ck CHECK (disposition IN (
        'funded', 'original_claimed', 'refund_converted')),
    CONSTRAINT c6_funded_version_ck CHECK (version BETWEEN 1 AND 9007199254740991)
);

CREATE FUNCTION public.c6_guard_funded_transition() RETURNS trigger
LANGUAGE plpgsql SET search_path = pg_catalog
AS $function$
BEGIN
    IF NEW.version <> OLD.version + 1
       OR ROW(NEW.contract_id, NEW.uid, NEW.payment_obligation_id, NEW.receipt_source_id)
          IS DISTINCT FROM
          ROW(OLD.contract_id, OLD.uid, OLD.payment_obligation_id, OLD.receipt_source_id)
       OR OLD.disposition <> 'funded'
       OR NEW.disposition NOT IN ('original_claimed', 'refund_converted') THEN
        RAISE EXCEPTION 'funded 投影只能前进一步且身份不可改'
            USING ERRCODE = '23514', CONSTRAINT = 'c6_funded_transition';
    END IF;
    RETURN NEW;
END
$function$;
CREATE TRIGGER c6_funded_transition
BEFORE UPDATE ON public.consignment_funded_sales
FOR EACH ROW EXECUTE FUNCTION public.c6_guard_funded_transition();

CREATE FUNCTION public.c6_check_funded_fee_rows() RETURNS trigger
LANGUAGE plpgsql SET search_path = pg_catalog
AS $function$
DECLARE
    frozen_fee bigint;
    earned integer;
BEGIN
    SELECT sale.fee INTO frozen_fee
    FROM public.consignment_sales AS sale WHERE sale.contract_id = NEW.contract_id;
    SELECT count(*) INTO earned
    FROM public.consignment_fee_facts AS fact
    WHERE fact.contract_id = NEW.contract_id AND fact.kind = 'earned' AND fact.amount = frozen_fee;
    IF earned <> (CASE WHEN frozen_fee > 0 THEN 1 ELSE 0 END)
       OR EXISTS (SELECT 1 FROM public.consignment_fee_facts AS fact
                  WHERE fact.contract_id = NEW.contract_id AND fact.amount <> frozen_fee) THEN
        RAISE EXCEPTION 'funded 的手续费行数必须与冻结 F 一致（F>0 恰一条 earned，F=0 零条）'
            USING ERRCODE = '23514', CONSTRAINT = 'c6_funded_fee_rows';
    END IF;
    RETURN NULL;
END
$function$;
CREATE CONSTRAINT TRIGGER c6_funded_fee_rows
AFTER INSERT ON public.consignment_funded_sales
DEFERRABLE INITIALLY DEFERRED
FOR EACH ROW EXECUTE FUNCTION public.c6_check_funded_fee_rows();

-- ⑩ Sale 的资金边界冻结（R5-C9）：最近一次 opening 来源（record_only 无现金 opening 时为空）与账户版本，
-- 让 certify_cod 能复验“原 Send 严格晚于原可认证开户边界”。合同表只追加，故只能随新行写入；
-- 生产在 000136 之前不可能有 Sale 行（购买能力恒假），SET NOT NULL 在非空表上失败即说明环境不符。
ALTER TABLE public.consignment_sales
    ADD COLUMN funding_boundary_source_id uuid CONSTRAINT c6_sale_boundary_source_fk
        REFERENCES public.settlement_funding_sources(id) ON DELETE RESTRICT,
    ADD COLUMN funding_account_version bigint;
ALTER TABLE public.consignment_sales
    ALTER COLUMN funding_account_version SET NOT NULL,
    ADD CONSTRAINT c6_sale_account_version_ck CHECK (funding_account_version >= 0);

-- ⑪ 命令账本：新增操作、目标种类、结果码与回执形状（回执校验函数整函数替换，旧分支原样保留）。
CREATE FUNCTION public.c6_valid_json_amount(value jsonb) RETURNS boolean
LANGUAGE sql IMMUTABLE PARALLEL SAFE SET search_path = pg_catalog
AS $function$
    SELECT CASE
        WHEN jsonb_typeof(value) = 'number'
             AND value::text COLLATE "C" ~ '^(0|[1-9][0-9]{0,15})$'
            THEN (value::text)::bigint <= 9007199254740991
        ELSE false
    END
$function$;

CREATE FUNCTION public.c6_valid_json_positive(value jsonb) RETURNS boolean
LANGUAGE sql IMMUTABLE PARALLEL SAFE SET search_path = pg_catalog
AS $function$
    SELECT CASE
        WHEN public.c6_valid_json_amount(value) THEN (value::text)::bigint >= 1
        ELSE false
    END
$function$;

-- 实收三元组：毛额 G 为正，G = A + U，0 <= A <= G。
CREATE FUNCTION public.c6_valid_json_split(gross jsonb, included jsonb, issued jsonb)
RETURNS boolean
LANGUAGE sql IMMUTABLE PARALLEL SAFE SET search_path = pg_catalog
AS $function$
    SELECT CASE
        WHEN public.c6_valid_json_positive(gross)
             AND public.c6_valid_json_amount(included)
             AND public.c6_valid_json_amount(issued)
            THEN (gross::text)::bigint = (included::text)::bigint + (issued::text)::bigint
        ELSE false
    END
$function$;

ALTER TABLE public.consignment_commands
    DROP CONSTRAINT c4_command_typed_target_ck;
ALTER TABLE public.consignment_commands
    ADD CONSTRAINT c4_command_typed_target_ck CHECK ((
        CASE schema_version
            WHEN 1 THEN target_kind IS NULL AND target_id IS NULL
                AND target_bot_uid IS NULL AND target_world_id IS NULL
                AND target_external_mid IS NULL AND target_season_id IS NULL
                AND target_calendar_version IS NULL
            WHEN 2 THEN target_kind IN (
                'listing', 'reservation', 'quarantine', 'mail_key',
                'final_decision', 'original_attempt', 'season',
                'dispatch_round', 'dispatch_attempt', 'return_intake', 'obligation',
                'receipt_key', 'buyer_cycle')
                AND CASE target_kind
                    WHEN 'mail_key' THEN target_id IS NULL
                        AND target_bot_uid COLLATE "C" ~ '^[1-9][0-9]{0,31}$'
                        AND target_world_id IN ('main', 'isekai')
                        AND target_external_mid COLLATE "C" ~ '^[1-9][0-9]{0,31}$'
                        AND target_season_id IS NULL AND target_calendar_version IS NULL
                    WHEN 'season' THEN target_id IS NULL AND target_bot_uid IS NULL
                        AND target_world_id IS NULL AND target_external_mid IS NULL
                        AND public.consignment_valid_text(target_season_id, 128)
                        AND public.c4_valid_digest(target_calendar_version)
                    ELSE public.c4_valid_uuid(target_id)
                        AND target_bot_uid IS NULL AND target_world_id IS NULL
                        AND target_external_mid IS NULL AND target_season_id IS NULL
                        AND target_calendar_version IS NULL
                END
        END
    ) IS TRUE);

-- 成功回执必须与同版本事件同事务：新增 purchased。
DROP TRIGGER consignment_command_version_event ON public.consignment_commands;
CREATE CONSTRAINT TRIGGER consignment_command_version_event
AFTER INSERT ON public.consignment_commands DEFERRABLE INITIALLY DEFERRED
FOR EACH ROW
WHEN (NEW.result_status < 400 AND NEW.result_body->>'disposition' IN
    ('registered', 'repriced', 'closed', 'published', 'rejected', 'expired',
     'reservation_issued', 'hold_set', 'hold_released', 'purchased'))
EXECUTE FUNCTION public.consignment_check_command_event();

-- ⑯ acquire_return 不再恒拒：终局处置或隔离解除为 acquire_return 时，同事务必须已写入对应 K 与决定的
-- return_intake（延迟约束，COMMIT 前判定）；没有 intake 的 acquire_return 成功行仍失败关闭。
-- 已识别寄售来源且 RTS 可信时，首次决定与终局处置同为 acquire_return（不经隔离）。
ALTER TABLE public.mail_initial_decisions
    DROP CONSTRAINT c4_initial_decision_kind_ck,
    ADD CONSTRAINT c4_initial_decision_kind_ck CHECK (kind IN (
        'accepted', 'return_decided', 'archived_empty', 'quarantined', 'acquire_return'));
DROP TRIGGER c4_final_acquire_return_intake ON public.mail_final_dispositions;
DROP TRIGGER c4_release_acquire_return_intake ON public.mail_quarantine_releases;

CREATE CONSTRAINT TRIGGER c4_final_acquire_return_intake
AFTER INSERT ON public.mail_final_dispositions
DEFERRABLE INITIALLY DEFERRED
FOR EACH ROW EXECUTE FUNCTION public.c4_reject_acquire_return_without_intake();
CREATE CONSTRAINT TRIGGER c4_release_acquire_return_intake
AFTER INSERT ON public.mail_quarantine_releases
DEFERRABLE INITIALLY DEFERRED
FOR EACH ROW EXECUTE FUNCTION public.c4_reject_acquire_return_without_intake();

-- ⑭ 事实表只追加（handoff_proofs 的触发器已在其定义处建立）；可变投影表不在此列，由逐列授权与迁移守卫保护。
DO $block$
DECLARE
    table_name text;
BEGIN
    FOREACH table_name IN ARRAY ARRAY[
        'consignment_dispatch_rounds',
        'consignment_dispatch_attempts',
        'consignment_dispatch_evidence',
        'consignment_return_intakes',
        'consignment_return_conflicts',
        'consignment_return_consumptions',
        'consignment_return_facts',
        'consignment_return_fact_verdicts',
        'consignment_refusals',
        'consignment_sanction_members',
        'consignment_work_closures',
        'consignment_cod_receipts',
        'consignment_opening_slices',
        'consignment_opening_slice_uses',
        'consignment_fee_facts',
        'consignment_principal_facts',
        'consignment_funding_returns'
    ] LOOP
        EXECUTE format(
            'CREATE TRIGGER %I BEFORE UPDATE OR DELETE ON public.%I
             FOR EACH ROW EXECUTE FUNCTION public.consignment_reject_fact_mutation()',
            table_name || '_append_only', table_name
        );
        EXECUTE format(
            'CREATE TRIGGER %I BEFORE TRUNCATE ON public.%I
             FOR EACH STATEMENT EXECUTE FUNCTION public.consignment_reject_fact_mutation()',
            table_name || '_no_truncate', table_name
        );
    END LOOP;
END
$block$;

-- ⑮ 运行账号授权入口：继承 000135 的全部授权，再对新表收紧并重授。事实表仅 SELECT、INSERT；
-- 五张可变投影表另有逐列 UPDATE（只含状态与版本列，身份列不可改）。
ALTER FUNCTION public.apply_auction_runtime_privileges()
    RENAME TO apply_auction_runtime_privileges_000135;

CREATE FUNCTION public.apply_auction_runtime_privileges()
RETURNS void
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = pg_catalog, public
AS $function$
DECLARE
    function_owner oid;
    grantee record;
BEGIN
    SELECT procedure.proowner INTO function_owner
    FROM pg_catalog.pg_proc AS procedure
    WHERE procedure.oid =
        'public.apply_auction_runtime_privileges()'::pg_catalog.regprocedure;
    IF function_owner IS NULL OR function_owner <> current_user::regrole::oid THEN
        RAISE EXCEPTION '运行时权限入口必须由当前迁移 owner 拥有'
            USING ERRCODE = '42501';
    END IF;

    -- pg_restore --no-privileges 会把函数 ACL 还原为默认 PUBLIC EXECUTE；每次入口执行都重新收口。
    REVOKE ALL ON FUNCTION public.apply_auction_runtime_privileges() FROM PUBLIC;
    REVOKE ALL ON FUNCTION public.apply_auction_runtime_privileges_000135() FROM PUBLIC;
    FOR grantee IN
        SELECT role.rolname FROM pg_catalog.pg_roles AS role WHERE role.oid <> function_owner
    LOOP
        EXECUTE format(
            'REVOKE ALL ON FUNCTION public.apply_auction_runtime_privileges() FROM %I',
            grantee.rolname
        );
        EXECUTE format(
            'REVOKE ALL ON FUNCTION public.apply_auction_runtime_privileges_000135() FROM %I',
            grantee.rolname
        );
    END LOOP;

    PERFORM public.apply_auction_runtime_privileges_000135();

    REVOKE ALL ON TABLE
        public.consignment_handoff_proofs,
        public.consignment_dispatch_rounds,
        public.consignment_dispatch_attempts,
        public.consignment_dispatch_evidence,
        public.consignment_return_intakes,
        public.consignment_return_conflicts,
        public.consignment_return_consumptions,
        public.consignment_return_facts,
        public.consignment_return_fact_verdicts,
        public.consignment_refusals,
        public.consignment_sanction_members,
        public.consignment_work_closures,
        public.consignment_cod_receipts,
        public.consignment_opening_slices,
        public.consignment_opening_slice_uses,
        public.consignment_fee_facts,
        public.consignment_principal_facts,
        public.consignment_funding_returns,
        public.consignment_refusal_cycles,
        public.consignment_sanctions,
        public.consignment_account_work,
        public.consignment_cash_return_blocks,
        public.consignment_funded_sales
    FROM auction_runtime;
    GRANT SELECT, INSERT ON TABLE
        public.consignment_handoff_proofs,
        public.consignment_dispatch_rounds,
        public.consignment_dispatch_attempts,
        public.consignment_dispatch_evidence,
        public.consignment_return_intakes,
        public.consignment_return_conflicts,
        public.consignment_return_consumptions,
        public.consignment_return_facts,
        public.consignment_return_fact_verdicts,
        public.consignment_refusals,
        public.consignment_sanction_members,
        public.consignment_work_closures,
        public.consignment_cod_receipts,
        public.consignment_opening_slices,
        public.consignment_opening_slice_uses,
        public.consignment_fee_facts,
        public.consignment_principal_facts,
        public.consignment_funding_returns,
        public.consignment_refusal_cycles,
        public.consignment_sanctions,
        public.consignment_account_work,
        public.consignment_cash_return_blocks,
        public.consignment_funded_sales
    TO auction_runtime;
    GRANT UPDATE (state, closed_at, close_reason)
        ON TABLE public.consignment_refusal_cycles TO auction_runtime;
    GRANT UPDATE (state, version) ON TABLE public.consignment_sanctions TO auction_runtime;
    GRANT UPDATE (state, version) ON TABLE public.consignment_account_work TO auction_runtime;
    GRANT UPDATE (state, cleared_by, cleared_at)
        ON TABLE public.consignment_cash_return_blocks TO auction_runtime;
    GRANT UPDATE (disposition, version) ON TABLE public.consignment_funded_sales TO auction_runtime;

    REVOKE ALL ON FUNCTION public.apply_auction_runtime_privileges() FROM PUBLIC;
    REVOKE ALL ON FUNCTION public.apply_auction_runtime_privileges_000135() FROM PUBLIC;
    FOR grantee IN
        SELECT role.rolname FROM pg_catalog.pg_roles AS role WHERE role.oid <> function_owner
    LOOP
        EXECUTE format(
            'REVOKE ALL ON FUNCTION public.apply_auction_runtime_privileges() FROM %I',
            grantee.rolname
        );
        EXECUTE format(
            'REVOKE ALL ON FUNCTION public.apply_auction_runtime_privileges_000135() FROM %I',
            grantee.rolname
        );
    END LOOP;
END
$function$;

REVOKE ALL ON FUNCTION public.apply_auction_runtime_privileges() FROM PUBLIC, auction_runtime;
SELECT public.apply_auction_runtime_privileges();

INSERT INTO public.schema_migration_compatibility (version, level)
VALUES (136, 'breaking');
