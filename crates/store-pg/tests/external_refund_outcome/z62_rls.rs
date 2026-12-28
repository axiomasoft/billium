use billium_core::{ProblemCode, UtcTimestamp};
use billium_execution::{
    AttemptState, ExternalRefundRequest, PaymentAction, ProviderOutcome, ReadExternalRefund,
    RefundTarget,
};
use billium_ledger::REFUND_POLICY_LEGACY_V1;
use billium_ports::SemanticQuery;
use billium_store_pg::{ExecutionContext, PgExecution, PgRefundHold, TenantScope};
use billium_testkit::TestPg19;

use super::{
    AUTH, Res, ScriptedProvider,
    helpers::{
        deliver_callback, dispatch_refund, execute_root_payment, make_charge, observe_root_payment,
        reserve_hold,
    },
    ledger::Ledger,
    rub, support,
};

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
    observe_root_payment(ledger, 6, "int-z62", "op-z62", 1, "1000.00", "0.00").await?;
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
    observe_root_payment(ledger, 7, "int-z62", "op-z62", 2, "1000.00", "250.00").await?;
    observe_root_payment(ledger, 7, "int-z62", "op-z62", 2, "1000.00", "250.00").await?;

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

    // Cross-payment ReadExternalRefund isolation (E52B-BLK-02): P2 has pending hold with same
    // operation_ref "ref-z62-1" and NO attempt -> must NOT inherit P1's confirmed attempt.
    execute_root_payment(
        exec_legacy,
        ctx_p,
        640,
        "int-z62-p2",
        "op-z62-p2",
        50_000,
        at,
    )
    .await?;
    observe_root_payment(ledger, 8, "int-z62-p2", "op-z62-p2", 1, "500.00", "0.00").await?;
    reserve_hold(
        holds_legacy,
        ledger,
        646,
        "z62-p2-h1",
        "op-z62-p2",
        "ref-z62-1",
        10_000,
        REFUND_POLICY_LEGACY_V1,
        RefundTarget::AllEligible,
    )
    .await?;
    let view_p2 = exec_legacy
        .execute(
            ctx_p,
            ReadExternalRefund {
                source_authority: AUTH.into(),
                payment_ref: "op-z62-p2".into(),
                operation_ref: "ref-z62-1".into(),
            },
        )
        .await
        .map_err(|p| p.title)?;
    assert_eq!(view_p2.hold.state, AttemptState::Pending);
    assert_eq!(view_p2.attempt_ref, None);
    assert_eq!(view_p2.attempt_outcome, None);
    assert!(!view_p2.can_reconcile);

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
