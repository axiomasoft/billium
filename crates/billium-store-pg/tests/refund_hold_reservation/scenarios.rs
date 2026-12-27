use std::error::Error;

use billium_core::ProblemCode;
use billium_execution::{
    AttemptState, RefundHoldOutcome, RefundHoldRecord, RefundTarget, ReserveRefundHold,
    SettleRefundHold,
};
use billium_ledger::{
    CreateInvoice, DeclareSettlementIntent, InvoiceLineInput, IssueInvoice,
    REFUND_POLICY_L09_PROPORTIONAL_V1, REFUND_POLICY_LEGACY_V1, RecordObligation,
};
use billium_platform::JsonObject;
use billium_store_pg::PgRefundHold;
use serde_json::json;

use super::{
    Ledger, allocate_line,
    allocation_fixture::{ACCOUNT, AUTHORITY},
    cur, observe_paid, observe_payment, reallocate_payment, reserve, reverse_allocation, rub,
    seed_ab, settle, snapshot,
};

pub(super) fn share_of(rec: &RefundHoldRecord, obl: &str) -> i64 {
    rec.plan
        .lines
        .iter()
        .find(|l| l.obligation_ref == obl)
        .map_or(-1, |l| l.share.minor)
}

pub(super) fn rem_of(snap: &billium_execution::RefundCapacitySnapshot, obl: &str) -> i64 {
    snap.current_basis
        .iter()
        .find(|l| l.obligation_ref == obl)
        .and_then(|l| l.remaining().ok())
        .map_or(-1, |m| m.minor)
}

pub(super) async fn run_z58(ledger: &Ledger, l09: &PgRefundHold) -> Result<(), Box<dyn Error>> {
    seed_ab(ledger, 100, "z58", "obl-z58-a", "obl-z58-b", "int-z58").await?;
    observe_paid(ledger, 2, "int-z58", "pay-z58", 1, "315.00").await?;
    allocate_line(ledger, 120, "alc-z58-a", "pay-z58", "obl-z58-a", rub(12000)).await?;
    allocate_line(ledger, 121, "alc-z58-b", "pay-z58", "obl-z58-b", rub(19500)).await?;

    // 10500 -> 4000 (A) + 6500 (B), visible as Pending hold immediately to another reader.
    let (_, r1) = reserve(
        l09,
        ledger,
        130,
        "k-z58-1",
        ReserveRefundHold {
            source_authority: AUTHORITY.into(),
            payment_ref: "pay-z58".into(),
            operation_ref: "ref-z58-1".into(),
            amount: rub(10500),
            policy_version: REFUND_POLICY_L09_PROPORTIONAL_V1.into(),
            target: RefundTarget::AllEligible,
        },
    )
    .await?;
    assert_eq!(
        (share_of(&r1, "obl-z58-a"), share_of(&r1, "obl-z58-b")),
        (4000, 6500)
    );
    assert_eq!(r1.state, AttemptState::Pending);

    let snap_pending = snapshot(ledger, "pay-z58").await?;
    assert_eq!(snap_pending.total_held, rub(10500));
    assert_eq!(snap_pending.total_refundable, rub(21000));
    assert_eq!(
        (
            rem_of(&snap_pending, "obl-z58-a"),
            rem_of(&snap_pending, "obl-z58-b")
        ),
        (8000, 13000)
    );

    // Confirm first refund, then reserve 7000 -> 2667 (A) + 4333 (B); remainders 5333 + 8667.
    let (_, r1_conf) = settle(
        l09,
        ledger,
        131,
        "k-z58-1-conf",
        SettleRefundHold {
            source_authority: AUTHORITY.into(),
            payment_ref: "pay-z58".into(),
            operation_ref: "ref-z58-1".into(),
            outcome: RefundHoldOutcome::Confirmed {
                evidence_ref: "evd-z58-1".into(),
            },
        },
    )
    .await?;
    assert_eq!(r1_conf.state, AttemptState::Confirmed);

    let (_, r2) = reserve(
        l09,
        ledger,
        132,
        "k-z58-2",
        ReserveRefundHold {
            source_authority: AUTHORITY.into(),
            payment_ref: "pay-z58".into(),
            operation_ref: "ref-z58-2".into(),
            amount: rub(7000),
            policy_version: REFUND_POLICY_L09_PROPORTIONAL_V1.into(),
            target: RefundTarget::AllEligible,
        },
    )
    .await?;
    assert_eq!(
        (share_of(&r2, "obl-z58-a"), share_of(&r2, "obl-z58-b")),
        (2667, 4333)
    );
    let snap2 = snapshot(ledger, "pay-z58").await?;
    assert_eq!(
        (rem_of(&snap2, "obl-z58-a"), rem_of(&snap2, "obl-z58-b")),
        (5333, 8667)
    );

    // Replay first request (both same cmd key & new cmd key) -> exact original breakdown, sums unchanged.
    let (rcpt_same, rep_same) = reserve(
        l09,
        ledger,
        130,
        "k-z58-1",
        ReserveRefundHold {
            source_authority: AUTHORITY.into(),
            payment_ref: "pay-z58".into(),
            operation_ref: "ref-z58-1".into(),
            amount: rub(10500),
            policy_version: REFUND_POLICY_L09_PROPORTIONAL_V1.into(),
            target: RefundTarget::AllEligible,
        },
    )
    .await?;
    assert!(rcpt_same.replayed);
    assert_eq!(rep_same.plan, r1.plan);

    let (_, rep_new_key) = reserve(
        l09,
        ledger,
        133,
        "k-z58-1-retry",
        ReserveRefundHold {
            source_authority: AUTHORITY.into(),
            payment_ref: "pay-z58".into(),
            operation_ref: "ref-z58-1".into(),
            amount: rub(10500),
            policy_version: REFUND_POLICY_L09_PROPORTIONAL_V1.into(),
            target: RefundTarget::AllEligible,
        },
    )
    .await?;
    assert_eq!(rep_new_key.plan, r1.plan);

    // 14001 exceeds remaining 14000 -> rejected without changing remainders.
    assert_eq!(
        reserve(
            l09,
            ledger,
            134,
            "k-z58-over",
            ReserveRefundHold {
                source_authority: AUTHORITY.into(),
                payment_ref: "pay-z58".into(),
                operation_ref: "ref-z58-over".into(),
                amount: rub(14001),
                policy_version: REFUND_POLICY_L09_PROPORTIONAL_V1.into(),
                target: RefundTarget::AllEligible,
            },
        )
        .await,
        Err(ProblemCode::RefundCapacityExceeded)
    );
    let snap_after_over = snapshot(ledger, "pay-z58").await?;
    assert_eq!(
        (
            rem_of(&snap_after_over, "obl-z58-a"),
            rem_of(&snap_after_over, "obl-z58-b")
        ),
        (5333, 8667)
    );

    // Exact remaining 14000 -> both remainders reach 0.
    let (_, r3) = reserve(
        l09,
        ledger,
        135,
        "k-z58-3",
        ReserveRefundHold {
            source_authority: AUTHORITY.into(),
            payment_ref: "pay-z58".into(),
            operation_ref: "ref-z58-3".into(),
            amount: rub(14000),
            policy_version: REFUND_POLICY_L09_PROPORTIONAL_V1.into(),
            target: RefundTarget::AllEligible,
        },
    )
    .await?;
    assert_eq!(
        (share_of(&r3, "obl-z58-a"), share_of(&r3, "obl-z58-b")),
        (5333, 8667)
    );
    let snap_zero = snapshot(ledger, "pay-z58").await?;
    assert_eq!(
        (
            rem_of(&snap_zero, "obl-z58-a"),
            rem_of(&snap_zero, "obl-z58-b")
        ),
        (0, 0)
    );
    assert_eq!(snap_zero.total_refundable, rub(0));
    Ok(())
}

pub(super) async fn run_z59(ledger: &Ledger, l09: &PgRefundHold) -> Result<(), Box<dyn Error>> {
    let lines = [("obl-z59-1", 450), ("obl-z59-2", 450), ("obl-z59-3", 100)];
    for (idx, (obl, minor)) in lines.iter().enumerate() {
        let n = 200 + idx as u64;
        ledger
            .dispatch(
                n,
                &format!("rec-{obl}"),
                &RecordObligation {
                    billing_account_ref: ACCOUNT.into(),
                    obligation_ref: (*obl).into(),
                    basis_ref: format!("basis-{obl}"),
                    customer_ref: "payer-p".into(),
                    component_ref: "comp-z59".into(),
                    money: rub(*minor),
                    terms_digest: format!("sha256:{}", "33".repeat(32)),
                    price_version_ref: Some("pv-z59".into()),
                    tax_snapshot_ref: None,
                    due_policy: None,
                },
            )
            .await?;
    }
    ledger
        .dispatch(
            205,
            "inv-z59-create",
            &CreateInvoice {
                billing_account_ref: ACCOUNT.into(),
                invoice_ref: "inv-z59".into(),
                customer_ref: "payer-p".into(),
                lines: lines
                    .iter()
                    .map(|(obl, _)| InvoiceLineInput {
                        obligation_ref: (*obl).into(),
                        tax_minor: 0,
                        snapshot: None,
                    })
                    .collect(),
                snapshot: Some(JsonObject::encode(&json!({"invoice": "inv-z59"}))?),
            },
        )
        .await?;
    ledger
        .dispatch(
            206,
            "inv-z59-issue",
            &IssueInvoice {
                billing_account_ref: ACCOUNT.into(),
                invoice_ref: "inv-z59".into(),
                expected_revision: Some(1),
            },
        )
        .await?;
    ledger
        .dispatch(
            207,
            "int-z59-decl",
            &DeclareSettlementIntent {
                billing_account_ref: ACCOUNT.into(),
                business_intent_ref: "int-z59".into(),
                currency: cur(),
                obligation_refs: lines.iter().map(|(o, _)| (*o).to_owned()).collect(),
                policy_version: "pro_rata_open/1".into(),
            },
        )
        .await?;
    observe_paid(ledger, 3, "int-z59", "pay-z59", 1, "10.00").await?;
    // Allocate in reversed screen order to prove stable-ref order independence.
    for (idx, (obl, minor)) in lines.iter().rev().enumerate() {
        allocate_line(
            ledger,
            210 + idx as u64,
            &format!("alc-{obl}"),
            "pay-z59",
            obl,
            rub(*minor),
        )
        .await?;
    }

    let (_, r1) = reserve(
        l09,
        ledger,
        220,
        "k-z59-1",
        ReserveRefundHold {
            source_authority: AUTHORITY.into(),
            payment_ref: "pay-z59".into(),
            operation_ref: "ref-z59-1".into(),
            amount: rub(5),
            policy_version: REFUND_POLICY_L09_PROPORTIONAL_V1.into(),
            target: RefundTarget::AllEligible,
        },
    )
    .await?;
    assert_eq!(
        (
            share_of(&r1, "obl-z59-1"),
            share_of(&r1, "obl-z59-2"),
            share_of(&r1, "obl-z59-3")
        ),
        (2, 2, 1)
    );

    let (_, r2) = reserve(
        l09,
        ledger,
        221,
        "k-z59-2",
        ReserveRefundHold {
            source_authority: AUTHORITY.into(),
            payment_ref: "pay-z59".into(),
            operation_ref: "ref-z59-2".into(),
            amount: rub(1),
            policy_version: REFUND_POLICY_L09_PROPORTIONAL_V1.into(),
            target: RefundTarget::AllEligible,
        },
    )
    .await?;
    assert_eq!(
        (
            share_of(&r2, "obl-z59-1"),
            share_of(&r2, "obl-z59-2"),
            share_of(&r2, "obl-z59-3")
        ),
        (1, 0, 0)
    );

    // Retry last command with same command_key ("k-z59-2") and changed amount 2 -> IdempotencyConflict.
    assert_eq!(
        reserve(
            l09,
            ledger,
            223,
            "k-z59-2",
            ReserveRefundHold {
                source_authority: AUTHORITY.into(),
                payment_ref: "pay-z59".into(),
                operation_ref: "ref-z59-2".into(),
                amount: rub(2),
                policy_version: REFUND_POLICY_L09_PROPORTIONAL_V1.into(),
                target: RefundTarget::AllEligible,
            },
        )
        .await,
        Err(ProblemCode::IdempotencyConflict)
    );
    // Retry last command with new command_key and amount 2 -> IdempotencyConflict, remainders stay 447, 448, 99.
    assert_eq!(
        reserve(
            l09,
            ledger,
            222,
            "k-z59-2-conflict",
            ReserveRefundHold {
                source_authority: AUTHORITY.into(),
                payment_ref: "pay-z59".into(),
                operation_ref: "ref-z59-2".into(),
                amount: rub(2),
                policy_version: REFUND_POLICY_L09_PROPORTIONAL_V1.into(),
                target: RefundTarget::AllEligible,
            },
        )
        .await,
        Err(ProblemCode::IdempotencyConflict)
    );
    let snap = snapshot(ledger, "pay-z59").await?;
    assert_eq!(
        (
            rem_of(&snap, "obl-z59-1"),
            rem_of(&snap, "obl-z59-2"),
            rem_of(&snap, "obl-z59-3")
        ),
        (447, 448, 99)
    );
    Ok(())
}

pub(super) async fn run_defect_regressions(
    ledger: &Ledger,
    default_svc: &PgRefundHold,
    l09: &PgRefundHold,
) -> Result<(), Box<dyn Error>> {
    // 1.1 Partially allocated payment under refund/1 spends free cash before lines.
    seed_ab(ledger, 500, "part", "obl-part-a", "obl-part-b", "int-part").await?;
    observe_paid(ledger, 8, "int-part", "pay-part", 1, "315.00").await?;
    allocate_line(
        ledger,
        520,
        "alc-part-a",
        "pay-part",
        "obl-part-a",
        rub(12000),
    )
    .await?;

    let (_, part1) = reserve(
        default_svc,
        ledger,
        521,
        "k-part-1",
        ReserveRefundHold {
            source_authority: AUTHORITY.into(),
            payment_ref: "pay-part".into(),
            operation_ref: "ref-part-1".into(),
            amount: rub(15000),
            policy_version: REFUND_POLICY_LEGACY_V1.into(),
            target: RefundTarget::AllEligible,
        },
    )
    .await?;
    assert_eq!(share_of(&part1, "obl-part-a"), 0);
    assert_eq!(part1.plan.eligible_capacity_before, rub(31500));
    assert_eq!(part1.plan.total_capacity_before, rub(31500));
    assert_eq!(part1.plan.total_capacity_after, rub(16500));
    let snap_part1 = snapshot(ledger, "pay-part").await?;
    assert!(snap_part1.can_issue_line("obl-part-a")?);
    assert_eq!(snap_part1.total_held, rub(15000));
    assert_eq!(snap_part1.total_refundable, rub(16500));

    let (_, part2) = reserve(
        default_svc,
        ledger,
        522,
        "k-part-2",
        ReserveRefundHold {
            source_authority: AUTHORITY.into(),
            payment_ref: "pay-part".into(),
            operation_ref: "ref-part-2".into(),
            amount: rub(10000),
            policy_version: REFUND_POLICY_LEGACY_V1.into(),
            target: RefundTarget::AllEligible,
        },
    )
    .await?;
    assert_eq!(share_of(&part2, "obl-part-a"), 5500);
    assert_eq!(part2.plan.total_capacity_after, rub(6500));
    let snap_part2 = snapshot(ledger, "pay-part").await?;
    assert_eq!(rem_of(&snap_part2, "obl-part-a"), 6500);
    assert_eq!(snap_part2.total_held, rub(25000));
    assert_eq!(snap_part2.total_refundable, rub(6500));

    // 1.2 Unallocated payment reports payment-level totals in ReadRefundCapacity.
    seed_ab(
        ledger,
        540,
        "unalloc",
        "obl-unalloc-a",
        "obl-unalloc-b",
        "int-unalloc",
    )
    .await?;
    observe_paid(ledger, 9, "int-unalloc", "pay-unalloc", 1, "1000.00").await?;
    let _ = reserve(
        default_svc,
        ledger,
        560,
        "k-unalloc-1",
        ReserveRefundHold {
            source_authority: AUTHORITY.into(),
            payment_ref: "pay-unalloc".into(),
            operation_ref: "ref-unalloc-1".into(),
            amount: rub(25000),
            policy_version: REFUND_POLICY_LEGACY_V1.into(),
            target: RefundTarget::AllEligible,
        },
    )
    .await?;
    let snap_unalloc = snapshot(ledger, "pay-unalloc").await?;
    assert_eq!(snap_unalloc.total_held, rub(25000));
    assert_eq!(snap_unalloc.total_refundable, rub(75000));
    assert_eq!(snap_unalloc.total_refunded, rub(0));

    // 1.3 Refund allocation entry on A does not invert LIFO order of A/B.
    seed_ab(ledger, 580, "lifo", "obl-lifo-a", "obl-lifo-b", "int-lifo").await?;
    observe_paid(ledger, 10, "int-lifo", "pay-lifo", 1, "315.00").await?;
    allocate_line(
        ledger,
        600,
        "alc-lifo-a",
        "pay-lifo",
        "obl-lifo-a",
        rub(12000),
    )
    .await?;
    allocate_line(
        ledger,
        601,
        "alc-lifo-b",
        "pay-lifo",
        "obl-lifo-b",
        rub(19500),
    )
    .await?;
    reverse_allocation(
        ledger,
        602,
        "rev-lifo-a-ref",
        "allocation:alc-lifo-a",
        Some(rub(11000)),
        "refund",
    )
    .await?;
    observe_payment(ledger, 11, "int-lifo", "pay-lifo", 2, "315.00", "10.00").await?;
    let (_, lifo_rec) = reserve(
        default_svc,
        ledger,
        603,
        "k-lifo-1",
        ReserveRefundHold {
            source_authority: AUTHORITY.into(),
            payment_ref: "pay-lifo".into(),
            operation_ref: "ref-lifo-1".into(),
            amount: rub(2000),
            policy_version: REFUND_POLICY_LEGACY_V1.into(),
            target: RefundTarget::AllEligible,
        },
    )
    .await?;
    assert_eq!(share_of(&lifo_rec, "obl-lifo-a"), 0);
    assert_eq!(share_of(&lifo_rec, "obl-lifo-b"), 2000);

    // 2.1 Existing ReallocatePayment (without refund_hold row) is reflected in line remaining & totals.
    seed_ab(
        ledger,
        620,
        "realloc",
        "obl-realloc-a",
        "obl-realloc-b",
        "int-realloc",
    )
    .await?;
    observe_paid(ledger, 12, "int-realloc", "pay-realloc", 1, "315.00").await?;
    allocate_line(
        ledger,
        640,
        "alc-realloc-a",
        "pay-realloc",
        "obl-realloc-a",
        rub(12000),
    )
    .await?;
    allocate_line(
        ledger,
        641,
        "alc-realloc-b",
        "pay-realloc",
        "obl-realloc-b",
        rub(19500),
    )
    .await?;
    observe_payment(
        ledger,
        13,
        "int-realloc",
        "pay-realloc",
        2,
        "315.00",
        "105.00",
    )
    .await?;
    reallocate_payment(ledger, 642, "k-realloc-exec", "pay-realloc", 10500).await?;
    let snap_realloc = snapshot(ledger, "pay-realloc").await?;
    assert_eq!(rem_of(&snap_realloc, "obl-realloc-b"), 9000);
    assert_eq!(snap_realloc.total_refunded, rub(10500));
    assert_eq!(
        reserve(
            l09,
            ledger,
            643,
            "k-realloc-over",
            ReserveRefundHold {
                source_authority: AUTHORITY.into(),
                payment_ref: "pay-realloc".into(),
                operation_ref: "ref-realloc-over".into(),
                amount: rub(9001),
                policy_version: REFUND_POLICY_L09_PROPORTIONAL_V1.into(),
                target: RefundTarget::SelectedLines {
                    obligation_refs: vec!["obl-realloc-b".into()],
                },
            },
        )
        .await,
        Err(ProblemCode::RefundCapacityExceeded)
    );

    // 2.2 Manual ReverseAllocation(cause = 'correction') below active Pending hold is rejected.
    seed_ab(
        ledger,
        700,
        "revblk",
        "obl-revblk-a",
        "obl-revblk-b",
        "int-revblk",
    )
    .await?;
    observe_paid(ledger, 14, "int-revblk", "pay-revblk", 1, "315.00").await?;
    allocate_line(
        ledger,
        720,
        "alc-revblk-a",
        "pay-revblk",
        "obl-revblk-a",
        rub(12000),
    )
    .await?;
    allocate_line(
        ledger,
        721,
        "alc-revblk-b",
        "pay-revblk",
        "obl-revblk-b",
        rub(19500),
    )
    .await?;
    let _ = reserve(
        l09,
        ledger,
        722,
        "k-revblk-hold",
        ReserveRefundHold {
            source_authority: AUTHORITY.into(),
            payment_ref: "pay-revblk".into(),
            operation_ref: "ref-revblk-hold".into(),
            amount: rub(10000),
            policy_version: REFUND_POLICY_L09_PROPORTIONAL_V1.into(),
            target: RefundTarget::SelectedLines {
                obligation_refs: vec!["obl-revblk-a".into()],
            },
        },
    )
    .await?;
    assert_eq!(
        reverse_allocation(
            ledger,
            723,
            "rev-revblk-a",
            "allocation:alc-revblk-a",
            None,
            "correction"
        )
        .await,
        Err(ProblemCode::AllocationReallocationRequired)
    );
    let snap_revblk = snapshot(ledger, "pay-revblk").await?;
    assert_eq!(rem_of(&snap_revblk, "obl-revblk-a"), 2000);
    assert_eq!(snap_revblk.total_held, rub(10000));
    let (_, revblk_rest) = reserve(
        l09,
        ledger,
        724,
        "k-revblk-rest",
        ReserveRefundHold {
            source_authority: AUTHORITY.into(),
            payment_ref: "pay-revblk".into(),
            operation_ref: "ref-revblk-rest".into(),
            amount: rub(2000),
            policy_version: REFUND_POLICY_L09_PROPORTIONAL_V1.into(),
            target: RefundTarget::SelectedLines {
                obligation_refs: vec!["obl-revblk-a".into()],
            },
        },
    )
    .await?;
    assert_eq!(share_of(&revblk_rest, "obl-revblk-a"), 2000);
    Ok(())
}
