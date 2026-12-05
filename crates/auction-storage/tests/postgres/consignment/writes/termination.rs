//! 强制终止优先序、真实证据、碰撞差集。

use auction_application::admin::{
    RECOVERY_BUYER_BLACKLIST_ACTOR, RECOVERY_BUYER_BLACKLIST_PUBLIC_REASON,
    RecoveryBuyerBlacklistCommand, RecoveryBuyerBlacklister,
};
use auction_application::consignment::{
    AutoCloseEvidence, ConsignmentError, ListingAutoCloseEffect,
    ListingBusinessRejection as Rejection, ListingCommandOutcome, ListingCommandRejection,
    ListingCommandStore, ListingPriceDisposition, ResolveListingService, StoredListingDecision,
};
use auction_domain::consignment::{ListingMode, ListingReason, ListingVersion};
use auction_domain::{CommandId, LotId, SettlementId};
use auction_time::Timestamp;
use uuid::Uuid;

use super::fixture::{
    Fixture, OTHER, SELLER, apply, auto, digest, expire_listing, gear, new_id,
    new_internal_command_id, observation, reprice, withdraw,
};

#[tokio::test]
async fn postgres_auto_close_rechecks_evidence_then_records_collision_set_and_one_version() {
    let f = Fixture::new().await;
    let g = gear("main", "451");
    let listing_id = new_id();
    f.registered(listing_id, &g, SELLER, ListingMode::Direct).await;
    let first_id = new_internal_command_id();
    let first_lot = new_id();
    let close = auto(
        first_id,
        listing_id,
        AutoCloseEvidence::AuctionLotCreated(LotId::from_uuid(first_lot)),
    );
    let before = f.persisted().await;
    assert_eq!(
        f.store.auto_close(close).await.unwrap().into_result(),
        Err(ConsignmentError::ConditionNotMet)
    );
    assert!(f.persisted().await == before, "相关持久事实须保持一致");

    f.lot_with_id("000451", 1, first_lot).await;
    let second_lot = f.lot("451", 2).await;
    let accepted = f.store.auto_close(close).await.unwrap().into_result().unwrap();
    assert!(
        matches!(accepted, ListingAutoCloseEffect::Terminated(projection) if projection.reason == Some(ListingReason::AuctionLotCreated))
    );
    assert!(f.retired(listing_id).await);
    let conflicts = || async {
        sqlx::query_as::<_, (Uuid, Uuid)>(
            "SELECT lot_id,command_id FROM public.consignment_listing_auction_conflicts
             WHERE listing_id=$1 ORDER BY lot_id",
        )
        .bind(listing_id)
        .fetch_all(f.pool())
        .await
        .unwrap()
    };
    let mut expected = [(first_lot, first_id), (second_lot, first_id)];
    expected.sort_unstable();
    assert_eq!(conflicts().await, expected);
    assert_eq!(
        f.state(listing_id).await,
        ("closed".into(), 2, Some("auction_lot_created".into()), false)
    );
    assert_eq!(
        f.store.auto_close(close).await.unwrap(),
        ListingCommandOutcome::Replayed(StoredListingDecision::Accepted(accepted))
    );
    let conflict = auto(
        first_id,
        listing_id,
        AutoCloseEvidence::AuctionLotCreated(LotId::from_uuid(second_lot)),
    );
    assert_eq!(
        f.store.auto_close(conflict).await.unwrap().into_result(),
        Err(ConsignmentError::CommandIdConflict)
    );

    let observed = f.lot("0000451", 3).await;
    let unseen = f.lot("00000451", 4).await;
    let append_id = new_internal_command_id();
    let append = auto(
        append_id,
        listing_id,
        AutoCloseEvidence::AuctionLotCreated(LotId::from_uuid(observed)),
    );
    assert_eq!(
        f.store.auto_close(append).await.unwrap().into_result(),
        Ok(ListingAutoCloseEffect::ConflictsRecorded)
    );
    assert_eq!(
        f.store.auto_close(append).await.unwrap(),
        ListingCommandOutcome::Replayed(StoredListingDecision::Accepted(
            ListingAutoCloseEffect::ConflictsRecorded
        ))
    );
    let mut expected = expected.to_vec();
    expected.push((observed, append_id));
    expected.sort_unstable();
    assert_eq!(conflicts().await, expected);
    assert!(!conflicts().await.iter().any(|(lot_id, _)| *lot_id == unseen));
    assert_eq!(f.state(listing_id).await.1, 2);
    assert_eq!(
        f.store.auto_close(close).await.unwrap(),
        ListingCommandOutcome::Replayed(StoredListingDecision::Accepted(accepted))
    );
    let associated = auto(
        new_internal_command_id(),
        listing_id,
        AutoCloseEvidence::AuctionLotCreated(LotId::from_uuid(second_lot)),
    );
    assert_eq!(
        f.store.auto_close(associated).await.unwrap().into_result(),
        Ok(ListingAutoCloseEffect::Unchanged)
    );
}

#[tokio::test]
async fn postgres_forced_closure_reason_precedence_and_ownership_are_atomic() {
    let f = Fixture::new().await;
    let mut listings = Vec::new();
    for (eid, seller) in [("452", SELLER), ("453", SELLER), ("454", OTHER), ("455", OTHER)] {
        let listing_id = new_id();
        f.registered(listing_id, &gear("main", eid), seller, ListingMode::Direct).await;
        expire_listing(&f, listing_id).await;
        listings.push(listing_id);
    }
    let collision = f.lot("000452", 1).await;
    let fact = f.set_blacklist(SELLER).await;
    // 解禁后的新增历史仍关闭旧挂单。
    sqlx::query("UPDATE public.users SET status='active' WHERE id=$1")
        .bind(SELLER)
        .execute(f.owner.postgres_pool())
        .await
        .unwrap();
    for ((listing_id, seller, reason, state), stop) in [
        ((listings[0], SELLER, "auction_lot_created", "closed"), true),
        ((listings[1], SELLER, "seller_ineligible", "closed"), true),
        ((listings[2], OTHER, "service_disabled", "closed"), true),
        ((listings[3], OTHER, "lookup_deadline", "expired"), false),
    ] {
        sqlx::query(
            "UPDATE public.consignment_lookup_control SET admitting=NOT $1, enabled_epoch=CASE WHEN $1 THEN 2 ELSE 1 END",
        ).bind(stop).execute(f.pool()).await.unwrap();
        let cmd_id = new_id();
        let wrong_seller = if seller == SELLER { OTHER } else { SELLER };
        assert_eq!(
            f.store
                .reprice(reprice(new_id(), listing_id, wrong_seller, 1, 900))
                .await
                .unwrap()
                .into_result(),
            Err(Rejection::ListingNotFound.into())
        );
        assert_eq!(f.state(listing_id).await.1, 1);
        let cmd = reprice(cmd_id, listing_id, seller, 2, 900);
        assert_eq!(
            f.store.reprice(cmd.clone()).await.unwrap().into_result(),
            Err(Rejection::ListingNotActive.into())
        );
        assert_eq!(f.state(listing_id).await, (state.into(), 2, Some(reason.into()), false));
        assert!(f.retired(listing_id).await);
        let audit = f.audit(cmd_id).await;
        assert_eq!(audit.len(), 2);
        assert!(audit.iter().any(|(actor, _, result)| actor == "system" && result == "success"));
        assert!(audit.contains(&(
            "public_user".into(),
            "consignment.reprice".into(),
            "rejected".into()
        )));
        assert_eq!(
            f.store.reprice(cmd).await.unwrap(),
            ListingCommandOutcome::Replayed(StoredListingDecision::Rejected(
                Rejection::ListingNotActive
            ))
        );
    }
    let coupled: Uuid = sqlx::query_scalar(
        "SELECT lot_id FROM public.consignment_listing_auction_conflicts WHERE listing_id=$1",
    )
    .bind(listings[0])
    .fetch_one(f.pool())
    .await
    .unwrap();
    assert_eq!(coupled, collision);
    let terminal =
        auto(new_internal_command_id(), listings[1], AutoCloseEvidence::SellerIneligible(fact));
    assert_eq!(
        f.store.auto_close(terminal).await.unwrap().into_result(),
        Ok(ListingAutoCloseEffect::Unchanged)
    );
}

#[tokio::test]
async fn postgres_auto_close_competes_with_withdraw_and_matches_frozen_deadline() {
    let f = Fixture::new().await;
    let listing_id = new_id();
    f.registered(listing_id, &gear("main", "458"), SELLER, ListingMode::Consigned).await;
    let frozen = expire_listing(&f, listing_id).await;
    let wrong =
        auto(new_internal_command_id(), listing_id, AutoCloseEvidence::DisplayExpired(frozen));
    assert_eq!(
        f.store.auto_close(wrong).await.unwrap().into_result(),
        Err(ConsignmentError::ConditionNotMet)
    );
    let right =
        auto(new_internal_command_id(), listing_id, AutoCloseEvidence::LookupDeadline(frozen));
    let cancel = withdraw(new_id(), listing_id, SELLER, 1);
    let blocker = f.block_control().await;
    let (a, b, ()) = tokio::join!(
        f.store.auto_close(right),
        f.store.withdraw(cancel),
        f.release_when_waiting(blocker, 2),
    );
    let effect = a.unwrap().into_result().unwrap();
    assert!(
        effect == ListingAutoCloseEffect::Unchanged
            || matches!(effect, ListingAutoCloseEffect::Terminated(projection) if projection.reason == Some(ListingReason::LookupDeadline))
    );
    let error = b.unwrap().into_result().unwrap_err();
    assert!(matches!(
        error,
        ConsignmentError::Business(Rejection::ListingNotActive | Rejection::StaleVersion)
    ));
    assert_eq!(
        f.state(listing_id).await,
        ("expired".into(), 2, Some("lookup_deadline".into()), false)
    );
    assert!(f.retired(listing_id).await);
}

#[tokio::test]
async fn postgres_lookup_cannot_publish_over_collision_or_disabled_epoch() {
    let f = Fixture::new().await;
    for (eid, reason) in
        [("459", ListingReason::AuctionLotCreated), ("460", ListingReason::ServiceDisabled)]
    {
        let listing_id = new_id();
        let equipment = gear("main", eid);
        let work_id = f.registered(listing_id, &equipment, SELLER, ListingMode::Direct).await;
        let fence = f.grant(listing_id, work_id, 1, 30).await;
        let (evidence, lot_id) = if reason == ListingReason::AuctionLotCreated {
            // 多项强制事实同时成立，碰撞仍优先。
            let lot_id = f.lot(eid, 1).await;
            expire_listing(&f, listing_id).await;
            (AutoCloseEvidence::AuctionLotCreated(LotId::from_uuid(lot_id)), Some(lot_id))
        } else {
            sqlx::query(
                "UPDATE public.consignment_lookup_control SET admitting=false, enabled_epoch=2",
            )
            .execute(f.pool())
            .await
            .unwrap();
            (AutoCloseEvidence::ServiceDisabled(2), None)
        };
        let cmd = new_internal_command_id();
        let input =
            || apply(cmd, fence, observation(&equipment, &f.key, "FakeWriteSeller", true), 1);
        assert_eq!(
            f.store.apply_lookup(input()).await.unwrap(),
            ListingCommandOutcome::Rejected(ListingCommandRejection::Recorded(
                Rejection::ListingNotActive
            ))
        );
        assert_eq!(
            f.state(listing_id).await,
            ("closed".into(), 2, Some(reason.as_str().into()), false)
        );
        assert!(f.retired(listing_id).await);
        assert_eq!(
            f.store.apply_lookup(input()).await.unwrap(),
            ListingCommandOutcome::Replayed(StoredListingDecision::Rejected(
                Rejection::ListingNotActive
            ))
        );

        let (system_id, _) = ResolveListingService::forced_close_identity(
            listing_id,
            ListingVersion::FIRST,
            reason,
            Some(evidence),
            CommandId::from_uuid(cmd),
        );
        assert_ne!(system_id.as_uuid(), cmd);
        let mut reader = f.owner.postgres_pool().acquire().await.unwrap();
        let persisted: (Uuid, String, String, String, i16, String) = sqlx::query_as(
            "SELECT e.command_id, e.actor_kind, c.actor_kind, c.operation, c.result_status, c.result_code
             FROM public.consignment_events e JOIN public.consignment_commands c USING (command_id)
             WHERE e.listing_id=$1 AND e.state_version=2",
        ).bind(listing_id).fetch_one(&mut *reader).await.unwrap();
        assert_eq!(
            persisted,
            (
                system_id.as_uuid(),
                "system".into(),
                "system".into(),
                "auto_close".into(),
                200,
                "ok".into()
            )
        );
        let worker: (String, i16, String, serde_json::Value) = sqlx::query_as(
            "SELECT actor_kind, result_status, result_code, result_body
             FROM public.consignment_commands WHERE command_id=$1",
        )
        .bind(cmd)
        .fetch_one(&mut *reader)
        .await
        .unwrap();
        assert_eq!(
            (worker.0.as_str(), worker.1, worker.2.as_str()),
            ("worker", 409, "listing_not_active")
        );
        assert_eq!(
            worker.3,
            serde_json::json!({
                "command_id": cmd, "operation": "apply_lookup", "listing_id": listing_id,
                "disposition": "rejected", "listing_version": null, "state": null, "price": null
            })
        );
        let work_released: bool = sqlx::query_scalar(
            "SELECT w.state='done' AND w.completed_at IS NOT NULL
                AND num_nonnulls(w.token,w.lease_until,w.next_attempt_at,c.holder_work_id)=0
             FROM public.consignment_lookup_work w CROSS JOIN public.consignment_lookup_control c WHERE w.id=$1",
        ).bind(work_id).fetch_one(&mut *reader).await.unwrap();
        assert!(work_released);
        let conflicts: Vec<(Uuid, Uuid)> = sqlx::query_as(
            "SELECT lot_id, command_id FROM public.consignment_listing_auction_conflicts WHERE listing_id=$1",
        ).bind(listing_id).fetch_all(&mut *reader).await.unwrap();
        assert_eq!(conflicts, lot_id.map(|lot_id| (lot_id, system_id.as_uuid())).as_slice());
        let audit: Vec<(String, String, String, Option<String>)> = sqlx::query_as(
            "SELECT actor_type, action, result, request_id FROM public.audit_records
             WHERE entity_type='consignment_listing' AND entity_id=$1 AND action IN ('consignment.auto_close','consignment.apply_lookup')
             ORDER BY action"
        ).bind(listing_id.to_string()).fetch_all(&mut *reader).await.unwrap();
        assert_eq!(
            audit,
            [
                ("worker".into(), "consignment.apply_lookup".into(), "rejected".into(), None),
                ("system".into(), "consignment.auto_close".into(), "success".into(), None),
            ]
        );
    }
}

#[tokio::test]
async fn postgres_forced_close_commits_after_many_player_v4_commands() {
    let f = Fixture::new().await;
    let listing_id = new_id();
    let equipment = gear("main", "469");
    let work_id = f.registered(listing_id, &equipment, SELLER, ListingMode::Direct).await;
    for _ in 0..64 {
        let receipt = f
            .store
            .reprice(reprice(new_id(), listing_id, SELLER, 1, 101))
            .await
            .unwrap()
            .into_result()
            .unwrap();
        assert_eq!(receipt.disposition, ListingPriceDisposition::Unchanged);
    }
    let player_commands: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM public.consignment_commands
         WHERE listing_id=$1 AND actor_kind='public_user' AND pg_catalog.uuid_extract_version(command_id)=4",
    ).bind(listing_id).fetch_one(f.pool()).await.unwrap();
    assert_eq!(player_commands, 65);

    let fence = f.grant(listing_id, work_id, 1, 30).await;
    let lot_id = f.lot(equipment.external_equipment_id(), 1).await;
    let command = apply(
        new_internal_command_id(),
        fence,
        observation(&equipment, &f.key, "FakeWriteSeller", true),
        1,
    );
    assert_eq!(
        f.store.apply_lookup(command).await.unwrap(),
        ListingCommandOutcome::Rejected(ListingCommandRejection::Recorded(
            Rejection::ListingNotActive
        ))
    );
    assert_eq!(
        f.state(listing_id).await,
        ("closed".into(), 2, Some("auction_lot_created".into()), false)
    );
    assert!(f.retired(listing_id).await);
    let system_fact: (i16, Uuid) = sqlx::query_as(
        "SELECT pg_catalog.uuid_extract_version(c.command_id), x.lot_id
         FROM public.consignment_commands c JOIN public.consignment_events e USING (command_id)
         JOIN public.consignment_listing_auction_conflicts x USING (command_id)
         WHERE c.listing_id=$1 AND c.actor_kind='system' AND c.operation='auto_close'
           AND e.event_kind='closed'",
    )
    .bind(listing_id)
    .fetch_one(f.pool())
    .await
    .unwrap();
    assert_eq!(system_fact, (5, lot_id));
}

#[tokio::test]
async fn postgres_auto_close_revalidates_stale_epoch_and_seller_history_evidence() {
    let f = Fixture::new().await;
    let seller_listing = new_id();
    let old_epoch_listing = new_id();
    f.registered(seller_listing, &gear("main", "469"), SELLER, ListingMode::Direct).await;
    f.registered(old_epoch_listing, &gear("isekai", "469"), OTHER, ListingMode::Consigned).await;
    let fact = f.set_blacklist(SELLER).await;
    sqlx::query("UPDATE public.users SET status='active' WHERE id=$1")
        .bind(SELLER)
        .execute(f.owner.postgres_pool())
        .await
        .unwrap();
    let unknown_id = new_internal_command_id();
    let wrong_fact =
        auto(unknown_id, seller_listing, AutoCloseEvidence::SellerIneligible(new_id()));
    assert_eq!(
        f.store.auto_close(wrong_fact).await.unwrap().into_result(),
        Err(ConsignmentError::ConditionNotMet)
    );
    assert_eq!(f.command_count(unknown_id).await, 0);
    let blacklist =
        auto(new_internal_command_id(), seller_listing, AutoCloseEvidence::SellerIneligible(fact));
    assert!(matches!(f.store.auto_close(blacklist).await.unwrap().into_result(),
        Ok(ListingAutoCloseEffect::Terminated(snapshot)) if snapshot.reason == Some(ListingReason::SellerIneligible)));
    assert!(f.retired(seller_listing).await);

    // 夹具直接推进单例到重开后的代次，仅验证写侧仍能识别上一代挂单。
    sqlx::query("UPDATE public.consignment_lookup_control SET admitting=true, enabled_epoch=2")
        .execute(f.pool())
        .await
        .unwrap();
    let wrong_epoch =
        auto(new_internal_command_id(), old_epoch_listing, AutoCloseEvidence::ServiceDisabled(1));
    assert_eq!(
        f.store.auto_close(wrong_epoch).await.unwrap().into_result(),
        Err(ConsignmentError::ConditionNotMet)
    );
    let right_epoch =
        auto(new_internal_command_id(), old_epoch_listing, AutoCloseEvidence::ServiceDisabled(2));
    assert!(matches!(f.store.auto_close(right_epoch).await.unwrap().into_result(),
        Ok(ListingAutoCloseEffect::Terminated(snapshot)) if snapshot.reason == Some(ListingReason::ServiceDisabled)));
    assert!(f.retired(old_epoch_listing).await);
    let current = new_id();
    f.registered(current, &gear("isekai", "469"), OTHER, ListingMode::Consigned).await;
    let current_epoch =
        auto(new_internal_command_id(), current, AutoCloseEvidence::ServiceDisabled(2));
    assert_eq!(
        f.store.auto_close(current_epoch).await.unwrap().into_result(),
        Err(ConsignmentError::ConditionNotMet)
    );
    assert_eq!(f.state(current).await.1, 1);
}

#[tokio::test]
async fn postgres_auto_close_uses_registration_blacklist_baseline_not_business_time() {
    let f = Fixture::new().await;
    let pool = f.owner.postgres_pool();
    let old_fact = new_id();
    let other_seller_fact = new_id();
    // 先提交的卖家事实故意用比登记更晚的业务时刻，不能因此成为本单清退证据。
    for (fact, seller) in [(old_fact, SELLER), (other_seller_fact, OTHER)] {
        sqlx::query(
            "INSERT INTO public.user_blacklist_history (id,user_id,public_reason,actor,blacklisted_at)
             VALUES ($1,$2,'测试历史','fake-audit',statement_timestamp() + interval '1 day')",
        )
        .bind(fact).bind(seller).execute(pool).await.unwrap();
    }
    let listing_id = new_id();
    let work_id =
        f.registered(listing_id, &gear("main", "470"), SELLER, ListingMode::Consigned).await;
    let (count, ids, registered_at): (i64, Vec<Uuid>, Timestamp) = sqlx::query_as(
        "SELECT blacklist_count_at_register,blacklist_baseline_ids,created_at
         FROM public.consignment_listings WHERE id=$1",
    )
    .bind(listing_id)
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!((count, ids), (1, vec![old_fact]));

    let occurred_at: Timestamp =
        sqlx::query_scalar("SELECT updated_at FROM public.users WHERE id=$1")
            .bind(SELLER)
            .fetch_one(pool)
            .await
            .unwrap();
    assert!(occurred_at < registered_at);
    let recovery_id = new_id();
    f.store
        .ensure_buyer_blacklisted(RecoveryBuyerBlacklistCommand {
            command_id: recovery_id,
            request_hash: digest(&[recovery_id.as_bytes()]),
            recovery_id: SettlementId::from_uuid(recovery_id),
            action_id: SettlementId::from_uuid(new_id()),
            buyer_user_id: SELLER,
            public_reason: RECOVERY_BUYER_BLACKLIST_PUBLIC_REASON.into(),
            actor_id: RECOVERY_BUYER_BLACKLIST_ACTOR.into(),
            occurred_at,
        })
        .await
        .unwrap();
    let (fact, stored_time): (Uuid, Timestamp) = sqlx::query_as(
        "SELECT id,blacklisted_at FROM public.user_blacklist_history WHERE user_id=$1 AND id<>$2",
    )
    .bind(SELLER)
    .bind(old_fact)
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(stored_time, occurred_at);

    let before = f.persisted().await;
    for invalid_fact in [new_id(), other_seller_fact, old_fact] {
        let cmd_id = new_internal_command_id();
        let command = auto(cmd_id, listing_id, AutoCloseEvidence::SellerIneligible(invalid_fact));
        assert_eq!(
            f.store.auto_close(command).await.unwrap().into_result(),
            Err(ConsignmentError::ConditionNotMet)
        );
        assert_eq!(f.command_count(cmd_id).await, 0);
    }
    assert_eq!(f.persisted().await, before);
    let command =
        auto(new_internal_command_id(), listing_id, AutoCloseEvidence::SellerIneligible(fact));
    assert!(matches!(f.store.auto_close(command).await.unwrap().into_result(),
        Ok(ListingAutoCloseEffect::Terminated(listing)) if listing.reason == Some(ListingReason::SellerIneligible)));
    assert_eq!(
        f.state(listing_id).await,
        ("closed".into(), 2, Some("seller_ineligible".into()), false)
    );
    assert!(f.retired(listing_id).await);
    let work_state: String =
        sqlx::query_scalar("SELECT state FROM public.consignment_lookup_work WHERE id=$1")
            .bind(work_id)
            .fetch_one(pool)
            .await
            .unwrap();
    assert_eq!(work_state, "cancelled");
}

/// `[ST-P1-17]`：自动关闭 `awaiting_deposit` 挂单时必须同步取消有效预约并释放实物强占用。
#[tokio::test]
async fn postgres_auto_close_awaiting_deposit_cancels_active_reservations_and_releases_claim() {
    let f = Fixture::new().await;
    let g = gear("main", "479");
    let listing_id = new_id();
    let work_id = f.registered(listing_id, &g, SELLER, ListingMode::Consigned).await;
    let fence = f.grant(listing_id, work_id, 1, 30).await;
    f.store
        .apply_lookup(apply(
            new_internal_command_id(),
            fence,
            observation(&g, &f.key, "FakeWriteSeller", true),
            1,
        ))
        .await
        .unwrap()
        .into_result()
        .unwrap();

    // 植入一条与该 awaiting_deposit 挂单绑定的 active 预约及实物强占用，模拟签发后发生 lot 碰撞。
    let reservation_id = new_id();
    let issue_cmd = new_id();
    let cred_id = new_id();
    let sess_id = new_id();
    let mut tx = f.pool().begin().await.unwrap();
    let now: Timestamp =
        sqlx::query_scalar("SELECT clock_timestamp()").fetch_one(&mut *tx).await.unwrap();
    let expires = now + auction_time::Duration::hours(24);
    sqlx::query(
        "INSERT INTO public.credential_keys
            (id, credential_kind, scope, label, ciphertext, nonce, encryption_key_id,
             fingerprint, status, state_version, created_at, updated_at)
         VALUES ($1, 'mail_cookie', 'main', 'fake-auto-close', decode('11', 'hex'),
                 decode(repeat('22', 12), 'hex'), 'fake-data-key', repeat('f', 64),
                 'active', 1, $2, $2)",
    )
    .bind(cred_id)
    .bind(now)
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO public.mail_evidence_sessions
            (id, bot_uid, world_id, player_name, credential_id, credential_version,
             runtime_generation, observed_at, protocol_version, binding_digest)
         VALUES ($1, '12345', 'main', 'FakeBot', $2, 1, 1, $3,
                 'hv_uid_forum_profile_armory_v1', decode(repeat('33', 32), 'hex'))",
    )
    .bind(sess_id)
    .bind(cred_id)
    .bind(now)
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO public.consignment_commands
            (command_id, schema_version, actor_kind, actor_ref, operation, request_target,
             request_digest, target_kind, target_id, listing_id, result_status, result_code,
             result_body, created_at)
         VALUES ($1, 2, 'public_user', $2, 'issue_reservation', $3, decode(repeat('22', 32), 'hex'),
                 'listing', $4, $4, 201, 'ok',
                 jsonb_build_object(
                     'schema_version', 2,
                     'operation', 'issue_reservation',
                     'disposition', 'reservation_issued',
                     'command_id', $1::text,
                     'listing_id', $3,
                     'listing_version', 3,
                     'state', 'awaiting_deposit',
                     'reservation_id', $6::text,
                     'expires_at', '2099-01-01T00:00:00Z'
                 ),
                 $5)",
    )
    .bind(issue_cmd)
    .bind(SELLER.to_string())
    .bind(listing_id.to_string())
    .bind(listing_id)
    .bind(now)
    .bind(reservation_id)
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO public.consignment_events
            (listing_id, state_version, command_id, actor_kind, event_kind, from_state,
             to_state, reason_code, price, occurred_at)
         VALUES ($1, 3, $2, 'public_user', 'reservation_issued', 'awaiting_deposit',
                 'awaiting_deposit', NULL,
                 (SELECT price FROM public.consignment_listings WHERE id = $1), $3)",
    )
    .bind(listing_id)
    .bind(issue_cmd)
    .bind(now)
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::query(
        "UPDATE public.consignment_listings SET state_version = 3, updated_at = $2 WHERE id = $1",
    )
    .bind(listing_id)
    .bind(now)
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO public.consignment_deposit_reservations
            (id, listing_id, seller_user_id, verified_sender, bot_uid, world_id, canonical_eid,
             generation, service_epoch, session_id, token_digest, state, issued_at, expires_at,
             last_command_id)
         VALUES ($1, $2, $3, 'FakeWriteSeller', '12345', 'main', '479', 1, 1, $7,
                 decode(repeat('55', 32), 'hex'), 'active', $4, $5, $6)",
    )
    .bind(reservation_id)
    .bind(listing_id)
    .bind(SELLER)
    .bind(now)
    .bind(expires)
    .bind(issue_cmd)
    .bind(sess_id)
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO public.consignment_equipment_claims
            (world_id, canonical_eid, revision, reservation_id, position_id, changed_at,
             last_fact_id)
         VALUES ('main', '479', 1, $1, NULL, $2, $1)",
    )
    .bind(reservation_id)
    .bind(now)
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();

    let fact_id = new_id();
    sqlx::query(
        "INSERT INTO public.user_blacklist_history
            (id, user_id, public_reason, actor, blacklisted_at)
         VALUES ($1, $2, 'auto-close fixture', 'fixture-admin', clock_timestamp())",
    )
    .bind(fact_id)
    .bind(SELLER)
    .execute(f.pool())
    .await
    .unwrap();
    let cmd =
        auto(new_internal_command_id(), listing_id, AutoCloseEvidence::SellerIneligible(fact_id));
    let outcome = f.store.auto_close(cmd).await.unwrap().into_result().unwrap();
    assert!(matches!(outcome, ListingAutoCloseEffect::Terminated(_)));

    let res_state: String = sqlx::query_scalar(
        "SELECT state FROM public.consignment_deposit_reservations WHERE id = $1",
    )
    .bind(reservation_id)
    .fetch_one(f.pool())
    .await
    .unwrap();
    assert_eq!(res_state, "retired");

    let claim_holder: Option<Uuid> = sqlx::query_scalar(
        "SELECT reservation_id FROM public.consignment_equipment_claims
         WHERE world_id = 'main' AND canonical_eid = '479'",
    )
    .fetch_one(f.pool())
    .await
    .unwrap();
    assert_eq!(claim_holder, None);
}
