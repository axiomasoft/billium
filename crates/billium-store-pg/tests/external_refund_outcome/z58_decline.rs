use billium_core::{ProblemCode, UtcTimestamp};
use billium_execution::{
    AttemptState, ExecutionCommand, ExternalRefundRequest, ProviderOutcome, ReadRefundCapacity,
    RefundTarget, ReserveRefundHold,
};
use billium_ledger::{REFUND_POLICY_L09_PROPORTIONAL_V1, REFUND_POLICY_LEGACY_V1};
use billium_platform::ReceiptResult;
use billium_ports::{CommandBus, SemanticQuery};
use billium_store_pg::{ExecutionContext, PgExecution, PgRefundHold};

use super::{
    AUTH, PerformMode, Res, ScriptedProvider, cmd_id,
    helpers::{dispatch_refund, reserve_hold, seed_ab_allocated},
    ledger::Ledger,
    rub,
};

#[expect(clippy::too_many_arguments, reason = "scenario grouping")]
pub(super) async fn check_e51d_z58_and_decline(
    ledger: &Ledger,
    exec_legacy: &PgExecution,
    exec_l09: &PgExecution,
    holds_l09: &PgRefundHold,
    holds_legacy: &PgRefundHold,
    ctx: &ExecutionContext,
    provider: &ScriptedProvider,
    at: UtcTimestamp,
) -> Res {
    let (res, obl_a, obl_b) =
        seed_ab_allocated(ledger, exec_legacy, ctx, 100, "z58", 1, at).await?;
    let h1 = reserve_hold(
        holds_l09,
        ledger,
        200,
        "z58-h1",
        "op-z58",
        "ref-z58-1",
        10_500,
        REFUND_POLICY_L09_PROPORTIONAL_V1,
        RefundTarget::AllEligible,
    )
    .await?;

    // E51d gate: default refund/1 executor rejects L09 and SelectedLines BEFORE dispatch.
    let performs_before = provider.performs();
    let req1 = ExternalRefundRequest {
        reservation_ref: res.reservation_ref.clone(),
        source_authority: AUTH.into(),
        payment_ref: "op-z58".into(),
        operation_ref: "ref-z58-1".into(),
        policy_version: REFUND_POLICY_L09_PROPORTIONAL_V1.into(),
        amount: rub(10_500),
        target: RefundTarget::AllEligible,
        expected_hold_id: Some(h1.hold_id.clone()),
    };
    assert_eq!(
        dispatch_refund(exec_legacy, ctx, 202, "e51d-block", req1.clone(), at).await,
        Err(ProblemCode::PolicyUnknown)
    );
    let mut bad_target = req1.clone();
    bad_target.policy_version = REFUND_POLICY_LEGACY_V1.into();
    bad_target.target = RefundTarget::SelectedLines {
        obligation_refs: vec![obl_b],
    };
    assert_eq!(
        dispatch_refund(exec_legacy, ctx, 204, "e51d-target", bad_target, at).await,
        Err(ProblemCode::ValidationInvalid)
    );
    assert_eq!(provider.performs(), performs_before);

    // Z58 step 1: 10500 -> 4000 (A) + 6500 (B).
    let out1 = dispatch_refund(exec_l09, ctx, 210, "z58-d1", req1.clone(), at)
        .await
        .map_err(|p| format!("{p:?}"))?;
    assert_eq!(out1.outcome, ProviderOutcome::Confirmed);
    assert_eq!(out1.hold_state, AttemptState::Confirmed);
    assert_eq!(out1.plan.lines[0].share, rub(4_000));
    assert_eq!(out1.plan.lines[1].share, rub(6_500));
    assert_eq!(out1.free_remaining_after, rub(21_000));
    let performs_after_1 = provider.performs();
    assert_eq!(performs_after_1, performs_before + 1);

    // Replay same command_key AND new command_key -> single provider payout, same attempt_ref.
    let rep_same = dispatch_refund(exec_l09, ctx, 212, "z58-d1", req1.clone(), at)
        .await
        .map_err(|p| format!("{p:?}"))?;
    let rep_new = dispatch_refund(exec_l09, ctx, 214, "z58-d1-newkey", req1.clone(), at)
        .await
        .map_err(|p| format!("{p:?}"))?;
    assert_eq!(rep_same.attempt_ref, out1.attempt_ref);
    assert_eq!(rep_new.attempt_ref, out1.attempt_ref);
    assert_eq!(provider.performs(), performs_after_1);

    // Conflict: same command_key and new command_key with different amount -> IdempotencyConflict.
    let mut conflict = req1;
    conflict.amount = rub(10_501);
    assert_eq!(
        dispatch_refund(exec_l09, ctx, 216, "z58-d1", conflict.clone(), at).await,
        Err(ProblemCode::IdempotencyConflict)
    );
    assert_eq!(
        dispatch_refund(exec_l09, ctx, 218, "z58-d1-conflict", conflict, at).await,
        Err(ProblemCode::IdempotencyConflict)
    );

    // Z58 step 2: 7000 -> 2667 (A) + 4333 (B); remaining 5333 / 8667.
    let h2 = reserve_hold(
        holds_l09,
        ledger,
        220,
        "z58-h2",
        "op-z58",
        "ref-z58-2",
        7_000,
        REFUND_POLICY_L09_PROPORTIONAL_V1,
        RefundTarget::AllEligible,
    )
    .await?;
    let out2 = dispatch_refund(
        exec_l09,
        ctx,
        222,
        "z58-d2",
        ExternalRefundRequest {
            reservation_ref: res.reservation_ref.clone(),
            source_authority: AUTH.into(),
            payment_ref: "op-z58".into(),
            operation_ref: "ref-z58-2".into(),
            policy_version: REFUND_POLICY_L09_PROPORTIONAL_V1.into(),
            amount: rub(7_000),
            target: RefundTarget::AllEligible,
            expected_hold_id: Some(h2.hold_id),
        },
        at,
    )
    .await
    .map_err(|p| format!("{p:?}"))?;
    assert_eq!(out2.plan.lines[0].share, rub(2_667));
    assert_eq!(out2.plan.lines[1].share, rub(4_333));
    assert_eq!(out2.free_remaining_after, rub(14_000));

    // Excess 14001 rejected; exact remaining 14000 zeroes both lines.
    let excess_r = holds_l09
        .dispatch(
            &ledger.ctx,
            "z58-excess",
            ExecutionCommand {
                id: cmd_id(226)?,
                at,
                input: ReserveRefundHold {
                    source_authority: AUTH.into(),
                    payment_ref: "op-z58".into(),
                    operation_ref: "ref-z58-excess".into(),
                    amount: rub(14_001),
                    policy_version: REFUND_POLICY_L09_PROPORTIONAL_V1.into(),
                    target: RefundTarget::AllEligible,
                },
            },
        )
        .await
        .map_err(|p| p.title)?;
    assert!(matches!(
        excess_r.result,
        ReceiptResult::Refused(ref r) if r.problem == ProblemCode::RefundCapacityExceeded
    ));
    let h3 = reserve_hold(
        holds_l09,
        ledger,
        228,
        "z58-h3",
        "op-z58",
        "ref-z58-3",
        14_000,
        REFUND_POLICY_L09_PROPORTIONAL_V1,
        RefundTarget::AllEligible,
    )
    .await?;
    let out3 = dispatch_refund(
        exec_l09,
        ctx,
        230,
        "z58-d3",
        ExternalRefundRequest {
            reservation_ref: res.reservation_ref,
            source_authority: AUTH.into(),
            payment_ref: "op-z58".into(),
            operation_ref: "ref-z58-3".into(),
            policy_version: REFUND_POLICY_L09_PROPORTIONAL_V1.into(),
            amount: rub(14_000),
            target: RefundTarget::AllEligible,
            expected_hold_id: Some(h3.hold_id),
        },
        at,
    )
    .await
    .map_err(|p| format!("{p:?}"))?;
    assert_eq!(out3.free_remaining_after, rub(0));
    let snap = ledger
        .store
        .execute(
            &ledger.ctx.scope,
            ReadRefundCapacity {
                source_authority: AUTH.into(),
                payment_ref: "op-z58".into(),
            },
        )
        .await
        .map_err(|p| p.title)?;
    assert_eq!(snap.total_refundable, rub(0));
    assert_eq!(snap.current_basis[0].obligation_ref, obl_a);
    assert_eq!(snap.current_basis[0].remaining()?, rub(0));
    assert_eq!(snap.current_basis[1].remaining()?, rub(0));

    // Definitive decline releases hold once, allowing full subsequent refund.
    let (res_dec, _, _) = seed_ab_allocated(ledger, exec_legacy, ctx, 300, "dec", 2, at).await?;
    let hd = reserve_hold(
        holds_legacy,
        ledger,
        350,
        "dec-h1",
        "op-dec",
        "ref-dec-1",
        10_000,
        REFUND_POLICY_LEGACY_V1,
        RefundTarget::AllEligible,
    )
    .await?;
    provider.set_mode("ref-dec-1", PerformMode::Declined);
    let dec = dispatch_refund(
        exec_legacy,
        ctx,
        352,
        "dec-d1",
        ExternalRefundRequest {
            reservation_ref: res_dec.reservation_ref.clone(),
            source_authority: AUTH.into(),
            payment_ref: "op-dec".into(),
            operation_ref: "ref-dec-1".into(),
            policy_version: REFUND_POLICY_LEGACY_V1.into(),
            amount: rub(10_000),
            target: RefundTarget::AllEligible,
            expected_hold_id: Some(hd.hold_id),
        },
        at,
    )
    .await
    .map_err(|p| format!("{p:?}"))?;
    assert_eq!(dec.outcome, ProviderOutcome::Declined);
    assert_eq!(dec.hold_state, AttemptState::Declined);
    assert_eq!(dec.free_remaining_after, rub(31_500));

    let hd2 = reserve_hold(
        holds_legacy,
        ledger,
        356,
        "dec-h2",
        "op-dec",
        "ref-dec-2",
        31_500,
        REFUND_POLICY_LEGACY_V1,
        RefundTarget::AllEligible,
    )
    .await?;
    let ok_after = dispatch_refund(
        exec_legacy,
        ctx,
        358,
        "dec-d2",
        ExternalRefundRequest {
            reservation_ref: res_dec.reservation_ref,
            source_authority: AUTH.into(),
            payment_ref: "op-dec".into(),
            operation_ref: "ref-dec-2".into(),
            policy_version: REFUND_POLICY_LEGACY_V1.into(),
            amount: rub(31_500),
            target: RefundTarget::AllEligible,
            expected_hold_id: Some(hd2.hold_id),
        },
        at,
    )
    .await
    .map_err(|p| format!("{p:?}"))?;
    assert_eq!(ok_after.outcome, ProviderOutcome::Confirmed);
    assert_eq!(ok_after.free_remaining_after, rub(0));
    Ok(())
}
