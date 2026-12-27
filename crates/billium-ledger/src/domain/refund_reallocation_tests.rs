use super::*;

fn rub() -> CurrencyCode {
    CurrencyCode::parse("RUB").expect("RUB")
}

fn alloc(id: &str, obl: &str, placed: i64, seq: i64) -> ActiveAllocationLine {
    ActiveAllocationLine {
        allocation_id: id.into(),
        obligation_ref: obl.into(),
        placed_minor: placed,
        posted_seq: seq,
    }
}

#[test]
fn z62_and_free_cash_return_noop_without_invoking_reallocation() {
    let z62 = RefundReallocationContext {
        currency: rub(),
        captured_minor: 100_000,
        observed_refunded_minor: 25_000,
        expected_refunded_minor: Some(25_000),
        allocated_minor: 0,
        confirmed_holds_total_minor: 25_000,
        pending_holds_total_minor: 0,
        policy_version: REFUND_POLICY_LEGACY_V1.into(),
        approved_policy_version: REFUND_POLICY_LEGACY_V1.into(),
        active_allocations: vec![],
        hold_line_shares: vec![],
    };
    assert_eq!(
        plan_confirmed_refund_reallocation(&z62),
        Ok(RefundReallocationPlan::NoOp {
            excess_minor: 0,
            free_remaining_minor: 75_000,
            observed_refunded_minor: 25_000,
        })
    );
}

#[test]
fn z73_compares_lifo_orders_against_order_independent_l09_and_blocks_unapproved() {
    let ab = vec![
        alloc("alc-a", "obl-a", 12_000, 1),
        alloc("alc-b", "obl-b", 19_500, 2),
    ];
    let ba = vec![
        alloc("alc-b", "obl-b", 19_500, 1),
        alloc("alc-a", "obl-a", 12_000, 2),
    ];

    // Unapproved L09 fails closed.
    let unapproved = RefundReallocationContext {
        currency: rub(),
        captured_minor: 31_500,
        observed_refunded_minor: 10_500,
        expected_refunded_minor: Some(10_500),
        allocated_minor: 31_500,
        confirmed_holds_total_minor: 10_500,
        pending_holds_total_minor: 0,
        policy_version: REFUND_POLICY_L09_PROPORTIONAL_V1.into(),
        approved_policy_version: REFUND_POLICY_LEGACY_V1.into(),
        active_allocations: ab.clone(),
        hold_line_shares: vec![],
    };
    assert_eq!(
        plan_confirmed_refund_reallocation(&unapproved),
        Err(ProblemCode::PolicyUnknown)
    );

    // LIFO refund/1 depends on posting order: A->B leaves (12000, 9000); B->A leaves (1500, 19500).
    let lifo_ab = plan_confirmed_refund_reallocation(&RefundReallocationContext {
        policy_version: REFUND_POLICY_LEGACY_V1.into(),
        ..unapproved.clone()
    })
    .expect("lifo ab");
    let RefundReallocationPlan::Release { steps, .. } = lifo_ab else {
        panic!("expected release");
    };
    assert_eq!(steps.len(), 1);
    assert_eq!(
        (
            steps[0].obligation_ref.as_str(),
            steps[0].released_minor,
            steps[0].remainder_minor
        ),
        ("obl-b", 10_500, 9_000)
    );

    let lifo_ba = plan_confirmed_refund_reallocation(&RefundReallocationContext {
        policy_version: REFUND_POLICY_LEGACY_V1.into(),
        active_allocations: ba.clone(),
        ..unapproved.clone()
    })
    .expect("lifo ba");
    let RefundReallocationPlan::Release { steps, .. } = lifo_ba else {
        panic!("expected release");
    };
    assert_eq!(steps.len(), 1);
    assert_eq!(
        (
            steps[0].obligation_ref.as_str(),
            steps[0].released_minor,
            steps[0].remainder_minor
        ),
        ("obl-a", 10_500, 1_500)
    );

    // Approved L09 gives (8000, 13000) regardless of posting order.
    let shares = vec![
        ConfirmedHoldShare {
            obligation_ref: "obl-a".into(),
            confirmed_minor: 4_000,
            already_released_minor: 0,
        },
        ConfirmedHoldShare {
            obligation_ref: "obl-b".into(),
            confirmed_minor: 6_500,
            already_released_minor: 0,
        },
    ];
    for active in [ab, ba] {
        let l09 = plan_confirmed_refund_reallocation(&RefundReallocationContext {
            approved_policy_version: REFUND_POLICY_L09_PROPORTIONAL_V1.into(),
            active_allocations: active,
            hold_line_shares: shares.clone(),
            ..unapproved.clone()
        })
        .expect("l09");
        let RefundReallocationPlan::Release {
            steps,
            excess_minor,
            ..
        } = l09
        else {
            panic!("expected release");
        };
        assert_eq!(excess_minor, 10_500);
        assert_eq!(steps[0].remainder_minor, 8_000);
        assert_eq!(steps[1].remainder_minor, 13_000);
    }
}

#[test]
fn rejects_stale_cumulative_total_and_hold_mismatch() {
    let base = RefundReallocationContext {
        currency: rub(),
        captured_minor: 31_500,
        observed_refunded_minor: 17_500,
        expected_refunded_minor: Some(10_500),
        allocated_minor: 21_000,
        confirmed_holds_total_minor: 17_500,
        pending_holds_total_minor: 0,
        policy_version: REFUND_POLICY_L09_PROPORTIONAL_V1.into(),
        approved_policy_version: REFUND_POLICY_L09_PROPORTIONAL_V1.into(),
        active_allocations: vec![
            alloc("alc-a", "obl-a", 8_000, 3),
            alloc("alc-b", "obl-b", 13_000, 4),
        ],
        hold_line_shares: vec![
            ConfirmedHoldShare {
                obligation_ref: "obl-a".into(),
                confirmed_minor: 6_667,
                already_released_minor: 4_000,
            },
            ConfirmedHoldShare {
                obligation_ref: "obl-b".into(),
                confirmed_minor: 10_833,
                already_released_minor: 6_500,
            },
        ],
    };
    assert_eq!(
        plan_confirmed_refund_reallocation(&base),
        Err(ProblemCode::ValidationInvalid)
    );

    let mismatch = RefundReallocationContext {
        expected_refunded_minor: Some(17_500),
        confirmed_holds_total_minor: 10_500,
        ..base
    };
    assert_eq!(
        plan_confirmed_refund_reallocation(&mismatch),
        Err(ProblemCode::RecoveryRequired)
    );
}
