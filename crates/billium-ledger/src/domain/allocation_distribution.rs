use std::collections::BTreeSet;

use billium_core::{CurrencyCode, Money, ProblemCode, UtcTimestamp, decimal_i64};
use billium_platform::valid_reference;
use serde::{Deserialize, Serialize};

/// Canonical contract version for allocation distribution reads.
pub const ALLOCATION_DISTRIBUTION_VERSION_V1: &str = "v1";

/// Canonical wire schema for allocation distribution reads.
pub const ALLOCATION_DISTRIBUTION_SCHEMA_V1: &str = "billium.allocation_distribution.v1";

/// Contract policy governing partial fulfillment across invoice lines.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DistributionSplitPolicy {
    /// Require the entire invoice total to be allocated before any line may be issued.
    #[default]
    RequireFullInvoice,
    /// Allow fulfillment on individually fully-allocated lines while unpaid lines wait.
    AllowPerLine,
}

/// Reconciliation state of a payment's allocation distribution.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AllocationReconciliationStatus {
    /// All invariants hold and no unresolved holds or unapplied balances exist.
    Clear,
    /// Payment exists or awaits explicit allocation basis or parked observation application.
    PendingAllocation,
    /// Hold, quarantine, refund mismatch, or balance conservation drift blocks issuance.
    Discrepancy,
}

/// Validate that the caller requested a supported allocation distribution contract version.
pub fn validate_distribution_version(version: &str) -> Result<(), ProblemCode> {
    if version == ALLOCATION_DISTRIBUTION_VERSION_V1 {
        Ok(())
    } else {
        Err(ProblemCode::SchemaUnsupported)
    }
}

/// Ledger snapshot for one invoice line and its obligation basis.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AllocationLineInput {
    /// Zero-based position inside the invoice.
    pub position: i32,
    /// Obligation business reference.
    pub obligation_ref: String,
    /// Economic basis reference (`charge:<chg_id>:line:<line_ref>` for E43 lines).
    pub basis_ref: String,
    /// Current revision of the obligation row.
    pub revision: i32,
    /// Original obligation amount (`amount_due_minor`).
    pub total: Money,
    /// Signed pre-issue adjustment (`adjusted_minor`).
    pub adjusted: Money,
    /// Credited / written-off amount (`credited_minor`).
    pub credited: Money,
    /// Net active allocations from all sources (`allocated_minor`).
    pub total_allocated: Money,
    /// Net active allocations from the selected payment to this line.
    pub payment_allocated: Money,
    /// Cumulative amount released from this line by confirmed refunds of the selected payment.
    pub refunded_released: Money,
    /// Stored remaining balance (`open_minor`).
    pub open: Money,
    /// Latest active allocation entry reference from the selected payment, if any.
    pub last_allocation_ref: Option<String>,
    /// Timestamp of the latest allocation event from the selected payment, if any.
    pub last_occurred_at: Option<UtcTimestamp>,
}

/// Payment snapshot evaluated alongside the invoice lines.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AllocationPaymentInput {
    /// Source executor binding.
    pub source_authority: String,
    /// External operation reference.
    pub operation_ref: String,
    /// Settlement business intent binding.
    pub business_intent_ref: String,
    /// Applied payment revision, if admitted.
    pub applied_revision: Option<i64>,
    /// Observed timestamp of the latest revision, if available.
    pub observed_at: Option<UtcTimestamp>,
    /// Confirmed cumulative captured amount.
    pub captured: Money,
    /// Confirmed cumulative refunded amount.
    pub refunded: Money,
    /// Net posted allocations across all targets of this payment.
    pub allocated: Money,
    /// Whether the payment or any child refund is held.
    pub held: bool,
    /// Whether an observation is parked awaiting application.
    pub pending: bool,
    /// Whether an unresolved refund basis comparison mismatch exists.
    pub refund_mismatch: bool,
    /// Number of quarantined callbacks recorded for this operation.
    pub quarantined_count: u64,
    /// Latest hold reason, if any.
    pub discrepancy_reason: Option<String>,
    /// Highest `posted_seq` among allocations for this payment/invoice.
    pub max_posted_seq: i64,
}

/// Per-line distribution view with E43 basis linkage, version, and remaining balance.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AllocationLineView {
    /// Zero-based position inside the invoice.
    pub position: i32,
    /// Obligation business reference.
    pub obligation_ref: String,
    /// Immutable economic basis reference.
    pub basis_ref: String,
    /// E43 booked charge identifier parsed from `basis_ref`, when present.
    pub charge_id: Option<String>,
    /// E43 booked charge line reference parsed from `basis_ref`, when present.
    pub charge_line_ref: Option<String>,
    /// Current revision of the obligation row.
    pub revision: i32,
    /// Effective line gross amount (`total + adjusted`).
    pub total: Money,
    /// Credited / written-off amount.
    pub credited: Money,
    /// Net active allocation from the selected payment to this line.
    pub allocated: Money,
    /// Net active allocation from all sources to this line.
    pub total_allocated: Money,
    /// Cumulative amount released from this line by confirmed refunds.
    pub refunded: Money,
    /// Remaining unpaid balance on this line.
    pub remaining: Money,
    /// Latest active allocation entry reference from the selected payment, if any.
    pub last_allocation_ref: Option<String>,
    /// Timestamp of the latest allocation event from the selected payment, if any.
    pub last_occurred_at: Option<UtcTimestamp>,
    /// True iff this line is allowed to proceed to issuance under the contract policy.
    pub eligible: bool,
}

/// Payment summary published inside the v1 distribution envelope.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AllocationPaymentSummary {
    /// Source executor binding.
    pub source_authority: String,
    /// External operation reference.
    pub operation_ref: String,
    /// Settlement business intent binding.
    pub business_intent_ref: String,
    /// Applied payment revision, if admitted.
    pub applied_revision: Option<i64>,
    /// Observed timestamp of the latest revision, if available.
    pub observed_at: Option<UtcTimestamp>,
    /// Confirmed cumulative captured amount.
    pub captured: Money,
    /// Confirmed cumulative refunded amount.
    pub refunded: Money,
    /// Net posted allocations across all targets of this payment.
    pub allocated: Money,
    /// Unallocated portion of confirmed net funds (`max(captured - refunded - allocated, 0)`).
    pub unallocated: Money,
    /// Whether the payment or any child refund is held.
    pub held: bool,
    /// Whether an observation is parked awaiting application.
    pub pending: bool,
    /// Whether an unresolved refund basis comparison mismatch exists.
    pub refund_mismatch: bool,
    /// Number of quarantined callbacks recorded for this operation.
    pub quarantined_count: u64,
    /// Latest hold reason, if any.
    pub discrepancy_reason: Option<String>,
}

/// Outcome of comparing a legacy single-line reader result against distribution v1.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum LegacyComparison {
    /// Invoice has exactly one line and matches the legacy reader's amount and optional target.
    Compatible,
    /// Multi-line invoice cannot be represented safely by a single-line legacy reader.
    RequiresDistributionV1 {
        /// Number of lines in the v1 distribution.
        line_count: usize,
        /// Stable rejection reason.
        reason: &'static str,
    },
    /// Single-line amount differs from the v1 invoice total.
    AmountMismatch {
        /// Amount reported by the legacy reader.
        legacy: Money,
        /// Authoritative v1 invoice total.
        expected: Money,
    },
    /// Single-line target reference does not match the v1 obligation reference.
    TargetMismatch {
        /// Target reported by the legacy reader.
        legacy_target: String,
        /// Authoritative v1 obligation reference.
        expected_target: String,
    },
}

/// Input bundle for evaluating an allocation distribution snapshot.
#[derive(Clone, Debug)]
pub struct DistributionEvalInput {
    /// Billing account owning the invoice.
    pub billing_account_ref: String,
    /// Invoice business reference.
    pub invoice_ref: String,
    /// Invoice lifecycle status.
    pub invoice_status: String,
    /// Invoice revision.
    pub invoice_revision: i32,
    /// Invoice gross total.
    pub invoice_total: Money,
    /// Invoice remaining balance (`total - credited - allocated`).
    pub invoice_remaining: Money,
    /// Whether the stored contract binding allows per-line partial fulfillment.
    pub contract_allows_partial: bool,
    /// Caller-requested split policy override, if any.
    pub requested_split_policy: Option<DistributionSplitPolicy>,
    /// Invoice lines in frozen position order.
    pub lines: Vec<AllocationLineInput>,
    /// Selected payment snapshot, when present.
    pub payment: Option<AllocationPaymentInput>,
}

/// Versioned allocation distribution contract v1 (Billium -> Portal Kit / subscription).
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AllocationDistributionV1 {
    /// Closed schema identifier (`billium.allocation_distribution.v1`).
    pub schema: String,
    /// Contract version (`v1`).
    pub contract_version: String,
    /// Billing account owning the invoice.
    pub billing_account_ref: String,
    /// Invoice business reference.
    pub invoice_ref: String,
    /// Invoice lifecycle status.
    pub invoice_status: String,
    /// Invoice revision.
    pub invoice_revision: i32,
    /// Monotonic allocation posting sequence (`0` when no allocation exists).
    #[serde(with = "decimal_i64")]
    pub distribution_revision: i64,
    /// Deterministic version marker (`v1:<invoiceRev>:<paymentRev>:<maxPostedSeq>`).
    pub distribution_version: String,
    /// Currency shared by all amounts in this envelope.
    pub currency: CurrencyCode,
    /// Selected payment summary, when linked.
    pub payment: Option<AllocationPaymentSummary>,
    /// Gross invoice total.
    pub invoice_total: Money,
    /// Remaining unpaid balance on the invoice.
    pub invoice_remaining: Money,
    /// Whether the contract binding allows per-line partial fulfillment.
    pub contract_allows_partial: bool,
    /// Effective split policy enforced (never looser than `contract_allows_partial`).
    pub split_policy: DistributionSplitPolicy,
    /// True iff all exact integer conservation checks pass.
    pub conservation_ok: bool,
    /// Reconciliation status of this distribution.
    pub reconciliation_status: AllocationReconciliationStatus,
    /// Machine-readable reconciliation reasons (empty when `clear`).
    pub reconciliation_reasons: Vec<String>,
    /// Lines eligible for issuance under policy and reconciliation guards.
    pub eligible_lines: Vec<String>,
    /// Lines that must wait before issuance.
    pub waiting_lines: Vec<String>,
    /// True iff at least one line is eligible for issuance.
    pub issuance_allowed: bool,
    /// Reason when no line may be issued yet.
    pub reason: Option<String>,
    /// Per-line breakdown in frozen invoice position order.
    pub lines: Vec<AllocationLineView>,
    /// True iff a single-line legacy reader may consume this invoice without ambiguity.
    pub legacy_single_line_compatible: bool,
    /// Canonical RFC 8785 JCS SHA-256 digest covering all fields except `digest`.
    pub digest: String,
}

impl AllocationDistributionV1 {
    /// Compare a legacy single-line reader result against this v1 distribution.
    pub fn compare_legacy_single_line(
        &self,
        legacy_amount: Money,
        legacy_target: Option<&str>,
    ) -> LegacyComparison {
        let [only] = self.lines.as_slice() else {
            return LegacyComparison::RequiresDistributionV1 {
                line_count: self.lines.len(),
                reason: "multi_line_invoice_cannot_use_single_line_reader",
            };
        };
        if legacy_amount != self.invoice_total {
            return LegacyComparison::AmountMismatch {
                legacy: legacy_amount,
                expected: self.invoice_total,
            };
        }
        if let Some(target) = legacy_target
            && target != only.obligation_ref
        {
            return LegacyComparison::TargetMismatch {
                legacy_target: target.into(),
                expected_target: only.obligation_ref.clone(),
            };
        }
        LegacyComparison::Compatible
    }

    /// Verify that a requested target binding matches this invoice and account exactly.
    pub fn verify_target_binding(
        &self,
        billing_account_ref: &str,
        invoice_ref: &str,
        target_obligation_ref: &str,
    ) -> Result<&AllocationLineView, ProblemCode> {
        if self.billing_account_ref != billing_account_ref || self.invoice_ref != invoice_ref {
            return Err(ProblemCode::ValidationInvalid);
        }
        self.lines
            .iter()
            .find(|line| line.obligation_ref == target_obligation_ref)
            .ok_or(ProblemCode::ReferenceUnknown)
    }
}

pub(super) fn check_header(input: &DistributionEvalInput) -> Result<CurrencyCode, ProblemCode> {
    let cur = input.invoice_total.currency;
    if !valid_reference(&input.billing_account_ref)
        || !valid_reference(&input.invoice_ref)
        || input.invoice_revision < 1
        || input.invoice_total.minor <= 0
        || input.invoice_remaining.minor < 0
        || input.lines.is_empty()
    {
        return Err(ProblemCode::ValidationInvalid);
    }
    if input.invoice_remaining.currency != cur {
        return Err(ProblemCode::MoneyCurrencyMismatch);
    }
    Ok(cur)
}

pub(super) fn insert_unique(seen: &mut BTreeSet<String>, obl_ref: &str) -> Result<(), ProblemCode> {
    if !valid_reference(obl_ref) || !seen.insert(obl_ref.to_owned()) {
        return Err(ProblemCode::ValidationInvalid);
    }
    Ok(())
}

#[cfg(test)]
#[path = "allocation_distribution_tests.rs"]
mod tests;
