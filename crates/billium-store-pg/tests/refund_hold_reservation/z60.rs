use std::error::Error;

use billium_core::ProblemCode;
use billium_execution::{
    AttemptState, RefundHoldOutcome, RefundHoldRecord, RefundTarget, ReserveRefundHold,
    SettleRefundHold,
};
use billium_ledger::{REFUND_POLICY_L09_PROPORTIONAL_V1, REFUND_POLICY_LEGACY_V1};
use billium_store_pg::PgRefundHold;

use super::{
    Ledger, allocate_line,
    allocation_fixture::AUTHORITY,
    observe_paid, reserve, rub,
    scenarios::{rem_of, share_of},
    seed_ab, settle, snapshot,
};

pub(super) async fn run_z60_and_concurrency(
    ledger: &Ledger,
    l09: &PgRefundHold,
) -> Result<RefundHoldRecord, Box<dyn Error>> {
    seed_ab(ledger, 300, "z60", "obl-z60-a", "obl-z60-b", "int-z60").await?;
    observe_paid(ledger, 4, "int-z60", "pay-z60", 1, "315.00").await?;
    allocate_line(ledger, 320, "alc-z60-a", "pay-z60", "obl-z60-a", rub(12000)).await?;
    allocate_line(ledger, 321, "alc-z60-b", "pay-z60", "obl-z60-b", rub(19500)).await?;

    // Targeted refund on B for 19500 before launch.
    let (_, hold_b) = reserve(
        l09,
        ledger,
        330,
        "k-z60-b",
        ReserveRefundHold {
            source_authority: AUTHORITY.into(),
            payment_ref: "pay-z60".into(),
            operation_ref: "ref-z60-b".into(),
            amount: rub(19500),
            policy_version: REFUND_POLICY_L09_PROPORTIONAL_V1.into(),
            target: RefundTarget::SelectedLines {
                obligation_refs: vec!["obl-z60-b".into()],
            },
        },
    )
    .await?;
    assert_eq!(
        (
            share_of(&hold_b, "obl-z60-a"),
            share_of(&hold_b, "obl-z60-b")
        ),
        (0, 19500)
    );

    // Timeout / lost provider response keeps hold Pending until executor reconciliation.
    let (_, timed_out) = settle(
        l09,
        ledger,
        331,
        "k-z60-b-timeout",
        SettleRefundHold {
            source_authority: AUTHORITY.into(),
            payment_ref: "pay-z60".into(),
            operation_ref: "ref-z60-b".into(),
            outcome: RefundHoldOutcome::PendingTimeout,
        },
    )
    .await?;
    assert_eq!(timed_out.state, AttemptState::Pending);

    // Replay first request (same & new command_key) while Pending -> same hold_id, Pending, (0, 19500), no new row.
    let (rep_same_rcpt, rep_same_rec) = reserve(
        l09,
        ledger,
        330,
        "k-z60-b",
        ReserveRefundHold {
            source_authority: AUTHORITY.into(),
            payment_ref: "pay-z60".into(),
            operation_ref: "ref-z60-b".into(),
            amount: rub(19500),
            policy_version: REFUND_POLICY_L09_PROPORTIONAL_V1.into(),
            target: RefundTarget::SelectedLines {
                obligation_refs: vec!["obl-z60-b".into()],
            },
        },
    )
    .await?;
    assert!(rep_same_rcpt.replayed);
    assert_eq!(rep_same_rec.hold_id, hold_b.hold_id);
    assert_eq!(rep_same_rec.state, AttemptState::Pending);
    assert_eq!(
        (
            share_of(&rep_same_rec, "obl-z60-a"),
            share_of(&rep_same_rec, "obl-z60-b")
        ),
        (0, 19500)
    );

    let (rep_new_rcpt, rep_new_rec) = reserve(
        l09,
        ledger,
        335,
        "k-z60-b-pending-retry",
        ReserveRefundHold {
            source_authority: AUTHORITY.into(),
            payment_ref: "pay-z60".into(),
            operation_ref: "ref-z60-b".into(),
            amount: rub(19500),
            policy_version: REFUND_POLICY_L09_PROPORTIONAL_V1.into(),
            target: RefundTarget::SelectedLines {
                obligation_refs: vec!["obl-z60-b".into()],
            },
        },
    )
    .await?;
    assert!(!rep_new_rcpt.replayed);
    assert_eq!(rep_new_rec.hold_id, hold_b.hold_id);
    assert_eq!(rep_new_rec.state, AttemptState::Pending);
    assert_eq!(
        (
            share_of(&rep_new_rec, "obl-z60-a"),
            share_of(&rep_new_rec, "obl-z60-b")
        ),
        (0, 19500)
    );

    // Concurrent check: B is held (launch blocked), A has 12000 available, second B refund rejected.
    let during_hold = snapshot(ledger, "pay-z60").await?;
    assert_eq!(during_hold.adjustments.len(), 1);
    assert!(during_hold.is_line_held("obl-z60-b")?);
    assert!(!during_hold.can_issue_line("obl-z60-b")?);
    assert!(during_hold.can_issue_line("obl-z60-a")?);
    assert_eq!(rem_of(&during_hold, "obl-z60-a"), 12000);
    assert_eq!(rem_of(&during_hold, "obl-z60-b"), 0);

    assert_eq!(
        reserve(
            l09,
            ledger,
            332,
            "k-z60-b-second",
            ReserveRefundHold {
                source_authority: AUTHORITY.into(),
                payment_ref: "pay-z60".into(),
                operation_ref: "ref-z60-b-second".into(),
                amount: rub(19500),
                policy_version: REFUND_POLICY_L09_PROPORTIONAL_V1.into(),
                target: RefundTarget::SelectedLines {
                    obligation_refs: vec!["obl-z60-b".into()],
                },
            },
        )
        .await,
        Err(ProblemCode::RefundCapacityExceeded)
    );

    // Confirm B, then deliver stale `paid` rev=1: hold/confirmation preserved, original & adjustment separate.
    let (_, confirmed_b) = settle(
        l09,
        ledger,
        333,
        "k-z60-b-confirm",
        SettleRefundHold {
            source_authority: AUTHORITY.into(),
            payment_ref: "pay-z60".into(),
            operation_ref: "ref-z60-b".into(),
            outcome: RefundHoldOutcome::Confirmed {
                evidence_ref: "evd-z60-b".into(),
            },
        },
    )
    .await?;
    assert_eq!(confirmed_b.state, AttemptState::Confirmed);
    assert_eq!(
        settle(
            l09,
            ledger,
            334,
            "k-z60-b-late-decline",
            SettleRefundHold {
                source_authority: AUTHORITY.into(),
                payment_ref: "pay-z60".into(),
                operation_ref: "ref-z60-b".into(),
                outcome: RefundHoldOutcome::Declined {
                    evidence_ref: "evd-z60-b-no".into(),
                },
            },
        )
        .await,
        Err(ProblemCode::IdempotencyConflict)
    );

    // Deliver stale paid observation -> ignored/deduplicated, does not clear refund confirmation.
    let _ = observe_paid(ledger, 5, "int-z60", "pay-z60", 1, "315.00").await?;
    let after_stale = snapshot(ledger, "pay-z60").await?;
    assert!(!after_stale.can_issue_line("obl-z60-b")?);
    assert!(after_stale.can_issue_line("obl-z60-a")?);
    assert_eq!(after_stale.original_distribution.len(), 2);
    assert_eq!(after_stale.original_distribution[0].confirmed, rub(12000));
    assert_eq!(after_stale.original_distribution[1].confirmed, rub(19500));
    assert_eq!(after_stale.adjustments.len(), 1);
    assert_eq!(after_stale.adjustments[0].operation_ref, "ref-z60-b");

    // Definitive decline releases capacity once, and concurrent refund race serializes cleanly.
    seed_ab(ledger, 400, "race", "obl-race-a", "obl-race-b", "int-race").await?;
    observe_paid(ledger, 6, "int-race", "pay-race", 1, "315.00").await?;
    allocate_line(
        ledger,
        420,
        "alc-race-a",
        "pay-race",
        "obl-race-a",
        rub(12000),
    )
    .await?;

    let default_svc = PgRefundHold::new(ledger.store.clone());
    let (_, free_hold) = reserve(
        &default_svc,
        ledger,
        425,
        "k-race-free-hold",
        ReserveRefundHold {
            source_authority: AUTHORITY.into(),
            payment_ref: "pay-race".into(),
            operation_ref: "ref-race-free".into(),
            amount: rub(12000),
            policy_version: REFUND_POLICY_LEGACY_V1.into(),
            target: RefundTarget::AllEligible,
        },
    )
    .await?;
    assert_eq!(free_hold.state, AttemptState::Pending);
    assert_eq!(
        allocate_line(
            ledger,
            426,
            "alc-race-b-blocked",
            "pay-race",
            "obl-race-b",
            rub(19500)
        )
        .await,
        Err(ProblemCode::AllocationExceedsAvailable)
    );
    let (_, declined) = settle(
        &default_svc,
        ledger,
        427,
        "k-race-free-decline",
        SettleRefundHold {
            source_authority: AUTHORITY.into(),
            payment_ref: "pay-race".into(),
            operation_ref: "ref-race-free".into(),
            outcome: RefundHoldOutcome::Declined {
                evidence_ref: "evd-race-decline".into(),
            },
        },
    )
    .await?;
    assert_eq!(declined.state, AttemptState::Declined);
    allocate_line(
        ledger,
        428,
        "alc-race-b-ok",
        "pay-race",
        "obl-race-b",
        rub(19500),
    )
    .await?;

    let (r_a, r_b) = tokio::join!(
        reserve(
            l09,
            ledger,
            430,
            "k-race-1",
            ReserveRefundHold {
                source_authority: AUTHORITY.into(),
                payment_ref: "pay-race".into(),
                operation_ref: "ref-race-1".into(),
                amount: rub(31500),
                policy_version: REFUND_POLICY_L09_PROPORTIONAL_V1.into(),
                target: RefundTarget::AllEligible,
            },
        ),
        reserve(
            l09,
            ledger,
            431,
            "k-race-2",
            ReserveRefundHold {
                source_authority: AUTHORITY.into(),
                payment_ref: "pay-race".into(),
                operation_ref: "ref-race-2".into(),
                amount: rub(31500),
                policy_version: REFUND_POLICY_L09_PROPORTIONAL_V1.into(),
                target: RefundTarget::AllEligible,
            },
        )
    );
    let ok_count = usize::from(r_a.is_ok()) + usize::from(r_b.is_ok());
    let cap_err_count = usize::from(matches!(r_a, Err(ProblemCode::RefundCapacityExceeded)))
        + usize::from(matches!(r_b, Err(ProblemCode::RefundCapacityExceeded)));
    assert_eq!((ok_count, cap_err_count), (1, 1));

    // Concurrent race: Allocate vs ReserveRefundHold on the same payment completes without deadlock.
    seed_ab(
        ledger,
        450,
        "arace",
        "obl-arace-a",
        "obl-arace-b",
        "int-arace",
    )
    .await?;
    observe_paid(ledger, 7, "int-arace", "pay-arace", 1, "315.00").await?;
    allocate_line(
        ledger,
        470,
        "alc-arace-a",
        "pay-arace",
        "obl-arace-a",
        rub(12000),
    )
    .await?;
    let (alloc_res, res_res) = tokio::join!(
        allocate_line(
            ledger,
            475,
            "alc-arace-b",
            "pay-arace",
            "obl-arace-b",
            rub(19500),
        ),
        reserve(
            &default_svc,
            ledger,
            476,
            "k-arace-res",
            ReserveRefundHold {
                source_authority: AUTHORITY.into(),
                payment_ref: "pay-arace".into(),
                operation_ref: "ref-arace-1".into(),
                amount: rub(19500),
                policy_version: REFUND_POLICY_LEGACY_V1.into(),
                target: RefundTarget::AllEligible,
            },
        )
    );
    assert!(res_res.is_ok());
    if let Err(err) = alloc_res {
        assert_eq!(err, ProblemCode::AllocationExceedsAvailable);
    }
    let arace_snap = snapshot(ledger, "pay-arace").await?;
    let net_allocated: i64 = arace_snap
        .current_basis
        .iter()
        .map(|l| l.remaining().map_or(0, |m| m.minor))
        .sum();
    assert!(net_allocated + arace_snap.total_held.minor <= 31500);

    Ok(confirmed_b)
}
