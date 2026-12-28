use billium_core::ProblemCode;
use billium_execution::{ExecutionCommand, RefundTarget, ReserveRefundHold};
use billium_ledger::{
    PaymentObservationResult, REFUND_POLICY_L09_PROPORTIONAL_V1, REFUND_POLICY_LEGACY_V1,
    ReallocationMode,
};
use billium_ports::CommandBus;
use billium_store_pg::{ConfirmedRefundReallocationRequest, PgRefundHold, PgRefundReallocator};
use serde_json::Value;

use super::{
    AUTHORITY, Res, alloc_count,
    allocation_fixture::read_dist,
    into_reallocated,
    ledger::Ledger,
    ledger_fixture::{accepted, id},
    line_pair, next_obs_seq, observe_rev, reserve_and_confirm_hold, rub, seed_ordered_ab,
};

pub(super) async fn verify_z73_and_z58(ledger: &Ledger) -> Res<()> {
    let legacy_reallocator = PgRefundReallocator::new(ledger.store.clone(), AUTHORITY);
    let l09_reallocator = PgRefundReallocator::with_approved_policy(
        ledger.store.clone(),
        AUTHORITY,
        REFUND_POLICY_L09_PROPORTIONAL_V1,
    )?;

    // Z73 independent copies: A->B vs B->A under refund/1 (LIFO) vs approved L09.
    for (tag, seq, b_first, exp_lifo) in [
        ("z73-lifo-ab", 100_u64, false, (12_000, 9_000)),
        ("z73-lifo-ba", 140_u64, true, (1_500, 19_500)),
    ] {
        let (inv, intent, op, obl_a, obl_b, _) = seed_ordered_ab(ledger, seq, tag, b_first).await?;
        assert!(matches!(
            observe_rev(ledger, next_obs_seq(), &intent, &op, 2, "315.00", "105.00").await?,
            PaymentObservationResult::Applied(_)
        ));
        // Before L09 approval, requesting L09 fails closed with 0 mutations.
        let before = alloc_count(ledger, &op).await?;
        let denied = legacy_reallocator
            .reconcile(
                &ledger.ctx,
                id(seq + 20)?,
                &format!("k-{tag}-denied"),
                ledger.at,
                &ConfirmedRefundReallocationRequest {
                    payment_ref: op.clone(),
                    expected_refunded_minor: Some(10_500),
                    policy_version: REFUND_POLICY_L09_PROPORTIONAL_V1.into(),
                    mode: ReallocationMode::Reversal,
                },
            )
            .await;
        assert_eq!(denied, Err(ProblemCode::PolicyUnknown));
        assert_eq!(alloc_count(ledger, &op).await?, before);

        // Approved legacy refund/1 releases LIFO.
        let out = legacy_reallocator
            .reconcile(
                &ledger.ctx,
                id(seq + 21)?,
                &format!("k-{tag}-ok"),
                ledger.at,
                &ConfirmedRefundReallocationRequest {
                    payment_ref: op.clone(),
                    expected_refunded_minor: Some(10_500),
                    policy_version: REFUND_POLICY_LEGACY_V1.into(),
                    mode: ReallocationMode::Reversal,
                },
            )
            .await?;
        let receipt = into_reallocated(out)?;
        assert!(!receipt.replayed);
        assert_eq!(
            accepted(&receipt)?.decode::<Value>()?["excess_minor"],
            "10500"
        );
        let (a, b) = line_pair(ledger, &inv, &obl_a, &obl_b).await?;
        assert_eq!((a, b, a + b), (exp_lifo.0, exp_lifo.1, 21_000));
    }

    // Z73 independent copies under approved L09: both A->B and B->A leave (8000, 13000), sum 21000.
    let mut z58_coords = None;
    for (tag, seq, b_first) in [
        ("z73-l09-ab", 200_u64, false),
        ("z73-l09-ba", 240_u64, true),
    ] {
        let (inv, intent, op, obl_a, obl_b, _) = seed_ordered_ab(ledger, seq, tag, b_first).await?;
        reserve_and_confirm_hold(
            ledger,
            REFUND_POLICY_L09_PROPORTIONAL_V1,
            seq + 20,
            &op,
            &format!("ref-{tag}-1"),
            10_500,
            RefundTarget::AllEligible,
        )
        .await?;
        assert!(matches!(
            observe_rev(ledger, next_obs_seq(), &intent, &op, 2, "315.00", "105.00").await?,
            PaymentObservationResult::Applied(_)
        ));
        let key = format!("k-{tag}-r1");
        let out = l09_reallocator
            .reconcile(
                &ledger.ctx,
                id(seq + 25)?,
                &key,
                ledger.at,
                &ConfirmedRefundReallocationRequest {
                    payment_ref: op.clone(),
                    expected_refunded_minor: Some(10_500),
                    policy_version: REFUND_POLICY_L09_PROPORTIONAL_V1.into(),
                    mode: ReallocationMode::Reversal,
                },
            )
            .await?;
        let receipt = into_reallocated(out)?;
        assert!(!receipt.replayed);
        let body: Value = accepted(&receipt)?.decode()?;
        assert_eq!(body["excess_minor"], "10500");
        assert_eq!(body["reversals"].as_array().map(Vec::len), Some(2));
        let (a, b) = line_pair(ledger, &inv, &obl_a, &obl_b).await?;
        assert_eq!((a, b, a + b), (8_000, 13_000, 21_000));
        if !b_first {
            z58_coords = Some((inv, intent, op, obl_a, obl_b, key, receipt.id));
        }
    }

    // Z58 continuation on L09 A->B: replay R1, then R2=7000 -> (5333, 8667), stale total rejected,
    // lost-response replay of R1 after R2, excess 14001 rejected, exact 14000 -> (0, 0).
    let (inv, intent, op, obl_a, obl_b, first_refund_key, first_refund_id) =
        z58_coords.ok_or("z58 coords")?;
    let rows_after_first = alloc_count(ledger, &op).await?;

    // Replay first refund with same command key: idempotent, 0 new rows.
    let first_replay = l09_reallocator
        .reconcile(
            &ledger.ctx,
            id(300)?,
            &first_refund_key,
            ledger.at,
            &ConfirmedRefundReallocationRequest {
                payment_ref: op.clone(),
                expected_refunded_minor: Some(10_500),
                policy_version: REFUND_POLICY_L09_PROPORTIONAL_V1.into(),
                mode: ReallocationMode::Reversal,
            },
        )
        .await?;
    let first_receipt = into_reallocated(first_replay)?;
    assert!(first_receipt.replayed && first_receipt.id == first_refund_id);
    assert_eq!(alloc_count(ledger, &op).await?, rows_after_first);

    // Second refund = 7000 (shares 2667, 4333 -> remaining 5333, 8667).
    reserve_and_confirm_hold(
        ledger,
        REFUND_POLICY_L09_PROPORTIONAL_V1,
        305,
        &op,
        "ref-z58-2",
        7_000,
        RefundTarget::AllEligible,
    )
    .await?;
    assert!(matches!(
        observe_rev(ledger, next_obs_seq(), &intent, &op, 3, "315.00", "175.00").await?,
        PaymentObservationResult::Applied(_)
    ));
    let second_refund = l09_reallocator
        .reconcile(
            &ledger.ctx,
            id(310)?,
            "k-z58-r2",
            ledger.at,
            &ConfirmedRefundReallocationRequest {
                payment_ref: op.clone(),
                expected_refunded_minor: Some(17_500),
                policy_version: REFUND_POLICY_L09_PROPORTIONAL_V1.into(),
                mode: ReallocationMode::Reversal,
            },
        )
        .await?;
    let second_receipt = into_reallocated(second_refund)?;
    assert_eq!(
        accepted(&second_receipt)?.decode::<Value>()?["excess_minor"],
        "7000"
    );
    assert_eq!(
        line_pair(ledger, &inv, &obl_a, &obl_b).await?,
        (5_333, 8_667)
    );

    // Stale cumulative total (10500) under a new command key after second refund (17500) fails closed.
    let rows_after_second = alloc_count(ledger, &op).await?;
    let stale = l09_reallocator
        .reconcile(
            &ledger.ctx,
            id(312)?,
            "k-z58-stale-10500",
            ledger.at,
            &ConfirmedRefundReallocationRequest {
                payment_ref: op.clone(),
                expected_refunded_minor: Some(10_500),
                policy_version: REFUND_POLICY_L09_PROPORTIONAL_V1.into(),
                mode: ReallocationMode::Reversal,
            },
        )
        .await;
    assert_eq!(stale, Err(ProblemCode::ValidationInvalid));
    assert_eq!(alloc_count(ledger, &op).await?, rows_after_second);

    // Lost-response replay of the first refund's original command key AFTER the second refund still replays cleanly.
    let late_first_replay = l09_reallocator
        .reconcile(
            &ledger.ctx,
            id(313)?,
            &first_refund_key,
            ledger.at,
            &ConfirmedRefundReallocationRequest {
                payment_ref: op.clone(),
                expected_refunded_minor: Some(10_500),
                policy_version: REFUND_POLICY_L09_PROPORTIONAL_V1.into(),
                mode: ReallocationMode::Reversal,
            },
        )
        .await?;
    let late = into_reallocated(late_first_replay)?;
    assert!(late.replayed && late.id == first_refund_id);
    assert_eq!(alloc_count(ledger, &op).await?, rows_after_second);

    // Excess 14001 rejected; exact remainder 14000 leaves (0, 0) and reopened debt (12000, 19500).
    let hold_svc = PgRefundHold::with_approved_policy(
        ledger.store.clone(),
        REFUND_POLICY_L09_PROPORTIONAL_V1,
    )?;
    let over = hold_svc
        .dispatch(
            &ledger.ctx,
            "hold-z58-over",
            ExecutionCommand {
                id: id(315)?,
                at: ledger.at,
                input: ReserveRefundHold {
                    source_authority: AUTHORITY.into(),
                    payment_ref: op.clone(),
                    operation_ref: "ref-z58-over".into(),
                    amount: rub(14_001)?,
                    policy_version: REFUND_POLICY_L09_PROPORTIONAL_V1.into(),
                    target: RefundTarget::AllEligible,
                },
            },
        )
        .await
        .map_err(|p| p.title)?;
    assert_eq!(accepted(&over), Err(ProblemCode::RefundCapacityExceeded));

    reserve_and_confirm_hold(
        ledger,
        REFUND_POLICY_L09_PROPORTIONAL_V1,
        320,
        &op,
        "ref-z58-3",
        14_000,
        RefundTarget::AllEligible,
    )
    .await?;
    assert!(matches!(
        observe_rev(ledger, next_obs_seq(), &intent, &op, 4, "315.00", "315.00").await?,
        PaymentObservationResult::Applied(_)
    ));
    let final_refund = l09_reallocator
        .reconcile(
            &ledger.ctx,
            id(325)?,
            "k-z58-r3",
            ledger.at,
            &ConfirmedRefundReallocationRequest {
                payment_ref: op.clone(),
                expected_refunded_minor: Some(31_500),
                policy_version: REFUND_POLICY_L09_PROPORTIONAL_V1.into(),
                mode: ReallocationMode::Reversal,
            },
        )
        .await?;
    let final_receipt = into_reallocated(final_refund)?;
    assert_eq!(
        accepted(&final_receipt)?.decode::<Value>()?["excess_minor"],
        "14000"
    );
    assert_eq!(line_pair(ledger, &inv, &obl_a, &obl_b).await?, (0, 0));

    // Confirm reopened debt fate on Reversal (remaining = 12000, 19500; refunded = 12000, 19500).
    let dist_rev = read_dist(&ledger.store, &ledger.ctx.scope, &inv, None).await?;
    let remaining = |obl: &str| {
        dist_rev
            .lines
            .iter()
            .find(|l| l.obligation_ref == obl)
            .map(|l| (l.remaining.minor, l.refunded.minor))
    };
    assert_eq!(
        (remaining(&obl_a), remaining(&obl_b)),
        (Some((12_000, 12_000)), Some((19_500, 19_500)))
    );

    // Confirm CreditNote mode on an issued invoice closes reopened debt in the same transaction.
    let (cn_inv, cn_intent, cn_op, cn_a, cn_b, _) =
        seed_ordered_ab(ledger, 360, "z58-cn", false).await?;
    reserve_and_confirm_hold(
        ledger,
        REFUND_POLICY_L09_PROPORTIONAL_V1,
        380,
        &cn_op,
        "ref-z58-cn-1",
        10_500,
        RefundTarget::AllEligible,
    )
    .await?;
    assert!(matches!(
        observe_rev(
            ledger,
            next_obs_seq(),
            &cn_intent,
            &cn_op,
            2,
            "315.00",
            "105.00"
        )
        .await?,
        PaymentObservationResult::Applied(_)
    ));
    let cn_out = l09_reallocator
        .reconcile(
            &ledger.ctx,
            id(385)?,
            "k-z58-cn-1",
            ledger.at,
            &ConfirmedRefundReallocationRequest {
                payment_ref: cn_op,
                expected_refunded_minor: Some(10_500),
                policy_version: REFUND_POLICY_L09_PROPORTIONAL_V1.into(),
                mode: ReallocationMode::CreditNote,
            },
        )
        .await?;
    let cn_rec = into_reallocated(cn_out)?;
    let cn_body: Value = accepted(&cn_rec)?.decode()?;
    assert_eq!(cn_body["credit_notes"].as_array().map(Vec::len), Some(2));
    assert_eq!(
        line_pair(ledger, &cn_inv, &cn_a, &cn_b).await?,
        (8_000, 13_000)
    );
    let dist_cn = read_dist(&ledger.store, &ledger.ctx.scope, &cn_inv, None).await?;
    assert!(dist_cn.lines.iter().all(|l| l.remaining.minor == 0));
    assert_eq!(
        dist_cn
            .lines
            .iter()
            .map(|l| (l.obligation_ref.as_str(), l.credited.minor))
            .collect::<Vec<_>>(),
        vec![(cn_a.as_str(), 4_000), (cn_b.as_str(), 6_500)]
    );
    Ok(())
}
