use super::*;
use crate::evaluate_allocation_distribution;
use billium_core::PrefixedUlid;

fn rub(minor: i64) -> Money {
    Money::new(minor, "RUB".parse().expect("RUB"))
}

fn basis(line_ref: &str) -> String {
    let chg = PrefixedUlid::from_parts("chg", 1_700_000_000_000, 0, 7).expect("chg");
    format!("charge:{chg}:line:{line_ref}")
}

fn line(
    pos: i32,
    obl: &str,
    line_ref: &str,
    total: i64,
    allocated: i64,
    refunded: i64,
) -> AllocationLineInput {
    AllocationLineInput {
        position: pos,
        obligation_ref: obl.into(),
        basis_ref: basis(line_ref),
        revision: if allocated > 0 { 2 } else { 1 },
        total: rub(total),
        adjusted: rub(0),
        credited: rub(0),
        total_allocated: rub(allocated),
        payment_allocated: rub(allocated),
        refunded_released: rub(refunded),
        open: rub(total - allocated),
        last_allocation_ref: (allocated > 0).then(|| format!("alc:{obl}")),
        last_occurred_at: (allocated > 0).then(|| "2026-12-27T10:05:00Z".parse().expect("ts")),
    }
}

fn payment(captured: i64, refunded: i64, allocated: i64) -> AllocationPaymentInput {
    AllocationPaymentInput {
        source_authority: "remote-billium".into(),
        operation_ref: "op-q8".into(),
        business_intent_ref: "int-q8".into(),
        applied_revision: Some(1),
        observed_at: Some("2026-12-27T10:01:00Z".parse().expect("ts")),
        captured: rub(captured),
        refunded: rub(refunded),
        allocated: rub(allocated),
        held: false,
        pending: false,
        refund_mismatch: false,
        quarantined_count: 0,
        discrepancy_reason: None,
        max_posted_seq: if allocated > 0 { 2 } else { 0 },
    }
}

#[test]
fn rejects_unknown_contract_version() {
    assert!(validate_distribution_version("v1").is_ok());
    for bad in ["", "v0", "v2", "legacy", "v1 "] {
        assert_eq!(
            validate_distribution_version(bad),
            Err(ProblemCode::SchemaUnsupported),
            "{bad:?}"
        );
    }
}

#[test]
fn z54_unassigned_partial_payment_has_no_recipient_and_policy_controls_split() {
    let unassigned = evaluate_allocation_distribution(DistributionEvalInput {
        billing_account_ref: "acct-p".into(),
        invoice_ref: "inv-split".into(),
        invoice_status: "issued".into(),
        invoice_revision: 2,
        invoice_total: rub(31_500),
        invoice_remaining: rub(31_500),
        contract_allows_partial: true,
        requested_split_policy: Some(DistributionSplitPolicy::AllowPerLine),
        lines: vec![
            line(0, "obl-a", "site-a", 12_000, 0, 0),
            line(1, "obl-b", "site-b", 19_500, 0, 0),
        ],
        payment: Some(payment(12_000, 0, 0)),
    })
    .expect("unassigned");
    assert!(unassigned.conservation_ok);
    assert!(!unassigned.issuance_allowed);
    assert!(unassigned.eligible_lines.is_empty());
    assert_eq!(unassigned.waiting_lines, vec!["obl-a", "obl-b"]);
    assert_eq!(
        unassigned.reason.as_deref(),
        Some("missing_allocation_basis")
    );
    assert_eq!(
        unassigned.reconciliation_status,
        AllocationReconciliationStatus::PendingAllocation
    );
    assert_eq!(
        unassigned.payment.as_ref().expect("pay").unallocated,
        rub(12_000)
    );

    let split_ok = evaluate_allocation_distribution(DistributionEvalInput {
        billing_account_ref: "acct-p".into(),
        invoice_ref: "inv-split".into(),
        invoice_status: "partially_paid".into(),
        invoice_revision: 3,
        invoice_total: rub(31_500),
        invoice_remaining: rub(19_500),
        contract_allows_partial: true,
        requested_split_policy: Some(DistributionSplitPolicy::AllowPerLine),
        lines: vec![
            line(0, "obl-a", "site-a", 12_000, 12_000, 0),
            line(1, "obl-b", "site-b", 19_500, 0, 0),
        ],
        payment: Some(payment(12_000, 0, 12_000)),
    })
    .expect("split_ok");
    assert!(split_ok.conservation_ok);
    assert!(split_ok.issuance_allowed);
    assert_eq!(split_ok.eligible_lines, vec!["obl-a"]);
    assert_eq!(split_ok.waiting_lines, vec!["obl-b"]);
    assert_eq!(split_ok.lines[1].remaining, rub(19_500));
    assert_eq!(
        split_ok.reconciliation_status,
        AllocationReconciliationStatus::Clear
    );

    // Caller requesting allow_per_line MUST NOT override contract requiring full invoice.
    let contract_full = evaluate_allocation_distribution(DistributionEvalInput {
        billing_account_ref: "acct-p".into(),
        invoice_ref: "inv-full".into(),
        invoice_status: "partially_paid".into(),
        invoice_revision: 3,
        invoice_total: rub(31_500),
        invoice_remaining: rub(19_500),
        contract_allows_partial: false,
        requested_split_policy: Some(DistributionSplitPolicy::AllowPerLine),
        lines: vec![
            line(0, "obl-a", "site-a", 12_000, 12_000, 0),
            line(1, "obl-b", "site-b", 19_500, 0, 0),
        ],
        payment: Some(payment(12_000, 0, 12_000)),
    })
    .expect("contract_full");
    assert_eq!(
        contract_full.split_policy,
        DistributionSplitPolicy::RequireFullInvoice
    );
    assert!(!contract_full.issuance_allowed);
    assert!(contract_full.eligible_lines.is_empty());
    assert_eq!(contract_full.waiting_lines, vec!["obl-a", "obl-b"]);
    assert_eq!(
        contract_full.reason.as_deref(),
        Some("full_payment_required")
    );
}

#[test]
fn z55_z56_full_payment_links_e43_bases_compares_legacy_and_rejects_foreign_target() {
    let input = DistributionEvalInput {
        billing_account_ref: "acct-p".into(),
        invoice_ref: "inv-q8".into(),
        invoice_status: "paid".into(),
        invoice_revision: 4,
        invoice_total: rub(31_500),
        invoice_remaining: rub(0),
        contract_allows_partial: true,
        requested_split_policy: None,
        lines: vec![
            line(0, "obl-a", "site-a", 12_000, 12_000, 0),
            line(1, "obl-b", "site-b", 19_500, 19_500, 0),
        ],
        payment: Some(payment(31_500, 0, 31_500)),
    };
    let d1 = evaluate_allocation_distribution(input.clone()).expect("d1");
    let d2 = evaluate_allocation_distribution(input).expect("d2");
    assert_eq!(d1, d2);
    assert!(d1.digest.starts_with("sha256:"));
    assert!(d1.conservation_ok);
    assert_eq!(
        d1.reconciliation_status,
        AllocationReconciliationStatus::Clear
    );
    assert_eq!(d1.eligible_lines, vec!["obl-a", "obl-b"]);
    assert!(d1.waiting_lines.is_empty());
    assert_eq!(d1.lines[0].charge_line_ref.as_deref(), Some("site-a"));
    assert_eq!(d1.lines[1].charge_line_ref.as_deref(), Some("site-b"));
    assert!(
        d1.lines[0]
            .charge_id
            .as_deref()
            .is_some_and(|c| c.starts_with("chg_"))
    );
    assert!(!d1.legacy_single_line_compatible);
    assert_eq!(
        d1.compare_legacy_single_line(rub(31_500), Some("obl-a")),
        LegacyComparison::RequiresDistributionV1 {
            line_count: 2,
            reason: "multi_line_invoice_cannot_use_single_line_reader",
        }
    );
    assert!(
        d1.verify_target_binding("acct-p", "inv-q8", "obl-b")
            .is_ok()
    );
    assert_eq!(
        d1.verify_target_binding("acct-p", "inv-q8", "obl-foreign"),
        Err(ProblemCode::ReferenceUnknown)
    );
    assert_eq!(
        d1.verify_target_binding("acct-f", "inv-q8", "obl-b"),
        Err(ProblemCode::ValidationInvalid)
    );

    let single = evaluate_allocation_distribution(DistributionEvalInput {
        billing_account_ref: "acct-p".into(),
        invoice_ref: "inv-single".into(),
        invoice_status: "paid".into(),
        invoice_revision: 3,
        invoice_total: rub(12_000),
        invoice_remaining: rub(0),
        contract_allows_partial: false,
        requested_split_policy: None,
        lines: vec![line(0, "obl-s", "site-a", 12_000, 12_000, 0)],
        payment: Some(payment(12_000, 0, 12_000)),
    })
    .expect("single");
    assert!(single.legacy_single_line_compatible);
    assert_eq!(
        single.compare_legacy_single_line(rub(12_000), Some("obl-s")),
        LegacyComparison::Compatible
    );
    assert_eq!(
        single.compare_legacy_single_line(rub(11_999), Some("obl-s")),
        LegacyComparison::AmountMismatch {
            legacy: rub(11_999),
            expected: rub(12_000),
        }
    );
}

#[test]
fn detects_quarantine_and_conservation_drift_and_fails_closed() {
    let mut bad_pay = payment(31_500, 0, 31_500);
    bad_pay.quarantined_count = 1;
    let quarantined = evaluate_allocation_distribution(DistributionEvalInput {
        billing_account_ref: "acct-p".into(),
        invoice_ref: "inv-q8".into(),
        invoice_status: "paid".into(),
        invoice_revision: 4,
        invoice_total: rub(31_500),
        invoice_remaining: rub(0),
        contract_allows_partial: true,
        requested_split_policy: None,
        lines: vec![
            line(0, "obl-a", "site-a", 12_000, 12_000, 0),
            line(1, "obl-b", "site-b", 19_500, 19_500, 0),
        ],
        payment: Some(bad_pay),
    })
    .expect("quarantined");
    assert!(!quarantined.issuance_allowed);
    assert_eq!(
        quarantined.reconciliation_status,
        AllocationReconciliationStatus::Discrepancy
    );
    assert!(
        quarantined
            .reconciliation_reasons
            .iter()
            .any(|r| r == "callback_quarantined")
    );

    // Excess allocation after a confirmed refund before reallocation fails closed.
    let excess = evaluate_allocation_distribution(DistributionEvalInput {
        billing_account_ref: "acct-p".into(),
        invoice_ref: "inv-q8".into(),
        invoice_status: "paid".into(),
        invoice_revision: 4,
        invoice_total: rub(31_500),
        invoice_remaining: rub(0),
        contract_allows_partial: true,
        requested_split_policy: None,
        lines: vec![
            line(0, "obl-a", "site-a", 12_000, 12_000, 0),
            line(1, "obl-b", "site-b", 19_500, 19_500, 0),
        ],
        payment: Some(payment(31_500, 10_500, 31_500)),
    })
    .expect("excess");
    assert!(!excess.conservation_ok);
    assert!(!excess.issuance_allowed);
    assert_eq!(
        excess.reconciliation_status,
        AllocationReconciliationStatus::Discrepancy
    );
    assert!(
        excess
            .reconciliation_reasons
            .iter()
            .any(|r| r == "refund_reallocation_required")
    );

    // Non-payable invoice statuses fail closed even when lines have zero remaining.
    for status in ["draft", "void", "uncollectible", "closed_no_effect"] {
        let out = evaluate_allocation_distribution(DistributionEvalInput {
            billing_account_ref: "acct-p".into(),
            invoice_ref: "inv-q8".into(),
            invoice_status: status.into(),
            invoice_revision: 1,
            invoice_total: rub(12_000),
            invoice_remaining: rub(0),
            contract_allows_partial: true,
            requested_split_policy: None,
            lines: vec![line(0, "obl-a", "site-a", 12_000, 12_000, 0)],
            payment: Some(payment(12_000, 0, 12_000)),
        })
        .expect("non-payable");
        assert!(!out.issuance_allowed, "status={status}");
        assert!(out.eligible_lines.is_empty(), "status={status}");
        assert_eq!(out.reason.as_deref(), Some("invoice_not_payable"));
    }
}
