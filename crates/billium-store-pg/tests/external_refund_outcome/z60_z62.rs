use std::sync::Arc;

use billium_core::{ProblemCode, UtcTimestamp};
use billium_execution::{
    AttemptState, ExternalRefundRequest, PaymentAction, ProviderOutcome, ReadExternalRefund,
    ReadRefundCapacity, RefundTarget,
};
use billium_ledger::{REFUND_POLICY_L09_PROPORTIONAL_V1, REFUND_POLICY_LEGACY_V1};
use billium_ports::SemanticQuery;
use billium_store_pg::{ExecutionContext, PgExecution, PgRefundHold, TenantScope};
use billium_testkit::TestPg19;

use super::{
    AUTH, PerformMode, Res, ScriptedProvider, TestWriter,
    helpers::{
        deliver_callback, dispatch_refund, execute_root_payment, make_charge, observe_root_payment,
        reserve_hold, seed_ab_allocated,
    },
    ledger::Ledger,
    rub, support,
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
        target: target_b,
        expected_hold_id: Some(hb.hold_id),
    };
    let performs_before = provider.performs();
    assert_eq!(
        dispatch_refund(exec_l09, ctx, 452, "z60-db", req_b.clone(), at).await,
        Err(ProblemCode::LookupUnavailable)
    );
    assert_eq!(provider.performs(), performs_before + 1);

    // While pending: B held, A=12000 available, 0 finish events emitted.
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

    // Rollback check: disable new dispatches; keep read & reconciliation of pending attempts.
    let (res_rb, _, _) = seed_ab_allocated(ledger, exec_l09, ctx, 500, "rb", 4, at).await?;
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
        reservation_ref: res_rb.reservation_ref,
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

#[expect(clippy::too_many_arguments, reason = "scenario grouping")]
pub(super) async fn check_z62_unallocated_and_restart_rls(
    pg: &TestPg19,
    fx: &support::Fixture,
    ledger: &Ledger,
    exec_legacy: &PgExecution,
    holds_legacy: &PgRefundHold,
    ctx_p: &ExecutionContext,
    ctx_f: &ExecutionContext,
    scope_p: &TenantScope,
    provider: &ScriptedProvider,
    at: UtcTimestamp,
) -> Res {
    let res_z62 =
        execute_root_payment(exec_legacy, ctx_p, 600, "int-z62", "op-z62", 100_000, at).await?;
    let paid_62 = make_charge(
        "evt-z62-p",
        "eff-z62-p",
        "op-z62",
        PaymentAction::Execute,
        100_000,
        100_000,
        0,
        1,
        at,
    )?;
    deliver_callback(
        exec_legacy,
        ctx_p,
        provider,
        608,
        "arc-62-p1",
        "evt-z62-p",
        paid_62.clone(),
        at,
    )
    .await?;
    observe_root_payment(ledger, 5, "int-z62", "op-z62", 1, "1000.00", "0.00").await?;
    let h_z62 = reserve_hold(
        holds_legacy,
        ledger,
        610,
        "z62-h1",
        "op-z62",
        "ref-z62-1",
        25_000,
        REFUND_POLICY_LEGACY_V1,
        RefundTarget::AllEligible,
    )
    .await?;
    let out = dispatch_refund(
        exec_legacy,
        ctx_p,
        612,
        "z62-d1",
        ExternalRefundRequest {
            reservation_ref: res_z62.reservation_ref,
            source_authority: AUTH.into(),
            payment_ref: "op-z62".into(),
            operation_ref: "ref-z62-1".into(),
            policy_version: REFUND_POLICY_LEGACY_V1.into(),
            amount: rub(25_000),
            target: RefundTarget::AllEligible,
            expected_hold_id: Some(h_z62.hold_id),
        },
        at,
    )
    .await
    .map_err(|p| format!("{p:?}"))?;
    assert!(out.unallocated_payment && out.free_remaining_after == rub(75_000));

    let ref_62 = make_charge(
        "evt-z62-r",
        "eff-z62-r",
        "ref-z62-1",
        PaymentAction::Refund,
        25_000,
        100_000,
        25_000,
        2,
        at,
    )?;
    deliver_callback(
        exec_legacy,
        ctx_p,
        provider,
        622,
        "arc-62-r1",
        "evt-z62-r",
        ref_62.clone(),
        at,
    )
    .await?;
    deliver_callback(
        exec_legacy,
        ctx_p,
        provider,
        624,
        "arc-62-p2",
        "evt-z62-p",
        paid_62,
        at,
    )
    .await?;
    deliver_callback(
        exec_legacy,
        ctx_p,
        provider,
        626,
        "arc-62-r2",
        "evt-z62-r",
        ref_62,
        at,
    )
    .await?;
    observe_root_payment(ledger, 6, "int-z62", "op-z62", 2, "1000.00", "250.00").await?;
    observe_root_payment(ledger, 6, "int-z62", "op-z62", 2, "1000.00", "250.00").await?;

    let view = exec_legacy
        .execute(
            ctx_p,
            ReadExternalRefund {
                source_authority: AUTH.into(),
                payment_ref: "op-z62".into(),
                operation_ref: "ref-z62-1".into(),
            },
        )
        .await
        .map_err(|p| p.title)?;
    assert!(view.unallocated_payment && !view.has_issuance);
    assert_eq!(view.free_remaining, rub(75_000));
    assert_eq!(view.attempt_outcome, Some(ProviderOutcome::Confirmed));

    // pg.restart() durability & seller-f FORCE RLS isolation.
    pg.restart()?;
    let (_, store2) = fx.connect().await?;
    let exec2 = PgExecution::new(store2.clone(), None);
    let after = exec2
        .execute(
            ctx_p,
            ReadExternalRefund {
                source_authority: AUTH.into(),
                payment_ref: "op-z62".into(),
                operation_ref: "ref-z62-1".into(),
            },
        )
        .await
        .map_err(|p| p.title)?;
    assert_eq!(
        (after.free_remaining, after.attempt_ref),
        (rub(75_000), Some(out.attempt_ref))
    );
    let mut tx = store2.begin_read(scope_p).await?;
    let (z62_fx, z62_alloc): (i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM billium_execution_cash_effect
                 WHERE stable_effect_id IN ('eff-z62-p', 'eff-z62-r')),
                (SELECT count(*) FROM billium_allocation a
                 JOIN billium_observed_payment p ON p.id = a.payment_id
                 WHERE p.operation_ref = 'op-z62')",
    )
    .fetch_one(tx.conn())
    .await?;
    tx.commit().await?;
    assert_eq!((z62_fx, z62_alloc), (2, 0));

    match exec2
        .execute(
            ctx_f,
            ReadExternalRefund {
                source_authority: AUTH.into(),
                payment_ref: "op-z62".into(),
                operation_ref: "ref-z62-1".into(),
            },
        )
        .await
    {
        Err(err_f) => assert_eq!(err_f.code(), ProblemCode::ReferenceUnknown),
        Ok(_) => return Err("foreign seller must not read seller-p refund".into()),
    }
    Ok(())
}
