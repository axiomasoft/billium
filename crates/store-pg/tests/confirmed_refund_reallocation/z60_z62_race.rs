use billium_core::ProblemCode;
use billium_execution::{
    ExecutionCommand, ReadRefundCapacity, RefundHoldOutcome, RefundTarget, ReserveRefundHold,
    SettleRefundHold,
};
use billium_ledger::{
    PaymentObservationResult, REFUND_POLICY_L09_PROPORTIONAL_V1, REFUND_POLICY_LEGACY_V1,
    ReadPaymentStatus, ReallocationMode,
};
use billium_ports::{CommandBus, SemanticQuery};
use billium_store_pg::{
    ConfirmedRefundReallocationOutcome, ConfirmedRefundReallocationRequest, PgRefundHold,
    PgRefundReallocator, TenantScope,
};
use billium_testkit::TestPg19;

use super::{
    AUTHORITY, Res, alloc_count, into_reallocated,
    ledger::Ledger,
    ledger_fixture::{accepted, context, id},
    line_pair, next_obs_seq, observe_rev, reserve_and_confirm_hold, rub, seed_ordered_ab, support,
};

pub(super) async fn verify_z60_z62_races_restart_rls(
    pg: &TestPg19,
    fixture: &support::Fixture,
    ledger: &Ledger,
    scope_p: &TenantScope,
    scope_f: &TenantScope,
) -> Res<()> {
    let l09_reallocator = PgRefundReallocator::with_approved_policy(
        ledger.store.clone(),
        AUTHORITY,
        REFUND_POLICY_L09_PROPORTIONAL_V1,
    )?;
    let legacy_reallocator = PgRefundReallocator::new(ledger.store.clone(), AUTHORITY);
    let hold_svc = PgRefundHold::with_approved_policy(
        ledger.store.clone(),
        REFUND_POLICY_L09_PROPORTIONAL_V1,
    )?;

    // Z60: targeted refund on B=19500 before launch + lost response + stale paid + mismatch stop.
    let (z60_inv, z60_intent, z60_op, z60_a, z60_b, z60_obs1) =
        seed_ordered_ab(ledger, 400, "z60", false).await?;
    let target_b = RefundTarget::SelectedLines {
        obligation_refs: vec![z60_b.clone()],
    };
    let res_b = hold_svc
        .dispatch(
            &ledger.ctx,
            "hold-z60-b",
            ExecutionCommand {
                id: id(420)?,
                at: ledger.at,
                input: ReserveRefundHold {
                    source_authority: AUTHORITY.into(),
                    payment_ref: z60_op.clone(),
                    operation_ref: "ref-z60-b".into(),
                    amount: rub(19_500)?,
                    policy_version: REFUND_POLICY_L09_PROPORTIONAL_V1.into(),
                    target: target_b.clone(),
                },
            },
        )
        .await
        .map_err(|p| p.title)?;
    accepted(&res_b)?;

    // Lost response: B is held (launch blocked), A is available, 2nd refund on B rejected.
    let snap_pending = ledger
        .store
        .execute(
            scope_p,
            ReadRefundCapacity {
                source_authority: AUTHORITY.into(),
                payment_ref: z60_op.clone(),
            },
        )
        .await
        .map_err(|p| p.title)?;
    assert!(snap_pending.is_line_held(&z60_b)?);
    assert!(!snap_pending.can_issue_line(&z60_b)?);
    assert!(snap_pending.can_issue_line(&z60_a)?);
    let dup_b = hold_svc
        .dispatch(
            &ledger.ctx,
            "hold-z60-b-second",
            ExecutionCommand {
                id: id(421)?,
                at: ledger.at,
                input: ReserveRefundHold {
                    source_authority: AUTHORITY.into(),
                    payment_ref: z60_op.clone(),
                    operation_ref: "ref-z60-b-2".into(),
                    amount: rub(19_500)?,
                    policy_version: REFUND_POLICY_L09_PROPORTIONAL_V1.into(),
                    target: target_b,
                },
            },
        )
        .await
        .map_err(|p| p.title)?;
    assert_eq!(accepted(&dup_b), Err(ProblemCode::RefundCapacityExceeded));

    // Deliver stale `paid` observation (rev 1 replay): ignored/idempotent, B stays held.
    let _ = observe_rev(ledger, z60_obs1, &z60_intent, &z60_op, 1, "315.00", "0.00").await?;
    assert!(matches!(
        observe_rev(
            ledger,
            next_obs_seq(),
            &z60_intent,
            &z60_op,
            2,
            "315.00",
            "195.00"
        )
        .await?,
        PaymentObservationResult::Applied(_)
    ));

    // Rollback/mismatch check: hold is still Pending while observed refunded=19500 -> fail closed!
    let before_z60 = alloc_count(ledger, &z60_op).await?;
    let mismatch = l09_reallocator
        .reconcile(
            &ledger.ctx,
            id(422)?,
            "k-z60-mismatch",
            ledger.at,
            &ConfirmedRefundReallocationRequest {
                payment_ref: z60_op.clone(),
                expected_refunded_minor: Some(19_500),
                policy_version: REFUND_POLICY_L09_PROPORTIONAL_V1.into(),
                mode: ReallocationMode::Reversal,
            },
        )
        .await;
    assert_eq!(mismatch, Err(ProblemCode::RecoveryRequired));
    assert_eq!(alloc_count(ledger, &z60_op).await?, before_z60);

    // Confirm hold `ref-z60-b`, then reconcile: releases ONLY B=19500, A=12000 stays intact.
    let settle_b = hold_svc
        .dispatch(
            &ledger.ctx,
            "settle-z60-b",
            ExecutionCommand {
                id: id(423)?,
                at: ledger.at,
                input: SettleRefundHold {
                    source_authority: AUTHORITY.into(),
                    payment_ref: z60_op.clone(),
                    operation_ref: "ref-z60-b".into(),
                    outcome: RefundHoldOutcome::Confirmed {
                        evidence_ref: "ev-z60-b".into(),
                    },
                },
            },
        )
        .await
        .map_err(|p| p.title)?;
    accepted(&settle_b)?;

    let z60_out = l09_reallocator
        .reconcile(
            &ledger.ctx,
            id(424)?,
            "k-z60-apply",
            ledger.at,
            &ConfirmedRefundReallocationRequest {
                payment_ref: z60_op.clone(),
                expected_refunded_minor: Some(19_500),
                policy_version: REFUND_POLICY_L09_PROPORTIONAL_V1.into(),
                mode: ReallocationMode::Reversal,
            },
        )
        .await?;
    assert!(matches!(
        z60_out,
        ConfirmedRefundReallocationOutcome::Reallocated { .. }
    ));
    assert_eq!(
        line_pair(ledger, &z60_inv, &z60_a, &z60_b).await?,
        (12_000, 0)
    );

    // Original E48 distribution (12000, 19500) and linked adjustment read separately.
    let snap_after = ledger
        .store
        .execute(
            scope_p,
            ReadRefundCapacity {
                source_authority: AUTHORITY.into(),
                payment_ref: z60_op.clone(),
            },
        )
        .await
        .map_err(|p| p.title)?;
    assert_eq!(snap_after.original_distribution.len(), 2);
    assert_eq!(snap_after.adjustments.len(), 1);
    assert!(snap_after.can_issue_line(&z60_a)?);
    assert!(!snap_after.can_issue_line(&z60_b)?);

    // Z62: separate payment without allocation (100000 captured, 25000 refunded, both replayed).
    // ReallocatePayment MUST NOT be called; debt=0, free=75000, open exposures=0.
    let (z62_intent, z62_op) = ("int-z62-unalloc", "pay-z62-unalloc");
    let (z62_s1, z62_s2) = (next_obs_seq(), next_obs_seq());
    assert!(matches!(
        observe_rev(ledger, z62_s1, z62_intent, z62_op, 1, "1000.00", "0.00").await?,
        PaymentObservationResult::Applied(_)
    ));
    assert!(matches!(
        observe_rev(ledger, z62_s2, z62_intent, z62_op, 2, "1000.00", "250.00").await?,
        PaymentObservationResult::Applied(_)
    ));
    let _ = observe_rev(ledger, z62_s1, z62_intent, z62_op, 1, "1000.00", "0.00").await?;
    let _ = observe_rev(ledger, z62_s2, z62_intent, z62_op, 2, "1000.00", "250.00").await?;

    let z62_out = legacy_reallocator
        .reconcile(
            &ledger.ctx,
            id(450)?,
            "k-z62-noop",
            ledger.at,
            &ConfirmedRefundReallocationRequest {
                payment_ref: z62_op.into(),
                expected_refunded_minor: Some(25_000),
                policy_version: REFUND_POLICY_LEGACY_V1.into(),
                mode: ReallocationMode::Reversal,
            },
        )
        .await?;
    assert_eq!(
        z62_out,
        ConfirmedRefundReallocationOutcome::NoReallocationNeeded {
            payment_ref: z62_op.into(),
            observed_refunded_minor: 25_000,
            excess_minor: 0,
            free_remaining_minor: 75_000,
        }
    );
    assert_eq!(alloc_count(ledger, z62_op).await?, 0);
    let mut tx = ledger.store.begin_read(scope_p).await?;
    let receipt_cnt: i64 = sqlx::query_scalar(
        "SELECT count(*)::bigint FROM billium_idempotency_receipt WHERE command_key = 'k-z62-noop'",
    )
    .fetch_one(tx.conn())
    .await?;
    tx.commit().await?;
    assert_eq!(receipt_cnt, 0);
    let z62_status = ledger
        .store
        .execute(
            scope_p,
            ReadPaymentStatus {
                source_authority: AUTHORITY.into(),
                operation_ref: z62_op.into(),
            },
        )
        .await
        .map_err(|p| p.title)?;
    assert_eq!(z62_status.captured, rub(100_000)?);
    assert_eq!(z62_status.refunded, rub(25_000)?);
    assert_eq!(z62_status.allocated, rub(0)?);
    assert_eq!(z62_status.spendable()?, rub(75_000)?);
    assert_eq!(z62_status.over_refunded, rub(0)?);
    assert!(!z62_status.held);

    // Concurrency race (tokio::join!): same key AND different keys on a fresh L09 payment.
    let (race_inv, race_intent, race_op, race_a, race_b, _) =
        seed_ordered_ab(ledger, 500, "race", false).await?;
    reserve_and_confirm_hold(
        ledger,
        REFUND_POLICY_L09_PROPORTIONAL_V1,
        520,
        &race_op,
        "ref-race-1",
        10_500,
        RefundTarget::AllEligible,
    )
    .await?;
    assert!(matches!(
        observe_rev(
            ledger,
            next_obs_seq(),
            &race_intent,
            &race_op,
            2,
            "315.00",
            "105.00"
        )
        .await?,
        PaymentObservationResult::Applied(_)
    ));
    let race_req = ConfirmedRefundReallocationRequest {
        payment_ref: race_op.clone(),
        expected_refunded_minor: Some(10_500),
        policy_version: REFUND_POLICY_L09_PROPORTIONAL_V1.into(),
        mode: ReallocationMode::Reversal,
    };
    let (r_a, r_b) = tokio::join!(
        l09_reallocator.reconcile(&ledger.ctx, id(530)?, "k-race-same", ledger.at, &race_req),
        l09_reallocator.reconcile(&ledger.ctx, id(531)?, "k-race-same", ledger.at, &race_req),
    );
    let (rec_a, rec_b) = (into_reallocated(r_a?)?, into_reallocated(r_b?)?);
    assert_eq!(rec_a.id, rec_b.id);
    assert!(rec_a.replayed ^ rec_b.replayed);
    assert_eq!(
        line_pair(ledger, &race_inv, &race_a, &race_b).await?,
        (8_000, 13_000)
    );

    // Different command keys race on a second refund (7000): at most one commits, exact (5333, 8667).
    reserve_and_confirm_hold(
        ledger,
        REFUND_POLICY_L09_PROPORTIONAL_V1,
        540,
        &race_op,
        "ref-race-2",
        7_000,
        RefundTarget::AllEligible,
    )
    .await?;
    assert!(matches!(
        observe_rev(
            ledger,
            next_obs_seq(),
            &race_intent,
            &race_op,
            3,
            "315.00",
            "175.00"
        )
        .await?,
        PaymentObservationResult::Applied(_)
    ));
    let race_req_2 = ConfirmedRefundReallocationRequest {
        payment_ref: race_op.clone(),
        expected_refunded_minor: Some(17_500),
        policy_version: REFUND_POLICY_L09_PROPORTIONAL_V1.into(),
        mode: ReallocationMode::Reversal,
    };
    let (d_a, d_b) = tokio::join!(
        l09_reallocator.reconcile(
            &ledger.ctx,
            id(545)?,
            "k-race-diff-1",
            ledger.at,
            &race_req_2
        ),
        l09_reallocator.reconcile(
            &ledger.ctx,
            id(546)?,
            "k-race-diff-2",
            ledger.at,
            &race_req_2
        ),
    );
    let applied_count = [&d_a, &d_b]
        .into_iter()
        .filter(|r| matches!(r, Ok(ConfirmedRefundReallocationOutcome::Reallocated { receipt }) if !receipt.replayed))
        .count();
    assert_eq!(applied_count, 1);
    let non_winner_ok = [&d_a, &d_b]
        .into_iter()
        .filter(|r| !matches!(r, Ok(ConfirmedRefundReallocationOutcome::Reallocated { receipt }) if !receipt.replayed))
        .all(|r| matches!(
            r,
            Ok(ConfirmedRefundReallocationOutcome::NoReallocationNeeded { .. })
                | Err(ProblemCode::ValidationInvalid | ProblemCode::IdempotencyConflict)
        ));
    assert!(
        non_winner_ok,
        "unexpected losing race outcome: {d_a:?} / {d_b:?}"
    );
    assert_eq!(
        line_pair(ledger, &race_inv, &race_a, &race_b).await?,
        (5_333, 8_667)
    );

    // pg.restart() durability + replay + FORCE RLS cross-seller isolation (seller-f).
    pg.restart()?;
    let (_, restarted) = fixture.connect().await?;
    let restarted_ledger = Ledger {
        store: restarted.clone(),
        ctx: context(scope_p)?,
        at: ledger.at,
    };
    assert_eq!(
        line_pair(&restarted_ledger, &race_inv, &race_a, &race_b).await?,
        (5_333, 8_667)
    );
    let restarted_l09 = PgRefundReallocator::with_approved_policy(
        restarted.clone(),
        AUTHORITY,
        REFUND_POLICY_L09_PROPORTIONAL_V1,
    )?;
    let replay_after = restarted_l09
        .reconcile(
            &restarted_ledger.ctx,
            id(560)?,
            "k-race-same",
            ledger.at,
            &race_req,
        )
        .await?;
    let after = into_reallocated(replay_after)?;
    assert!(after.replayed && after.id == rec_a.id);

    // Cross-source-authority isolation: another authority in the same seller cannot replay
    // `AUTHORITY`'s receipt using the same command_key and request body.
    let other_authority = PgRefundReallocator::with_approved_policy(
        restarted.clone(),
        "authority-other",
        REFUND_POLICY_L09_PROPORTIONAL_V1,
    )?;
    assert_eq!(
        other_authority
            .reconcile(
                &restarted_ledger.ctx,
                id(562)?,
                "k-race-same",
                ledger.at,
                &race_req,
            )
            .await,
        Err(ProblemCode::IdempotencyConflict)
    );

    // FORCE RLS: seller-f cannot read or reallocate seller-p's payment.
    let ctx_f = context(scope_f)?;
    assert_eq!(
        restarted_l09
            .reconcile(&ctx_f, id(561)?, "k-foreign-f", ledger.at, &race_req)
            .await,
        Err(ProblemCode::ReferenceUnknown)
    );
    match restarted
        .execute(
            scope_f,
            ReadRefundCapacity {
                source_authority: AUTHORITY.into(),
                payment_ref: race_op,
            },
        )
        .await
    {
        Err(problem) => assert_eq!(problem.code(), ProblemCode::ReferenceUnknown),
        Ok(_) => return Err("expected FORCE RLS ReferenceUnknown for seller-f".into()),
    }
    Ok(())
}
