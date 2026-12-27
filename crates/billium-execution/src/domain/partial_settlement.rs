use billium_core::{Money, ProblemCode};
use billium_platform::valid_reference;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

/// Contract policy governing partial fulfillment across invoice lines.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SplitFulfillmentPolicy {
    /// Require the entire invoice total to be allocated before any line may be issued.
    #[default]
    RequireFullInvoice,
    /// Allow fulfillment on individually fully-allocated lines while unpaid lines wait.
    AllowPerLine,
}

/// Invoice line basis read from the ledger.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PartialLineBasis {
    /// Obligation reference uniquely identifying the invoice line.
    pub obligation_ref: String,
    /// Original line amount.
    pub total: Money,
    /// Net amount already allocated to the line.
    pub allocated: Money,
}

/// Explicit assignment of a portion of a confirmed payment to one line.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ExplicitLineAllocation {
    /// Target obligation reference.
    pub obligation_ref: String,
    /// Amount explicitly assigned to this line.
    pub amount: Money,
}

/// Remaining balance for a single invoice line after explicit allocation.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LineRemaining {
    /// Target obligation reference.
    pub obligation_ref: String,
    /// Original line total.
    pub total: Money,
    /// Total allocated onto this line.
    pub allocated: Money,
    /// Remaining unpaid amount (`total - allocated`).
    pub remaining: Money,
}

/// Read-only partial settlement disposition (Z54).
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PartialSettlementView {
    /// Confirmed captured amount on the payment.
    pub confirmed: Money,
    /// Unallocated portion of the confirmed payment.
    pub unallocated: Money,
    /// Full invoice total.
    pub invoice_total: Money,
    /// Remaining unpaid balance on the invoice.
    pub invoice_remaining: Money,
    /// Contract split fulfillment policy evaluated.
    pub split_policy: SplitFulfillmentPolicy,
    /// Lines whose full balance is explicitly allocated and allowed for issuance.
    pub eligible_lines: Vec<String>,
    /// Lines that must still wait before issuance.
    pub waiting_lines: Vec<String>,
    /// Per-line remaining balance breakdown.
    pub lines: Vec<LineRemaining>,
    /// True only when at least one line is eligible for issuance under the policy.
    pub issuance_allowed: bool,
    /// Reason when no line may be issued yet.
    pub reason: Option<String>,
}

/// Query to read real partial-settlement eligibility for an invoice and payment.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReadPartialSettlement {
    /// Billing account owning the invoice.
    pub billing_account_ref: String,
    /// Invoice reference to inspect.
    pub invoice_ref: String,
    /// Split fulfillment rule from the contract.
    #[serde(default)]
    pub split_policy: SplitFulfillmentPolicy,
}

/// Evaluate whether a confirmed partial payment permits issuance of specific invoice lines.
pub fn evaluate_partial_settlement(
    confirmed: Money,
    invoice_total: Money,
    basis: &[PartialLineBasis],
    split_policy: SplitFulfillmentPolicy,
) -> Result<PartialSettlementView, ProblemCode> {
    if confirmed.currency != invoice_total.currency {
        return Err(ProblemCode::MoneyCurrencyMismatch);
    }
    if confirmed.minor < 0 || invoice_total.minor <= 0 {
        return Err(ProblemCode::ValidationInvalid);
    }
    let cur = invoice_total.currency;
    let mut seen = BTreeSet::new();
    let mut lines = Vec::with_capacity(basis.len());
    let mut sum_total = 0_i64;
    let mut sum_allocated = 0_i64;
    for line in basis {
        if !valid_reference(&line.obligation_ref) || !seen.insert(&line.obligation_ref) {
            return Err(ProblemCode::ValidationInvalid);
        }
        if line.total.currency != cur || line.allocated.currency != cur {
            return Err(ProblemCode::MoneyCurrencyMismatch);
        }
        if line.total.minor <= 0
            || line.allocated.minor < 0
            || line.allocated.minor > line.total.minor
        {
            return Err(ProblemCode::ValidationInvalid);
        }
        sum_total = sum_total
            .checked_add(line.total.minor)
            .ok_or(ProblemCode::ValidationInvalid)?;
        sum_allocated = sum_allocated
            .checked_add(line.allocated.minor)
            .ok_or(ProblemCode::ValidationInvalid)?;
        lines.push(LineRemaining {
            obligation_ref: line.obligation_ref.clone(),
            total: line.total,
            allocated: line.allocated,
            remaining: Money::new(line.total.minor - line.allocated.minor, cur),
        });
    }
    if sum_total != invoice_total.minor || lines.is_empty() {
        return Err(ProblemCode::ValidationInvalid);
    }
    let unallocated = Money::new((confirmed.minor - sum_allocated).max(0), cur);
    let invoice_remaining = Money::new((invoice_total.minor - sum_allocated).max(0), cur);
    let wait_all = |reason: &str| PartialSettlementView {
        confirmed,
        unallocated,
        invoice_total,
        invoice_remaining,
        split_policy,
        eligible_lines: Vec::new(),
        waiting_lines: lines.iter().map(|l| l.obligation_ref.clone()).collect(),
        lines: lines.clone(),
        issuance_allowed: false,
        reason: Some(reason.into()),
    };
    if sum_allocated == 0 {
        return Ok(wait_all("missing_allocation_basis"));
    }
    if split_policy == SplitFulfillmentPolicy::RequireFullInvoice && invoice_remaining.minor > 0 {
        return Ok(wait_all("full_payment_required"));
    }
    let mut eligible_lines = Vec::new();
    let mut waiting_lines = Vec::new();
    for line in &lines {
        if line.remaining.minor == 0 {
            eligible_lines.push(line.obligation_ref.clone());
        } else {
            waiting_lines.push(line.obligation_ref.clone());
        }
    }
    let issuance_allowed = !eligible_lines.is_empty();
    Ok(PartialSettlementView {
        confirmed,
        unallocated,
        invoice_total,
        invoice_remaining,
        split_policy,
        eligible_lines,
        waiting_lines,
        lines,
        issuance_allowed,
        reason: (!issuance_allowed).then(|| "missing_allocation_basis".into()),
    })
}
