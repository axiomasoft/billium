use super::*;
use crate::{AttemptState, MerchantRevision, PaymentIntent, RefundCapacityState, WriterLease};
use billium_core::{CurrencyCode, DecimalId, PrefixedUlid, UtcTimestamp};
use billium_platform::ExecutionRoute;

fn rub(minor: i64) -> Money {
    Money::new(minor, CurrencyCode::parse("RUB").expect("RUB"))
}

fn usd(minor: i64) -> Money {
    Money::new(minor, CurrencyCode::parse("USD").expect("USD"))
}

fn line(obligation_ref: &str, confirmed: i64, refunded: i64, held: i64) -> RefundLineBasis {
    RefundLineBasis {
        obligation_ref: obligation_ref.into(),
        confirmed: rub(confirmed),
        refunded: rub(refunded),
        held: rub(held),
    }
}

fn l09_req(op: &str, amount: i64, target: RefundTarget) -> RefundAllocationRequest {
    RefundAllocationRequest {
        operation_ref: op.into(),
        amount: rub(amount),
        policy: RefundAllocationPolicy::ProportionalRemainingL09,
        target,
    }
}

fn shares_of(plan: &RefundAllocationPlan) -> Vec<(&str, i64, i64)> {
    plan.lines
        .iter()
        .map(|l| {
            (
                l.obligation_ref.as_str(),
                l.share.minor,
                l.remaining_after.minor,
            )
        })
        .collect()
}

fn sample_reservation(total_minor: i64) -> Reservation {
    Reservation {
        reservation_ref: PrefixedUlid::parse("res_01J00000000000000000000001").expect("ulid"),
        intent: PaymentIntent {
            source_context: "portal-order".into(),
            intent_ref: "int-q8".into(),
            operation_ref: "op-pay-q8".into(),
            merchant_revision_ref: "mrev-1".into(),
            money: rub(total_minor),
        },
        admission: WriterLease {
            lease_ref: "lease-1".into(),
            owner_session_ref: "sess-1".into(),
            authority_epoch: DecimalId::new(1).expect("epoch"),
            expires_at: UtcTimestamp::parse("2026-12-31T23:59:59Z").expect("ts"),
            merchant: MerchantRevision {
                account_ref: "macc-1".into(),
                revision_ref: "mrev-1".into(),
                route: ExecutionRoute {
                    executor_ref: "exec-1".into(),
                    routing_epoch: DecimalId::new(1).expect("epoch"),
                },
                credential_revision_ref: "crev-1".into(),
                credential_ref: "secret://vault/macc-1".into(),
                driver_ref: "drv-1".into(),
                qualification_evidence_ref: "qual-1".into(),
            },
        },
    }
}

#[test]
fn z58_sequential_refunds_replay_overflow_rejection_and_exact_exhaustion() {
    let mut state = RefundCapacityState::from_confirmed(&[
        line("obl_B", 19_500, 0, 0),
        line("obl_A", 12_000, 0, 0),
    ])
    .expect("valid confirmed lines");

    let req1 = l09_req("ref-z58-1", 10_500, RefundTarget::AllEligible);
    let (plan1, replayed1) = state.reserve_refund(&req1).expect("first refund");
    assert!(!replayed1);
    assert_eq!(
        shares_of(&plan1),
        vec![("obl_A", 4_000, 8_000), ("obl_B", 6_500, 13_000)]
    );
    assert_eq!(
        (plan1.total_capacity_before, plan1.total_capacity_after),
        (rub(31_500), rub(21_000))
    );
    state.confirm_refund("ref-z58-1").expect("confirm first");

    let req2 = l09_req("ref-z58-2", 7_000, RefundTarget::AllEligible);
    let (plan2, replayed2) = state.reserve_refund(&req2).expect("second refund");
    assert!(!replayed2);
    assert_eq!(
        shares_of(&plan2),
        vec![("obl_A", 2_667, 5_333), ("obl_B", 4_333, 8_667)]
    );
    state.confirm_refund("ref-z58-2").expect("confirm second");

    let snap = state.current_basis().expect("basis");
    assert_eq!(snap[0].remaining().expect("rem A"), rub(5_333));
    assert_eq!(snap[1].remaining().expect("rem B"), rub(8_667));

    // Replay first request returns original breakdown without changing remainders.
    let (replay_plan, replayed) = state.reserve_refund(&req1).expect("replay first");
    assert!(replayed);
    assert_eq!(replay_plan, plan1);
    assert_eq!(state.current_basis().expect("basis"), snap);
    assert_eq!(state.adjustments().len(), 2);

    // Exceeding remaining capacity (14001 > 14000) is rejected with unchanged distribution.
    assert_eq!(
        state.reserve_refund(&l09_req("ref-z58-over", 14_001, RefundTarget::AllEligible)),
        Err(ProblemCode::RefundCapacityExceeded)
    );
    assert_eq!(state.current_basis().expect("basis"), snap);

    // Exact remaining refund (14000) drives both remainders to zero.
    let (plan3, replayed3) = state
        .reserve_refund(&l09_req("ref-z58-exact", 14_000, RefundTarget::AllEligible))
        .expect("exact remaining");
    assert!(!replayed3);
    assert_eq!(
        shares_of(&plan3),
        vec![("obl_A", 5_333, 0), ("obl_B", 8_667, 0)]
    );
    state
        .confirm_refund("ref-z58-exact")
        .expect("confirm exact");

    let final_basis = state.current_basis().expect("final basis");
    assert_eq!(state.provider_capacity().expect("cap").refundable, 0);
    assert_eq!(
        state.reserve_refund(&l09_req("ref-z58-extra", 1, RefundTarget::AllEligible)),
        Err(ProblemCode::RefundCapacityExceeded)
    );
    assert_eq!(state.current_basis().expect("unchanged"), final_basis);
}

#[test]
fn z59_order_independence_single_kopeck_and_conflict_preserves_remainders() {
    let permutations = [
        [
            line("obl_A", 450, 0, 0),
            line("obl_B", 450, 0, 0),
            line("obl_C", 100, 0, 0),
        ],
        [
            line("obl_A", 450, 0, 0),
            line("obl_C", 100, 0, 0),
            line("obl_B", 450, 0, 0),
        ],
        [
            line("obl_B", 450, 0, 0),
            line("obl_A", 450, 0, 0),
            line("obl_C", 100, 0, 0),
        ],
        [
            line("obl_B", 450, 0, 0),
            line("obl_C", 100, 0, 0),
            line("obl_A", 450, 0, 0),
        ],
        [
            line("obl_C", 100, 0, 0),
            line("obl_A", 450, 0, 0),
            line("obl_B", 450, 0, 0),
        ],
        [
            line("obl_C", 100, 0, 0),
            line("obl_B", 450, 0, 0),
            line("obl_A", 450, 0, 0),
        ],
    ];
    let req5 = l09_req("ref-z59-1", 5, RefundTarget::AllEligible);
    let req1 = l09_req("ref-z59-2", 1, RefundTarget::AllEligible);

    for perm in &permutations {
        let p1 = allocate_refund_over_remaining(perm, &req5).expect("plan 5");
        assert_eq!(
            shares_of(&p1),
            vec![("obl_A", 2, 448), ("obl_B", 2, 448), ("obl_C", 1, 99)]
        );

        let mut state = RefundCapacityState::from_confirmed(perm).expect("state");
        assert_eq!(state.reserve_refund(&req5).expect("reserve 5").0, p1);
        state.confirm_refund("ref-z59-1").expect("confirm 5");

        let (s2, _) = state.reserve_refund(&req1).expect("reserve 1");
        assert_eq!(
            shares_of(&s2),
            vec![("obl_A", 1, 447), ("obl_B", 0, 448), ("obl_C", 0, 99)]
        );
        state.confirm_refund("ref-z59-2").expect("confirm 1");

        let before = state.current_basis().expect("basis");
        assert_eq!(
            state.reserve_refund(&l09_req("ref-z59-2", 2, RefundTarget::AllEligible)),
            Err(ProblemCode::IdempotencyConflict)
        );
        let after = state.current_basis().expect("basis after conflict");
        assert_eq!(after, before);
        let rem: Vec<i64> = after
            .iter()
            .map(|l| l.remaining().expect("rem").minor)
            .collect();
        assert_eq!(rem, vec![447, 448, 99]);
    }
}

#[test]
fn z60_targeted_refund_holds_line_blocks_launch_and_reads_separately_from_original() {
    let mut state = RefundCapacityState::from_confirmed(&[
        line("obl_A", 12_000, 0, 0),
        line("obl_B", 19_500, 0, 0),
    ])
    .expect("confirmed E48 lines");

    let target_b = RefundTarget::SelectedLines {
        obligation_refs: vec!["obl_B".into()],
    };
    let (plan, replayed) = state
        .reserve_refund(&l09_req("ref-z60-b", 19_500, target_b.clone()))
        .expect("reserve B");
    assert!(!replayed);
    assert_eq!(
        shares_of(&plan),
        vec![("obl_A", 0, 12_000), ("obl_B", 19_500, 0)]
    );
    assert_eq!(plan.eligible_capacity_before, rub(19_500));

    // Pending hold: B is held and cannot launch; A still has 12000 available.
    let pending_basis = state.current_basis().expect("pending basis");
    assert_eq!(pending_basis[0].remaining().expect("A rem"), rub(12_000));
    assert_eq!(
        (pending_basis[1].held, pending_basis[1].refunded),
        (rub(19_500), rub(0))
    );
    assert!(state.can_issue_line("obl_A").expect("A can issue"));
    assert!(!state.can_issue_line("obl_B").expect("B blocked by hold"));

    // Concurrent second refund on B is rejected without mutating distribution.
    assert_eq!(
        state.reserve_refund(&l09_req("ref-z60-b-second", 1, target_b.clone())),
        Err(ProblemCode::RefundCapacityExceeded)
    );
    assert_eq!(state.current_basis().expect("unchanged"), pending_basis);

    // Confirm pending refund: 1 confirmed refund, B stays blocked, original & adjustment separate.
    assert_eq!(
        state.confirm_refund("ref-z60-b").expect("confirm B").state,
        AttemptState::Confirmed
    );
    assert_eq!(state.adjustments().len(), 1);
    assert!(!state.can_issue_line("obl_B").expect("B still blocked"));
    assert!(state.can_issue_line("obl_A").expect("A still available"));
    assert_eq!(state.original_distribution()[1].confirmed, rub(19_500));
    assert_eq!(state.original_distribution()[1].refunded, rub(0));
    assert_eq!(state.adjustments()[0].plan.requested, rub(19_500));

    // Declined pending refund releases held capacity once and cannot later confirm.
    let mut declined = RefundCapacityState::from_confirmed(&[
        line("obl_A", 12_000, 0, 0),
        line("obl_B", 19_500, 0, 0),
    ])
    .expect("confirmed");
    declined
        .reserve_refund(&l09_req("ref-z60-b", 19_500, target_b))
        .expect("hold B");
    declined.decline_refund("ref-z60-b").expect("decline B");
    assert!(declined.can_issue_line("obl_B").expect("released"));
    assert_eq!(
        declined.provider_capacity().expect("cap").refundable,
        31_500
    );
    assert_eq!(
        declined.confirm_refund("ref-z60-b"),
        Err(ProblemCode::IdempotencyConflict)
    );
}

#[test]
fn z73_l09_is_explicitly_separate_from_legacy_refund_v1() {
    let ab = [line("obl_A", 12_000, 0, 0), line("obl_B", 19_500, 0, 0)];
    let ba = [line("obl_B", 19_500, 0, 0), line("obl_A", 12_000, 0, 0)];

    let legacy_req = RefundAllocationRequest {
        operation_ref: "ref-z73-legacy".into(),
        amount: rub(10_500),
        policy: RefundAllocationPolicy::LegacyRefundV1,
        target: RefundTarget::AllEligible,
    };
    assert_eq!(
        allocate_refund_over_remaining(&ab, &legacy_req),
        Err(ProblemCode::PolicyUnknown)
    );
    assert_eq!(
        RefundAllocationPolicy::parse("refund/1"),
        Ok(RefundAllocationPolicy::LegacyRefundV1)
    );
    assert_eq!(
        RefundAllocationPolicy::parse("l09_proportional_remaining/1"),
        Ok(RefundAllocationPolicy::ProportionalRemainingL09)
    );
    assert_eq!(
        RefundAllocationPolicy::parse("unknown/9"),
        Err(ProblemCode::PolicyUnknown)
    );

    let l09 = l09_req("ref-z73-l09", 10_500, RefundTarget::AllEligible);
    let plan_ab = allocate_refund_over_remaining(&ab, &l09).expect("L09 AB");
    let plan_ba = allocate_refund_over_remaining(&ba, &l09).expect("L09 BA");
    assert_eq!(plan_ab, plan_ba);
    assert_eq!(
        shares_of(&plan_ab),
        vec![("obl_A", 4_000, 8_000), ("obl_B", 6_500, 13_000)]
    );
    assert_eq!(plan_ab.total_capacity_after, rub(21_000));
}

#[test]
fn guards_zero_remaining_overflow_provider_operation_and_invalid_inputs() {
    let mixed = [line("obl_A", 1_000, 1_000, 0), line("obl_B", 500, 100, 100)];
    let plan = allocate_refund_over_remaining(
        &mixed,
        &l09_req("ref-mixed", 300, RefundTarget::AllEligible),
    )
    .expect("exact remaining on B");
    assert_eq!(shares_of(&plan), vec![("obl_A", 0, 0), ("obl_B", 300, 0)]);

    // Overflow in refunded + held or aggregate capacity fails cleanly without panic.
    let req = l09_req("ref-ovf", 10, RefundTarget::AllEligible);
    assert_eq!(
        allocate_refund_over_remaining(&[line("obl_A", i64::MAX, i64::MAX, 1)], &req),
        Err(ProblemCode::ValidationInvalid)
    );
    assert_eq!(
        allocate_refund_over_remaining(
            &[line("obl_A", i64::MAX, 0, 0), line("obl_B", 1, 0, 0)],
            &req
        ),
        Err(ProblemCode::ValidationInvalid)
    );

    // Unknown target, currency mismatch, non-positive amount.
    let basis = [line("obl_A", 1_000, 0, 0)];
    assert_eq!(
        allocate_refund_over_remaining(
            &basis,
            &l09_req(
                "ref-unk",
                100,
                RefundTarget::SelectedLines {
                    obligation_refs: vec!["obl_MISSING".into()]
                }
            )
        ),
        Err(ProblemCode::ReferenceUnknown)
    );
    assert_eq!(
        allocate_refund_over_remaining(
            &basis,
            &RefundAllocationRequest {
                operation_ref: "ref-usd".into(),
                amount: usd(100),
                policy: RefundAllocationPolicy::ProportionalRemainingL09,
                target: RefundTarget::AllEligible,
            }
        ),
        Err(ProblemCode::MoneyCurrencyMismatch)
    );
    assert_eq!(
        allocate_refund_over_remaining(&basis, &l09_req("ref-zero", 0, RefundTarget::AllEligible)),
        Err(ProblemCode::ValidationInvalid)
    );

    // Integration with ProviderOperation::validate and Reservation.
    let root = sample_reservation(31_500);
    let valid_op = ProviderOperation {
        reservation_ref: root.reservation_ref.clone(),
        operation_ref: "ref-op-1".into(),
        action: PaymentAction::Refund,
        money: rub(10_500),
    };
    let ab = [line("obl_A", 12_000, 0, 0), line("obl_B", 19_500, 0, 0)];
    let op_plan = validate_and_plan_refund(
        &root,
        &valid_op,
        &ab,
        RefundAllocationPolicy::ProportionalRemainingL09,
        RefundTarget::AllEligible,
    )
    .expect("valid provider refund operation");
    assert_eq!(
        shares_of(&op_plan),
        vec![("obl_A", 4_000, 8_000), ("obl_B", 6_500, 13_000)]
    );

    let over_op = ProviderOperation {
        money: rub(31_501),
        ..valid_op
    };
    assert_eq!(
        validate_and_plan_refund(
            &root,
            &over_op,
            &ab,
            RefundAllocationPolicy::ProportionalRemainingL09,
            RefundTarget::AllEligible,
        ),
        Err(ProblemCode::RefundCapacityExceeded)
    );
}
