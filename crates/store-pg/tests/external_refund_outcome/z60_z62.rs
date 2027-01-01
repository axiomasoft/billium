use std::sync::Arc;

use billium_core::{ProblemCode, UtcTimestamp};
use billium_execution::{
    AttemptState, DispatchPayment, ExecutionCommand, ExternalRefundRequest, PaymentAction,
    ProviderOperation, ProviderOutcome, ReadExternalRefund, ReadRefundCapacity, RefundHoldOutcome,
    RefundTarget, ReserveRefundHold, SettleRefundHold,
};
use billium_ledger::REFUND_POLICY_L09_PROPORTIONAL_V1;
use billium_platform::ReceiptResult;
use billium_ports::{CommandBus, SemanticQuery};
use billium_store_pg::{ExecutionContext, PgExecution, PgRefundHold};

use super::{
    AUTH, PerformMode, Res, ScriptedProvider, TestWriter, cmd_id,
    helpers::{deliver_callback, dispatch_refund, make_charge, reserve_hold, seed_ab_allocated},
    ledger::Ledger,
    rub,
};

pub(super) async fn check_z60_lost_reply_race_callbacks_and_rollback(
    ledger: &Ledger,
    exec_l09: &PgExecution,
    holds_l09: &PgRefundHold,
    ctx: &ExecutionContext,
    writer: &Arc<TestWriter>,
    provider: &Arc<ScriptedProvider>,
    at: UtcTimestamp,
) -> Res {
    let (res, obl_a, obl_b) = seed_ab_allocated(ledger, exec_l09, ctx, 400, "z60", 3, at).await?;
    let paid_cb = make_charge(
        "evt-z60-paid",
        "eff-z60-paid",
        "op-z60",
        PaymentAction::Execute,
        31_500,
        31_500,
        0,
        1,
        at,
    )?;
    deliver_callback(
        exec_l09,
        ctx,
        provider,
        448,
        "arc-z60-p1",
        "evt-z60-paid",
        paid_cb.clone(),
        at,
    )
    .await?;

    let target_b = RefundTarget::SelectedLines {
        obligation_refs: vec![obl_b.clone()],
    };
    let hb = reserve_hold(
        holds_l09,
        ledger,
        450,
        "z60-hb",
        "op-z60",
        "ref-z60-b",
        19_500,
        REFUND_POLICY_L09_PROPORTIONAL_V1,
        target_b.clone(),
    )
    .await?;
    provider.set_mode(
        "ref-z60-b",
        PerformMode::LoseReplyAfter(ProviderOutcome::Confirmed),
    );
    let req_b = ExternalRefundRequest {
        reservation_ref: res.reservation_ref,
        source_authority: AUTH.into(),
        payment_ref: "op-z60".into(),
        operation_ref: "ref-z60-b".into(),
        policy_version: REFUND_POLICY_L09_PROPORTIONAL_V1.into(),
        amount: rub(19_500),
        target: target_b.clone(),
        expected_hold_id: Some(hb.hold_id),
    };
    let performs_before = provider.performs();
    assert_eq!(
        dispatch_refund(exec_l09, ctx, 452, "z60-db", req_b.clone(), at).await,
        Err(ProblemCode::LookupUnavailable)
    );
    assert_eq!(provider.performs(), performs_before + 1);

    // While pending: B held, A=12000 available, second refund on B rejected, 0 finish events.
    let view = exec_l09
        .execute(
            ctx,
            ReadExternalRefund {
                source_authority: AUTH.into(),
                payment_ref: "op-z60".into(),
                operation_ref: "ref-z60-b".into(),
            },
        )
        .await
        .map_err(|p| p.title)?;
    assert!(view.can_reconcile && view.attempt_outcome.is_none());
    assert_eq!(view.hold.state, AttemptState::Pending);
    let cap = ledger
        .store
        .execute(
            &ledger.ctx.scope,
            ReadRefundCapacity {
                source_authority: AUTH.into(),
                payment_ref: "op-z60".into(),
            },
        )
        .await
        .map_err(|p| p.title)?;
    assert!(!cap.can_issue_line(&obl_b)? && cap.can_issue_line(&obl_a)?);
    assert_eq!(cap.total_refundable, rub(12_000));

    // The provider already refunded B and only its reply was lost. Settling the hold now would
    // release capacity that is spent and leave the provider's answer unrecordable.
    for (n, outcome) in [
        (
            480,
            RefundHoldOutcome::Declined {
                evidence_ref: "evd-early".into(),
            },
        ),
        (
            481,
            RefundHoldOutcome::Confirmed {
                evidence_ref: "evd-early".into(),
            },
        ),
    ] {
        let early = holds_l09
            .dispatch(
                &ledger.ctx,
                &format!("z60-early-{n}"),
                ExecutionCommand {
                    id: cmd_id(n)?,
                    at,
                    input: SettleRefundHold {
                        source_authority: AUTH.into(),
                        payment_ref: "op-z60".into(),
                        operation_ref: "ref-z60-b".into(),
                        outcome,
                    },
                },
            )
            .await;
        assert_eq!(
            early.err().map(|p| p.code()),
            Some(ProblemCode::RecoveryRequired)
        );
    }

    // Second refund attempt on B while ref-z60-b is pending -> RefundCapacityExceeded, no perform.
    let dup_hold = holds_l09
        .dispatch(
            &ledger.ctx,
            "z60-hb-2",
            ExecutionCommand {
                id: cmd_id(453)?,
                at: ledger.at,
                input: ReserveRefundHold {
                    source_authority: AUTH.into(),
                    payment_ref: "op-z60".into(),
                    operation_ref: "ref-z60-b-2".into(),
                    amount: rub(19_500),
                    policy_version: REFUND_POLICY_L09_PROPORTIONAL_V1.into(),
                    target: target_b,
                },
            },
        )
        .await
        .map_err(|p| p.title)?;
    match dup_hold.result {
        ReceiptResult::Refused(r) => assert_eq!(r.problem, ProblemCode::RefundCapacityExceeded),
        ReceiptResult::Accepted { .. } => {
            return Err("second refund hold on B must be refused while pending".into());
        }
    }
    assert_eq!(provider.performs(), performs_before + 1);

    // Concurrent tokio::join! reconciliation (same key + new key) -> 0 new performs, 1 outcome.
    let (r1, r2) = tokio::join!(
        dispatch_refund(exec_l09, ctx, 454, "z60-db", req_b.clone(), at),
        dispatch_refund(exec_l09, ctx, 456, "z60-db-reconcile", req_b, at),
    );
    let (o1, o2) = (
        r1.map_err(|p| format!("{p:?}"))?,
        r2.map_err(|p| format!("{p:?}"))?,
    );
    assert_eq!(o1.attempt_ref, o2.attempt_ref);
    assert_eq!(o1.outcome, ProviderOutcome::Confirmed);
    assert_eq!(o1.hold_state, AttemptState::Confirmed);
    assert_eq!(provider.performs(), performs_before + 1);
    assert!(provider.finds() >= 1);

    let mut tx = ledger.store.begin_read(&ledger.ctx.scope).await?;
    let ev_count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM billium_outbox_event
         WHERE type = 'execution.external_refund.confirmed.v1'
           AND payload::jsonb->>'operationRef' = 'ref-z60-b'",
    )
    .fetch_one(tx.conn())
    .await?;
    tx.commit().await?;
    assert_eq!(ev_count, 1);

    // Deliver refunded, stale paid, and duplicate refunded callbacks -> 0 duplicate effects.
    let ref_cb = make_charge(
        "evt-z60-ref",
        "eff-z60-ref",
        "ref-z60-b",
        PaymentAction::Refund,
        19_500,
        31_500,
        19_500,
        2,
        at,
    )?;
    deliver_callback(
        exec_l09,
        ctx,
        provider,
        462,
        "arc-z60-r1",
        "evt-z60-ref",
        ref_cb.clone(),
        at,
    )
    .await?;
    deliver_callback(
        exec_l09,
        ctx,
        provider,
        464,
        "arc-z60-p2",
        "evt-z60-paid",
        paid_cb,
        at,
    )
    .await?;
    deliver_callback(
        exec_l09,
        ctx,
        provider,
        466,
        "arc-z60-r2",
        "evt-z60-ref",
        ref_cb,
        at,
    )
    .await?;
    let mut tx = ledger.store.begin_read(&ledger.ctx.scope).await?;
    let fx_count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM billium_execution_cash_effect
         WHERE stable_effect_id IN ('eff-z60-paid', 'eff-z60-ref')",
    )
    .fetch_one(tx.conn())
    .await?;
    tx.commit().await?;
    assert_eq!(fx_count, 2);

    // Original distribution and linked adjustments read separately; A=12000 untouched.
    let cap_after = ledger
        .store
        .execute(
            &ledger.ctx.scope,
            ReadRefundCapacity {
                source_authority: AUTH.into(),
                payment_ref: "op-z60".into(),
            },
        )
        .await
        .map_err(|p| p.title)?;
    assert_eq!(
        (
            cap_after.original_distribution.len(),
            cap_after.adjustments.len()
        ),
        (2, 1)
    );
    assert_eq!(cap_after.total_refundable, rub(12_000));
    assert!(!cap_after.can_issue_line(&obl_b)? && cap_after.can_issue_line(&obl_a)?);

    // Concurrent tokio::join! of two INITIAL dispatches before perform completes -> 1 perform, 1 event.
    let (res_race, _, _) = seed_ab_allocated(ledger, exec_l09, ctx, 700, "race", 4, at).await?;
    let h_race = reserve_hold(
        holds_l09,
        ledger,
        740,
        "race-h1",
        "op-race",
        "ref-race-init",
        10_500,
        REFUND_POLICY_L09_PROPORTIONAL_V1,
        RefundTarget::AllEligible,
    )
    .await?;
    provider.set_mode("ref-race-init", PerformMode::DelayedConfirmed);
    let req_race = ExternalRefundRequest {
        reservation_ref: res_race.reservation_ref,
        source_authority: AUTH.into(),
        payment_ref: "op-race".into(),
        operation_ref: "ref-race-init".into(),
        policy_version: REFUND_POLICY_L09_PROPORTIONAL_V1.into(),
        amount: rub(10_500),
        target: RefundTarget::AllEligible,
        expected_hold_id: Some(h_race.hold_id),
    };
    let performs_race = provider.performs();
    let (ir1, ir2) = tokio::join!(
        dispatch_refund(exec_l09, ctx, 742, "race-init-1", req_race.clone(), at),
        dispatch_refund(exec_l09, ctx, 744, "race-init-2", req_race.clone(), at),
    );
    let winner = match (ir1, ir2) {
        (Ok(o1), Ok(o2)) => {
            assert_eq!(o1.attempt_ref, o2.attempt_ref);
            o1
        }
        (Ok(o), Err(ProblemCode::LookupUnavailable))
        | (Err(ProblemCode::LookupUnavailable), Ok(o)) => {
            let replay = dispatch_refund(exec_l09, ctx, 746, "race-init-2", req_race, at)
                .await
                .map_err(|p| format!("{p:?}"))?;
            assert_eq!(replay.attempt_ref, o.attempt_ref);
            o
        }
        (a, b) => return Err(format!("unexpected initial race outcomes: {a:?} / {b:?}").into()),
    };
    assert_eq!(winner.outcome, ProviderOutcome::Confirmed);
    assert_eq!(winner.hold_state, AttemptState::Confirmed);
    assert_eq!(provider.performs(), performs_race + 1);
    let mut tx = ledger.store.begin_read(&ledger.ctx.scope).await?;
    let race_ev_count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM billium_outbox_event
         WHERE type = 'execution.external_refund.confirmed.v1'
           AND payload::jsonb->>'operationRef' = 'ref-race-init'",
    )
    .fetch_one(tx.conn())
    .await?;
    tx.commit().await?;
    assert_eq!(race_ev_count, 1);

    // Rollback check: disable new dispatches (both ExternalRefund & DispatchPayment(Refund)).
    let (res_rb, _, _) = seed_ab_allocated(ledger, exec_l09, ctx, 500, "rb", 5, at).await?;
    let h_pend = reserve_hold(
        holds_l09,
        ledger,
        550,
        "rb-h1",
        "op-rb",
        "ref-rb-pend",
        5_000,
        REFUND_POLICY_L09_PROPORTIONAL_V1,
        RefundTarget::AllEligible,
    )
    .await?;
    let h_new = reserve_hold(
        holds_l09,
        ledger,
        552,
        "rb-h2",
        "op-rb",
        "ref-rb-new",
        4_000,
        REFUND_POLICY_L09_PROPORTIONAL_V1,
        RefundTarget::AllEligible,
    )
    .await?;
    provider.set_mode(
        "ref-rb-pend",
        PerformMode::LoseReplyAfter(ProviderOutcome::Confirmed),
    );
    let req_pend = ExternalRefundRequest {
        reservation_ref: res_rb.reservation_ref.clone(),
        source_authority: AUTH.into(),
        payment_ref: "op-rb".into(),
        operation_ref: "ref-rb-pend".into(),
        policy_version: REFUND_POLICY_L09_PROPORTIONAL_V1.into(),
        amount: rub(5_000),
        target: RefundTarget::AllEligible,
        expected_hold_id: Some(h_pend.hold_id),
    };
    assert_eq!(
        dispatch_refund(exec_l09, ctx, 554, "rb-start", req_pend.clone(), at).await,
        Err(ProblemCode::LookupUnavailable)
    );

    let exec_rb = PgExecution::new(ledger.store.clone(), Some(writer.clone()))
        .with_driver(provider.clone())
        .with_approved_refund_policy(REFUND_POLICY_L09_PROPORTIONAL_V1)?
        .with_refund_dispatch_enabled(false);
    let performs_rb = provider.performs();
    let req_new = ExternalRefundRequest {
        reservation_ref: res_rb.reservation_ref.clone(),
        source_authority: AUTH.into(),
        payment_ref: "op-rb".into(),
        operation_ref: "ref-rb-new".into(),
        policy_version: REFUND_POLICY_L09_PROPORTIONAL_V1.into(),
        amount: rub(4_000),
        target: RefundTarget::AllEligible,
        expected_hold_id: Some(h_new.hold_id),
    };
    assert_eq!(
        dispatch_refund(&exec_rb, ctx, 556, "rb-new-blocked", req_new, at).await,
        Err(ProblemCode::CapabilityUnsupported)
    );
    let direct_rb = exec_rb
        .dispatch(
            ctx,
            "rb-direct-refund-blocked",
            DispatchPayment {
                command: ExecutionCommand {
                    id: cmd_id(560)?,
                    at,
                    input: ProviderOperation {
                        reservation_ref: res_rb.reservation_ref,
                        operation_ref: "ref-rb-direct".into(),
                        action: PaymentAction::Refund,
                        money: rub(3_000),
                    },
                },
                outcome_id: cmd_id(561)?,
            },
        )
        .await;
    match direct_rb {
        Err(err) => assert_eq!(err.code(), ProblemCode::CapabilityUnsupported),
        Ok(r) => match r.result {
            ReceiptResult::Refused(refusal) => {
                assert_eq!(refusal.problem, ProblemCode::CapabilityUnsupported);
            }
            ReceiptResult::Accepted { .. } => {
                return Err(
                    "Dispatch(PaymentAction::Refund) must be blocked in rollback mode".into(),
                );
            }
        },
    }
    assert_eq!(provider.performs(), performs_rb);
    let rb_view = exec_rb
        .execute(
            ctx,
            ReadExternalRefund {
                source_authority: AUTH.into(),
                payment_ref: "op-rb".into(),
                operation_ref: "ref-rb-pend".into(),
            },
        )
        .await
        .map_err(|p| p.title)?;
    assert!(!rb_view.new_dispatch_enabled && rb_view.can_reconcile);
    let rb_rec = dispatch_refund(&exec_rb, ctx, 558, "rb-rec-ok", req_pend, at)
        .await
        .map_err(|p| format!("{p:?}"))?;
    assert_eq!(rb_rec.outcome, ProviderOutcome::Confirmed);
    assert!(rb_rec.reconciled_via_lookup);
    Ok(())
}
