use std::error::Error;

use billium_core::{Money, ProblemCode};
use billium_execution::{RefundTarget, ReserveRefundHold};
use billium_ledger::{
    REFUND_POLICY_L09_PROPORTIONAL_V1, REFUND_POLICY_LEGACY_V1, ReallocatePayment,
    ReallocationMode, ReverseAllocation, prepare_command,
};
use billium_ports::CommandBus;
use billium_store_pg::PgRefundHold;

use super::{
    Ledger, allocate_line,
    allocation_fixture::{ACCOUNT, AUTHORITY},
    extract_body,
    ledger_fixture::id,
    observe_paid, observe_payment, reserve, rub,
    scenarios::{rem_of, share_of},
    seed_ab, snapshot,
};

async fn reverse_allocation(
    ledger: &Ledger,
    cmd_n: u64,
    key: &str,
    original_entry_ref: &str,
    remainder: Option<Money>,
    cause: &str,
) -> Result<(), ProblemCode> {
    let cmd = ReverseAllocation {
        billing_account_ref: ACCOUNT.into(),
        reversal_ref: key.into(),
        original_entry_ref: original_entry_ref.into(),
        remainder,
        cause: cause.into(),
    };
    let receipt = billium_store_pg::PgFinancialRunner::new(
        ledger.store.clone(),
        billium_store_pg::ReceivableHandler::<ReverseAllocation>::new(ledger.at),
    )
    .dispatch(
        &ledger.ctx,
        key,
        prepare_command(id(cmd_n).map_err(|_| ProblemCode::ValidationInvalid)?, &cmd)?,
    )
    .await
    .map_err(|p| p.code())?;
    let _ = extract_body(&receipt)?;
    Ok(())
}

async fn reallocate_payment(
    ledger: &Ledger,
    cmd_n: u64,
    key: &str,
    payment_ref: &str,
    refunded_minor: i64,
) -> Result<(), ProblemCode> {
    let cmd = ReallocatePayment {
        source_authority: AUTHORITY.into(),
        payment_ref: payment_ref.into(),
        refunded_minor,
        policy_version: REFUND_POLICY_LEGACY_V1.into(),
        mode: ReallocationMode::Reversal,
    };
    let receipt = billium_store_pg::PgFinancialRunner::new(
        ledger.store.clone(),
        billium_store_pg::ReceivableHandler::<ReallocatePayment>::new(ledger.at),
    )
    .dispatch(
        &ledger.ctx,
        key,
        prepare_command(id(cmd_n).map_err(|_| ProblemCode::ValidationInvalid)?, &cmd)?,
    )
    .await
    .map_err(|p| p.code())?;
    let _ = extract_body(&receipt)?;
    Ok(())
}

pub(super) async fn run_capacity_and_reversal_guards(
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
