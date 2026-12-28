use std::collections::BTreeSet;

use billium_core::{Money, ProblemCode, scan_json_strict};
use billium_platform::valid_reference;

use super::allocation_distribution::{
    ALLOCATION_DISTRIBUTION_SCHEMA_V1, ALLOCATION_DISTRIBUTION_VERSION_V1,
    AllocationDistributionV1, AllocationLineView, AllocationPaymentSummary,
    AllocationReconciliationStatus, DistributionEvalInput, DistributionSplitPolicy, check_header,
    insert_unique,
};
use crate::{ChargeBasis, parse_charge_basis};

/// Evaluate the v1 allocation distribution contract over a consistent ledger snapshot.
pub fn evaluate_allocation_distribution(
    input: DistributionEvalInput,
) -> Result<AllocationDistributionV1, ProblemCode> {
    let cur = check_header(&input)?;
    let mut seen = BTreeSet::new();
    let mut sum_effective_total = 0_i128;
    let mut sum_remaining = 0_i128;
    let mut sum_payment_allocated = 0_i128;
    let mut sum_total_allocated = 0_i128;
    let mut conservation_ok = true;
    let mut reconciliation_reasons = Vec::new();
    let mut lines = Vec::with_capacity(input.lines.len());

    for line in input.lines {
        insert_unique(&mut seen, &line.obligation_ref)?;
        if !valid_reference(&line.basis_ref) || line.revision < 1 {
            return Err(ProblemCode::ValidationInvalid);
        }
        for money in [
            line.total,
            line.adjusted,
            line.credited,
            line.total_allocated,
            line.payment_allocated,
            line.refunded_released,
            line.open,
        ] {
            if money.currency != cur {
                return Err(ProblemCode::MoneyCurrencyMismatch);
            }
        }
        if line.total.minor < 0
            || line.credited.minor < 0
            || line.total_allocated.minor < 0
            || line.payment_allocated.minor < 0
            || line.refunded_released.minor < 0
        {
            return Err(ProblemCode::ValidationInvalid);
        }
        let effective_total = i128::from(line.total.minor) + i128::from(line.adjusted.minor);
        if effective_total <= 0 {
            return Err(ProblemCode::ValidationInvalid);
        }
        let computed_open = effective_total
            - i128::from(line.credited.minor)
            - i128::from(line.total_allocated.minor);
        if computed_open < 0 || computed_open != i128::from(line.open.minor) {
            conservation_ok = false;
            reconciliation_reasons.push(format!("line_balance_mismatch:{}", line.obligation_ref));
        }
        let effective_total_i64 =
            i64::try_from(effective_total).map_err(|_| ProblemCode::ValidationInvalid)?;
        sum_effective_total += effective_total;
        sum_remaining += i128::from(line.open.minor);
        sum_payment_allocated += i128::from(line.payment_allocated.minor);
        sum_total_allocated += i128::from(line.total_allocated.minor);

        let (charge_id, charge_line_ref) = match parse_charge_basis(&line.basis_ref) {
            ChargeBasis::Line {
                charge_id,
                line_ref,
            } => (Some(charge_id.to_string()), Some(line_ref.to_owned())),
            ChargeBasis::Aggregate(charge_id) => (Some(charge_id.to_string()), None),
            ChargeBasis::None | ChargeBasis::Malformed => (None, None),
        };
        lines.push(AllocationLineView {
            position: line.position,
            obligation_ref: line.obligation_ref,
            basis_ref: line.basis_ref,
            charge_id,
            charge_line_ref,
            revision: line.revision,
            total: Money::new(effective_total_i64, cur),
            credited: line.credited,
            allocated: line.payment_allocated,
            total_allocated: line.total_allocated,
            refunded: line.refunded_released,
            remaining: line.open,
            last_allocation_ref: line.last_allocation_ref,
            last_occurred_at: line.last_occurred_at,
            eligible: false,
        });
    }

    if sum_effective_total != i128::from(input.invoice_total.minor)
        || sum_remaining != i128::from(input.invoice_remaining.minor)
        || sum_payment_allocated > sum_total_allocated
    {
        conservation_ok = false;
        reconciliation_reasons.push("invoice_balance_mismatch".into());
    }

    let mut max_posted_seq = 0_i64;
    let mut payment_rev = 0_i64;
    let mut has_discrepancy = !conservation_ok;
    let mut has_pending = false;

    let payment = match input.payment {
        Some(pay) => {
            if !valid_reference(&pay.source_authority)
                || !valid_reference(&pay.operation_ref)
                || !valid_reference(&pay.business_intent_ref)
            {
                return Err(ProblemCode::ValidationInvalid);
            }
            for money in [pay.captured, pay.refunded, pay.allocated] {
                if money.currency != cur {
                    return Err(ProblemCode::MoneyCurrencyMismatch);
                }
                if money.minor < 0 {
                    return Err(ProblemCode::ValidationInvalid);
                }
            }
            payment_rev = pay.applied_revision.unwrap_or(0);
            max_posted_seq = pay.max_posted_seq.max(0);
            let net_confirmed = i128::from(pay.captured.minor) - i128::from(pay.refunded.minor);
            let unallocated_i128 = net_confirmed - i128::from(pay.allocated.minor);
            if net_confirmed < 0 || unallocated_i128 < 0 {
                conservation_ok = false;
                has_discrepancy = true;
                reconciliation_reasons.push("refund_reallocation_required".into());
            }
            let unallocated = Money::new(
                i64::try_from(unallocated_i128.max(0))
                    .map_err(|_| ProblemCode::ValidationInvalid)?,
                cur,
            );
            if sum_payment_allocated > i128::from(pay.allocated.minor) {
                conservation_ok = false;
                has_discrepancy = true;
                reconciliation_reasons.push("payment_allocation_overflow".into());
            }
            if pay.refunded.minor == 0
                && i128::from(pay.captured.minor)
                    != i128::from(pay.allocated.minor) + i128::from(unallocated.minor)
            {
                conservation_ok = false;
                has_discrepancy = true;
                reconciliation_reasons.push("payment_conservation_mismatch".into());
            }
            if pay.held {
                has_discrepancy = true;
                reconciliation_reasons.push("payment_held".into());
            }
            if pay.refund_mismatch {
                has_discrepancy = true;
                reconciliation_reasons.push("refund_mismatch".into());
            }
            if pay.quarantined_count > 0 {
                has_discrepancy = true;
                reconciliation_reasons.push("callback_quarantined".into());
            }
            if pay.discrepancy_reason.is_some() && !pay.held {
                has_discrepancy = true;
                reconciliation_reasons.push("payment_discrepancy".into());
            }
            if pay.pending {
                has_pending = true;
                reconciliation_reasons.push("pending_observation".into());
            }
            if pay.captured.minor > 0 && pay.allocated.minor == 0 {
                has_pending = true;
                reconciliation_reasons.push("missing_allocation_basis".into());
            }
            if unallocated.minor > 0 {
                has_pending = true;
                reconciliation_reasons.push("unallocated_cash_present".into());
            }
            Some(AllocationPaymentSummary {
                source_authority: pay.source_authority,
                operation_ref: pay.operation_ref,
                business_intent_ref: pay.business_intent_ref,
                applied_revision: pay.applied_revision,
                observed_at: pay.observed_at,
                captured: pay.captured,
                refunded: pay.refunded,
                allocated: pay.allocated,
                unallocated,
                held: pay.held,
                pending: pay.pending,
                refund_mismatch: pay.refund_mismatch,
                quarantined_count: pay.quarantined_count,
                discrepancy_reason: pay.discrepancy_reason,
            })
        }
        None => {
            if input.invoice_remaining.minor > 0 {
                has_pending = true;
                reconciliation_reasons.push("missing_payment_basis".into());
            }
            None
        }
    };

    let reconciliation_status = if has_discrepancy {
        AllocationReconciliationStatus::Discrepancy
    } else if has_pending {
        AllocationReconciliationStatus::PendingAllocation
    } else {
        AllocationReconciliationStatus::Clear
    };

    // Never allow a caller request to loosen the stored contract's full-invoice rule.
    let split_policy = if input.contract_allows_partial {
        input
            .requested_split_policy
            .unwrap_or(DistributionSplitPolicy::AllowPerLine)
    } else {
        DistributionSplitPolicy::RequireFullInvoice
    };

    let mut eligible_lines = Vec::new();
    let mut waiting_lines = Vec::new();
    let payable_status = matches!(
        input.invoice_status.as_str(),
        "issued" | "partially_paid" | "paid"
    );
    let reason = if has_discrepancy {
        reconciliation_reasons.first().cloned()
    } else if !payable_status {
        Some("invoice_not_payable".into())
    } else if payment.as_ref().is_some_and(|p| p.pending) {
        Some("pending_observation".into())
    } else if payment.is_none() && input.invoice_remaining.minor > 0 {
        Some("missing_payment_basis".into())
    } else if sum_total_allocated == 0 && input.invoice_remaining.minor > 0 {
        Some("missing_allocation_basis".into())
    } else if split_policy == DistributionSplitPolicy::RequireFullInvoice
        && input.invoice_remaining.minor > 0
    {
        Some("full_payment_required".into())
    } else {
        None
    };

    if reason.is_none() {
        for line in &mut lines {
            if line.remaining.minor == 0 {
                line.eligible = true;
                eligible_lines.push(line.obligation_ref.clone());
            } else {
                waiting_lines.push(line.obligation_ref.clone());
            }
        }
    } else {
        for line in &lines {
            waiting_lines.push(line.obligation_ref.clone());
        }
    }

    let issuance_allowed = !eligible_lines.is_empty();
    let final_reason = if issuance_allowed {
        None
    } else {
        reason.or_else(|| Some("missing_allocation_basis".into()))
    };
    let legacy_single_line_compatible = lines.len() == 1;
    let distribution_version = format!(
        "v1:{}:{payment_rev}:{max_posted_seq}",
        input.invoice_revision
    );

    let mut out = AllocationDistributionV1 {
        schema: ALLOCATION_DISTRIBUTION_SCHEMA_V1.into(),
        contract_version: ALLOCATION_DISTRIBUTION_VERSION_V1.into(),
        billing_account_ref: input.billing_account_ref,
        invoice_ref: input.invoice_ref,
        invoice_status: input.invoice_status,
        invoice_revision: input.invoice_revision,
        distribution_revision: max_posted_seq,
        distribution_version,
        currency: cur,
        payment,
        invoice_total: input.invoice_total,
        invoice_remaining: input.invoice_remaining,
        contract_allows_partial: input.contract_allows_partial,
        split_policy,
        conservation_ok,
        reconciliation_status,
        reconciliation_reasons,
        eligible_lines,
        waiting_lines,
        issuance_allowed,
        reason: final_reason,
        lines,
        legacy_single_line_compatible,
        digest: String::new(),
    };
    let bytes = serde_json::to_vec(&out).map_err(|_| ProblemCode::LookupUnavailable)?;
    out.digest = scan_json_strict(&bytes)
        .and_then(|d| d.envelope_digest("digest"))
        .map_err(|_| ProblemCode::LookupUnavailable)?;
    Ok(out)
}
