use std::collections::BTreeSet;

use billium_core::{Money, ProblemCode, UtcTimestamp, decimal_i64};
use billium_platform::valid_reference;
use serde::{Deserialize, Serialize};

use super::allocation_distribution::{
    AllocationDistributionV1, AllocationReconciliationStatus, validate_distribution_version,
};
use crate::Allocate;

/// Stored immutable allocation record verified by reference.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AllocationRecord {
    /// Prefixed ULID (`alc_...`) of the ledger posting.
    pub allocation_id: String,
    /// Canonical entry reference (`allocation:<allocation_ref>` or `reversal:<reversal_ref>`).
    pub entry_ref: String,
    /// Billing account owning both source and obligation.
    pub billing_account_ref: String,
    /// Target obligation reference.
    pub obligation_ref: String,
    /// Economic basis reference of the target obligation.
    pub basis_ref: String,
    /// Source executor authority when funded by a confirmed payment.
    pub source_authority: Option<String>,
    /// External operation reference when funded by a confirmed payment.
    pub operation_ref: Option<String>,
    /// Prepaid customer credit reference when funded by a credit.
    pub credit_ref: Option<String>,
    /// Placed minor units.
    pub placed: Money,
    /// Reversed minor units (`0` for normal allocations).
    pub reversed: Money,
    /// Original allocation ID when this row is a linked reversal.
    pub reverses_id: Option<String>,
    /// Recorded placement or correction cause.
    pub cause: String,
    /// Monotonic posting sequence.
    #[serde(with = "decimal_i64")]
    pub posted_seq: i64,
    /// UTC posting timestamp.
    pub occurred_at: UtcTimestamp,
}

/// Explicit assignment of a confirmed payment portion to one E43 obligation.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AllocationAssignment {
    /// Target obligation reference on the invoice.
    pub obligation_ref: String,
    /// Exact positive minor units to allocate to this obligation.
    pub money: Money,
}

/// Line already posted in the ledger and verified against its deterministic `allocation_ref`.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VerifiedPostedAllocation {
    /// Target obligation reference.
    pub obligation_ref: String,
    /// Canonical `entry_ref` (`allocation:<allocation_ref>`) confirmed in the distribution.
    pub entry_ref: String,
    /// Confirmed allocated amount on this line.
    pub allocated: Money,
}

/// Recovery plan derived from an E48a `AllocationDistributionV1` snapshot and explicit assignments.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AllocationRecoveryPlan {
    /// Already-recorded placements whose reference and amount match the expected assignment.
    pub already_posted: Vec<VerifiedPostedAllocation>,
    /// Remaining `Allocate` commands to dispatch to complete the explicit assignment set.
    pub pending_commands: Vec<Allocate>,
    /// Total assigned amount across both already-posted and pending lines.
    pub total_assigned: Money,
    /// Remaining unallocated cash on the confirmed payment after `pending_commands` succeed.
    pub expected_unallocated_after: Money,
}

/// Reconcile explicit per-obligation assignments against an E48a `AllocationDistributionV1`
/// snapshot, returning only the missing `Allocate` commands with deterministic `allocation_ref`s.
///
/// Fails closed when:
/// - `assignments` is empty (unassigned incoming cash must never be auto-allocated),
/// - the distribution version is unsupported or conservation/reconciliation has a discrepancy,
/// - the payment is missing, held, pending, has a refund mismatch, or has quarantined callbacks,
/// - an obligation is unknown to this invoice, duplicated, or has a currency mismatch,
/// - an already-posted line disagrees in amount or `allocation_ref` with the deterministic binding,
/// - pending allocations exceed the obligation's open balance or the payment's unallocated cash.
pub fn plan_confirmed_allocation_recovery(
    distribution: &AllocationDistributionV1,
    assignments: &[AllocationAssignment],
    cause: &str,
) -> Result<AllocationRecoveryPlan, ProblemCode> {
    validate_distribution_version(&distribution.contract_version)?;
    if assignments.is_empty() || !valid_reference(cause) {
        return Err(ProblemCode::ValidationInvalid);
    }
    if !distribution.conservation_ok
        || distribution.reconciliation_status == AllocationReconciliationStatus::Discrepancy
    {
        return Err(ProblemCode::AllocationReallocationRequired);
    }
    let payment = distribution
        .payment
        .as_ref()
        .ok_or(ProblemCode::ReferenceUnknown)?;
    if payment.held || payment.pending || payment.refund_mismatch || payment.quarantined_count > 0 {
        return Err(ProblemCode::AllocationReallocationRequired);
    }

    let cur = distribution.currency;
    let mut seen = BTreeSet::new();
    let mut already_posted = Vec::new();
    let mut pending_commands = Vec::new();
    let mut total_assigned = 0_i128;
    let mut pending_minor = 0_i128;

    for item in assignments {
        if item.money.currency != cur {
            return Err(ProblemCode::MoneyCurrencyMismatch);
        }
        if item.money.minor <= 0 || !seen.insert(item.obligation_ref.as_str()) {
            return Err(ProblemCode::ValidationInvalid);
        }
        let line = distribution.verify_target_binding(
            &distribution.billing_account_ref,
            &distribution.invoice_ref,
            &item.obligation_ref,
        )?;
        let expected_ref = Allocate::confirmed_part_ref(
            &payment.source_authority,
            &payment.operation_ref,
            &item.obligation_ref,
        )?;
        let expected_entry_ref = format!("allocation:{expected_ref}");

        if line.allocated.minor > 0 {
            if line.allocated != item.money
                || line.last_allocation_ref.as_deref() != Some(expected_entry_ref.as_str())
            {
                return Err(ProblemCode::IdempotencyConflict);
            }
            already_posted.push(VerifiedPostedAllocation {
                obligation_ref: item.obligation_ref.clone(),
                entry_ref: expected_entry_ref,
                allocated: line.allocated,
            });
        } else {
            if line.last_allocation_ref.is_some() {
                return Err(ProblemCode::IdempotencyConflict);
            }
            if item.money.minor > line.remaining.minor {
                return Err(ProblemCode::AllocationExceedsOpen);
            }
            pending_minor += i128::from(item.money.minor);
            pending_commands.push(Allocate::for_confirmed_obligation(
                &distribution.billing_account_ref,
                &payment.source_authority,
                &payment.operation_ref,
                &item.obligation_ref,
                item.money,
                cause,
            )?);
        }
        total_assigned += i128::from(item.money.minor);
    }

    if pending_minor > i128::from(payment.unallocated.minor) {
        return Err(ProblemCode::AllocationExceedsAvailable);
    }
    let expected_unallocated_after_i128 = i128::from(payment.unallocated.minor) - pending_minor;
    let net_confirmed = i128::from(payment.captured.minor) - i128::from(payment.refunded.minor);
    let allocated_after = i128::from(payment.allocated.minor) + pending_minor;
    if allocated_after + expected_unallocated_after_i128 != net_confirmed {
        return Err(ProblemCode::AllocationReallocationRequired);
    }

    Ok(AllocationRecoveryPlan {
        already_posted,
        pending_commands,
        total_assigned: Money::new(
            i64::try_from(total_assigned).map_err(|_| ProblemCode::ValidationInvalid)?,
            cur,
        ),
        expected_unallocated_after: Money::new(
            i64::try_from(expected_unallocated_after_i128)
                .map_err(|_| ProblemCode::ValidationInvalid)?,
            cur,
        ),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        AllocationLineInput, AllocationPaymentInput, DistributionEvalInput,
        DistributionSplitPolicy, evaluate_allocation_distribution,
    };
    use billium_core::CurrencyCode;

    fn rub(minor: i64) -> Money {
        Money::new(minor, CurrencyCode::parse("RUB").expect("RUB"))
    }

    fn line_in(
        pos: i32,
        obl: &str,
        basis: &str,
        total: i64,
        allocated: i64,
    ) -> AllocationLineInput {
        let entry_ref = if allocated > 0 {
            let r = Allocate::confirmed_part_ref("exec-a", "op-q8", obl).expect("ref");
            Some(format!("allocation:{r}"))
        } else {
            None
        };
        AllocationLineInput {
            position: pos,
            obligation_ref: obl.into(),
            basis_ref: basis.into(),
            revision: if allocated > 0 { 2 } else { 1 },
            total: rub(total),
            adjusted: rub(0),
            credited: rub(0),
            total_allocated: rub(allocated),
            payment_allocated: rub(allocated),
            refunded_released: rub(0),
            open: rub(total - allocated),
            last_allocation_ref: entry_ref,
            last_occurred_at: None,
        }
    }

    fn pay_in(
        captured: i64,
        allocated: i64,
        held: bool,
        quarantined_count: u64,
    ) -> AllocationPaymentInput {
        AllocationPaymentInput {
            source_authority: "exec-a".into(),
            operation_ref: "op-q8".into(),
            business_intent_ref: "int-q8".into(),
            applied_revision: Some(1),
            observed_at: None,
            captured: rub(captured),
            refunded: rub(0),
            allocated: rub(allocated),
            held,
            pending: false,
            refund_mismatch: false,
            quarantined_count,
            discrepancy_reason: None,
            max_posted_seq: if allocated > 0 { 1 } else { 0 },
        }
    }

    #[test]
    fn recovery_after_a_interruption_verifies_a_and_plans_only_b() {
        let dist = evaluate_allocation_distribution(DistributionEvalInput {
            billing_account_ref: "acct-p".into(),
            invoice_ref: "inv-q8".into(),
            invoice_status: "partially_paid".into(),
            invoice_revision: 2,
            invoice_total: rub(31_500),
            invoice_remaining: rub(19_500),
            contract_allows_partial: false,
            requested_split_policy: Some(DistributionSplitPolicy::AllowPerLine),
            lines: vec![
                line_in(
                    0,
                    "obl-a",
                    "charge:chg_01:line:site-a-point-2",
                    12_000,
                    12_000,
                ),
                line_in(1, "obl-b", "charge:chg_01:line:site-b-point-5", 19_500, 0),
            ],
            payment: Some(pay_in(31_500, 12_000, false, 0)),
        })
        .expect("dist");
        // Full-payment-required policy holds issuance until B is also allocated.
        assert!(!dist.issuance_allowed);
        assert_eq!(dist.reason.as_deref(), Some("full_payment_required"));

        let plan = plan_confirmed_allocation_recovery(
            &dist,
            &[
                AllocationAssignment {
                    obligation_ref: "obl-a".into(),
                    money: rub(12_000),
                },
                AllocationAssignment {
                    obligation_ref: "obl-b".into(),
                    money: rub(19_500),
                },
            ],
            "confirmed_payment",
        )
        .expect("plan");

        assert_eq!(plan.already_posted.len(), 1);
        assert_eq!(plan.already_posted[0].obligation_ref, "obl-a");
        assert_eq!(plan.already_posted[0].allocated, rub(12_000));
        assert_eq!(plan.pending_commands.len(), 1);
        assert_eq!(plan.pending_commands[0].obligation_ref, "obl-b");
        assert_eq!(plan.pending_commands[0].money, rub(19_500));
        assert_eq!(plan.total_assigned, rub(31_500));
        assert_eq!(plan.expected_unallocated_after, rub(0));
    }

    #[test]
    fn rejects_empty_assignments_discrepancy_and_ref_drift() {
        let dist = evaluate_allocation_distribution(DistributionEvalInput {
            billing_account_ref: "acct-p".into(),
            invoice_ref: "inv-z54".into(),
            invoice_status: "issued".into(),
            invoice_revision: 1,
            invoice_total: rub(31_500),
            invoice_remaining: rub(31_500),
            contract_allows_partial: true,
            requested_split_policy: None,
            lines: vec![
                line_in(0, "obl-a", "charge:chg_01:line:site-a-point-2", 12_000, 0),
                line_in(1, "obl-b", "charge:chg_01:line:site-b-point-5", 19_500, 0),
            ],
            payment: Some(pay_in(12_000, 0, false, 0)),
        })
        .expect("dist");

        // Unassigned incoming cash must not be auto-allocated.
        assert_eq!(
            plan_confirmed_allocation_recovery(&dist, &[], "confirmed_payment"),
            Err(ProblemCode::ValidationInvalid)
        );

        // Quarantined callback blocks allocation planning.
        let dist_q = evaluate_allocation_distribution(DistributionEvalInput {
            billing_account_ref: "acct-p".into(),
            invoice_ref: "inv-z54".into(),
            invoice_status: "issued".into(),
            invoice_revision: 1,
            invoice_total: rub(31_500),
            invoice_remaining: rub(31_500),
            contract_allows_partial: true,
            requested_split_policy: None,
            lines: vec![
                line_in(0, "obl-a", "charge:chg_01:line:site-a-point-2", 12_000, 0),
                line_in(1, "obl-b", "charge:chg_01:line:site-b-point-5", 19_500, 0),
            ],
            payment: Some(pay_in(12_000, 0, false, 1)),
        })
        .expect("dist_q");
        assert_eq!(
            plan_confirmed_allocation_recovery(
                &dist_q,
                &[AllocationAssignment {
                    obligation_ref: "obl-a".into(),
                    money: rub(12_000),
                }],
                "confirmed_payment",
            ),
            Err(ProblemCode::AllocationReallocationRequired)
        );
    }

    #[test]
    fn rejects_recovery_after_full_reversal_when_last_allocation_ref_present() {
        let mut reversed_line = line_in(0, "obl-a", "charge:chg_01:line:site-a-point-2", 12_000, 0);
        reversed_line.last_allocation_ref = Some("reversal:z54-undo-1".into());
        let dist = evaluate_allocation_distribution(DistributionEvalInput {
            billing_account_ref: "acct-p".into(),
            invoice_ref: "inv-z54".into(),
            invoice_status: "issued".into(),
            invoice_revision: 3,
            invoice_total: rub(31_500),
            invoice_remaining: rub(31_500),
            contract_allows_partial: true,
            requested_split_policy: None,
            lines: vec![
                reversed_line,
                line_in(1, "obl-b", "charge:chg_01:line:site-b-point-5", 19_500, 0),
            ],
            payment: Some(pay_in(12_000, 0, false, 0)),
        })
        .expect("dist");

        assert_eq!(
            plan_confirmed_allocation_recovery(
                &dist,
                &[AllocationAssignment {
                    obligation_ref: "obl-a".into(),
                    money: rub(12_000),
                }],
                "confirmed_payment",
            ),
            Err(ProblemCode::IdempotencyConflict)
        );
    }

    #[test]
    fn allocation_record_serializes_posted_seq_as_ijson_decimal_string() {
        let big_seq = (1_i64 << 53) + 1;
        let record = AllocationRecord {
            allocation_id: "alc_01J00000000000000000000001".into(),
            entry_ref: "allocation:confirmed:exec-a:op-q8:obl-a".into(),
            billing_account_ref: "acct-p".into(),
            obligation_ref: "obl-a".into(),
            basis_ref: "charge:chg_01:line:site-a-point-2".into(),
            source_authority: Some("exec-a".into()),
            operation_ref: Some("op-q8".into()),
            credit_ref: None,
            placed: rub(12_000),
            reversed: rub(0),
            reverses_id: None,
            cause: "confirmed_payment".into(),
            posted_seq: big_seq,
            occurred_at: "2026-12-27T12:00:00Z".parse().expect("ts"),
        };
        let val = serde_json::to_value(&record).expect("to_value");
        assert_eq!(val["postedSeq"], serde_json::json!("9007199254740993"));
        let bytes = serde_json::to_vec(&record).expect("to_vec");
        billium_core::scan_json_strict(&bytes).expect("strict I-JSON");
        let roundtrip: AllocationRecord = serde_json::from_slice(&bytes).expect("from_slice");
        assert_eq!(roundtrip, record);
    }
}
