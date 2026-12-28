use std::collections::BTreeSet;

use billium_core::{Money, ProblemCode, UtcTimestamp};
use billium_platform::valid_reference;
use serde::{Deserialize, Serialize};

use crate::{LateConfirmationPolicy, PaymentArrivalDisposition, classify_payment_arrival};

/// Canonical hold reason recorded when a confirmed payment arrives for a closed invoice.
pub const CLOSED_BASIS_REASON: &str = "closed_invoice_payment";

/// Basis explaining why an arriving payment is separated from active contract settlement.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClosedBasisReason {
    /// Invoice is open and timing satisfies the active rule.
    Open,
    /// Invoice is already settled (`paid`).
    InvoicePaid,
    /// Invoice was marked `uncollectible`.
    InvoiceUncollectible,
    /// Invoice was voided or closed with no effect.
    InvoiceVoided,
    /// Remaining open balance reached zero.
    OpenBalanceZero,
    /// Attempt started before deadline and confirmed after it without an explicit rule.
    LateAfterDeadlineNoRule,
}

/// Complete timing evidence preserved for settlement review (E50a / Z57).
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PaymentTimingEvidence {
    /// Timestamp when the offer/quote was accepted (if recorded).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quote_accepted_at: Option<UtcTimestamp>,
    /// Frozen payment deadline.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payment_deadline: Option<UtcTimestamp>,
    /// Trusted start timestamp of the payment attempt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attempt_started_at: Option<UtcTimestamp>,
    /// Provider confirmation timestamp.
    pub confirmed_at: UtcTimestamp,
    /// Late-confirmation rule bound to this attempt.
    pub late_policy: LateConfirmationPolicy,
    /// Active contract reference (never repriced by a newer quote).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_contract_ref: Option<String>,
    /// Immutable digest of the accepted quote revision.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quote_revision_digest: Option<String>,
}

/// Deterministic separation decision for a payment arriving on a closed or expired basis.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ClosedBasisDecision {
    /// Underlying payment arrival disposition (`SettleEligible`, `ClosedBasisHeld`, or `LateAfterDeadlineHeld`).
    pub disposition: PaymentArrivalDisposition,
    /// Explicit closure or late-arrival basis.
    pub closure_reason: ClosedBasisReason,
    /// Preserved timestamps and active contract anchor for settlement review.
    pub timing: PaymentTimingEvidence,
    /// Whether automatic allocation is allowed.
    pub allow_allocation: bool,
    /// Whether service issuance/provisioning is allowed.
    pub allow_service_issuance: bool,
    /// Always `false`: supplementary differences are never auto-charged.
    pub auto_charge_allowed: bool,
    /// Always `false`: a newer price quote never reprices an active contract.
    pub contract_repriced: bool,
    /// Unapplied confirmed amount held separately.
    pub unapplied_received: Money,
    /// Positive supplementary difference against a newer calculation (e.g. `1500` in Z57).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supplementary_due: Option<Money>,
}

/// Request to transfer an unapplied closed-basis receipt to a newly accepted E31 contract.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TransferToNewContractRequest {
    /// Stable idempotency key preventing duplicate transfers on retry.
    pub transfer_key: String,
    /// Newly accepted E31 contract reference.
    pub new_contract_ref: String,
    /// Whether the new E31 contract has been explicitly accepted by the payer.
    pub new_contract_accepted: bool,
    /// Total amount of the new calculation (e.g. `33000`).
    pub new_calculation_total: Money,
    /// Explicit payer agreement covering any positive supplementary delta (e.g. `1500`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supplementary_agreement_ref: Option<String>,
    /// Total minor units reserved or confirmed in E51b/E52 refunds for this payment.
    pub pending_or_confirmed_refund_minor: i64,
}

/// Outcome of validating a transfer from a held closed-basis receipt to a new E31 contract.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum TransferDecision {
    /// Exact retry of an already-applied transfer key; no second transfer permitted.
    AlreadyApplied,
    /// Transfer verified and ready for explicit E48 allocation without auto-charge.
    #[serde(rename_all = "camelCase")]
    Approved {
        /// Amount transferable from the unapplied receipt (`min(received, new_total)`).
        transferable: Money,
        /// Remaining supplementary difference requiring separate payer payment (`max(0, new_total - received)`).
        supplementary_due: Money,
        /// Always `false`: never auto-charge the difference.
        auto_charge: bool,
    },
}

/// Compare quote acceptance, payment deadline, trusted attempt start, and confirmation time
/// to separate closed-basis and late receipts from the active contract without auto-charge.
pub fn evaluate_closed_basis_payment(
    invoice_status: &str,
    invoice_open: Money,
    received: Money,
    timing: PaymentTimingEvidence,
    new_calculation_total: Option<Money>,
) -> Result<ClosedBasisDecision, ProblemCode> {
    if let (Some(acc), Some(dl)) = (timing.quote_accepted_at, timing.payment_deadline)
        && acc.inner() > dl.inner()
    {
        return Err(ProblemCode::QuoteStale);
    }
    let disposition = classify_payment_arrival(
        invoice_status,
        invoice_open,
        received,
        timing.attempt_started_at,
        timing.confirmed_at,
        timing.payment_deadline,
        new_calculation_total,
        timing.late_policy,
    )?;
    let closure_reason = match &disposition {
        PaymentArrivalDisposition::SettleEligible => ClosedBasisReason::Open,
        PaymentArrivalDisposition::LateAfterDeadlineHeld { .. } => {
            ClosedBasisReason::LateAfterDeadlineNoRule
        }
        PaymentArrivalDisposition::ClosedBasisHeld { .. } => match invoice_status {
            "paid" => ClosedBasisReason::InvoicePaid,
            "uncollectible" => ClosedBasisReason::InvoiceUncollectible,
            "void" | "closed_no_effect" => ClosedBasisReason::InvoiceVoided,
            _ => ClosedBasisReason::OpenBalanceZero,
        },
    };
    let (allow, supplementary_due) = match &disposition {
        PaymentArrivalDisposition::SettleEligible => (true, None),
        PaymentArrivalDisposition::ClosedBasisHeld {
            supplementary_due, ..
        } => (false, *supplementary_due),
        PaymentArrivalDisposition::LateAfterDeadlineHeld { .. } => (false, None),
    };
    Ok(ClosedBasisDecision {
        disposition,
        closure_reason,
        timing,
        allow_allocation: allow,
        allow_service_issuance: allow,
        auto_charge_allowed: false,
        contract_repriced: false,
        unapplied_received: received,
        supplementary_due,
    })
}

/// Validate transferring held closed-basis funds to a newly accepted E31 contract:
/// - Replays return `AlreadyApplied` without a second transfer.
/// - Any pending or confirmed refund hold blocks transfer (`RecoveryRequired`).
/// - Unaccepted E31 contract blocks transfer (`InvoiceTransitionInvalid`).
/// - Positive supplementary difference requires an explicit agreement ref (`ValidationInvalid`).
pub fn evaluate_transfer_to_new_contract(
    decision: &ClosedBasisDecision,
    request: &TransferToNewContractRequest,
    applied_transfer_keys: &BTreeSet<String>,
) -> Result<TransferDecision, ProblemCode> {
    if !valid_reference(&request.transfer_key)
        || !valid_reference(&request.new_contract_ref)
        || request.pending_or_confirmed_refund_minor < 0
        || request.new_calculation_total.minor <= 0
    {
        return Err(ProblemCode::ValidationInvalid);
    }
    if applied_transfer_keys.contains(&request.transfer_key) {
        return Ok(TransferDecision::AlreadyApplied);
    }
    if !matches!(
        decision.disposition,
        PaymentArrivalDisposition::ClosedBasisHeld { .. }
            | PaymentArrivalDisposition::LateAfterDeadlineHeld { .. }
    ) {
        return Err(ProblemCode::InvoiceTransitionInvalid);
    }
    if request.pending_or_confirmed_refund_minor > 0 {
        return Err(ProblemCode::RecoveryRequired);
    }
    if !request.new_contract_accepted {
        return Err(ProblemCode::InvoiceTransitionInvalid);
    }
    if request.new_calculation_total.currency != decision.unapplied_received.currency {
        return Err(ProblemCode::MoneyCurrencyMismatch);
    }
    let diff = request
        .new_calculation_total
        .minor
        .checked_sub(decision.unapplied_received.minor)
        .ok_or(ProblemCode::ValidationInvalid)?;
    if diff > 0
        && request
            .supplementary_agreement_ref
            .as_deref()
            .is_none_or(|r| !valid_reference(r))
    {
        return Err(ProblemCode::ValidationInvalid);
    }
    let currency = decision.unapplied_received.currency;
    let transferable = decision
        .unapplied_received
        .minor
        .min(request.new_calculation_total.minor);
    Ok(TransferDecision::Approved {
        transferable: Money::new(transferable, currency),
        supplementary_due: Money::new(diff.max(0), currency),
        auto_charge: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SettlementOption;

    fn rub(minor: i64) -> Money {
        Money::new(minor, "RUB".parse().expect("RUB"))
    }

    fn ts(raw: &str) -> UtcTimestamp {
        raw.parse().expect("ts")
    }

    #[test]
    fn z57_separates_closed_basis_and_late_payment_and_guards_transfer() {
        let timing = PaymentTimingEvidence {
            quote_accepted_at: Some(ts("2026-12-27T10:00:00Z")),
            payment_deadline: Some(ts("2026-12-28T00:00:00Z")),
            attempt_started_at: Some(ts("2026-12-27T12:00:00Z")),
            confirmed_at: ts("2026-12-27T12:05:00Z"),
            late_policy: LateConfirmationPolicy::SettlementReview,
            active_contract_ref: Some("ctr-active-p".into()),
            quote_revision_digest: Some(format!("sha256:{}", "a".repeat(64))),
        };
        let decision =
            evaluate_closed_basis_payment("paid", rub(0), rub(31_500), timing, Some(rub(33_000)))
                .expect("closed basis decision");
        assert_eq!(decision.closure_reason, ClosedBasisReason::InvoicePaid);
        assert!(!decision.allow_allocation);
        assert!(!decision.allow_service_issuance);
        assert!(!decision.auto_charge_allowed);
        assert!(!decision.contract_repriced);
        assert_eq!(decision.supplementary_due, Some(rub(1_500)));
        assert!(matches!(
            decision.disposition,
            PaymentArrivalDisposition::ClosedBasisHeld { ref options, .. }
            if options == &[SettlementOption::Refund, SettlementOption::SupplementaryAgreement]
        ));

        // Started before deadline, confirmed after deadline without explicit rule -> held.
        let late = evaluate_closed_basis_payment(
            "issued",
            rub(31_500),
            rub(31_500),
            PaymentTimingEvidence {
                quote_accepted_at: Some(ts("2026-12-27T10:00:00Z")),
                payment_deadline: Some(ts("2026-12-28T00:00:00Z")),
                attempt_started_at: Some(ts("2026-12-27T23:59:59Z")),
                confirmed_at: ts("2026-12-28T00:00:01Z"),
                late_policy: LateConfirmationPolicy::SettlementReview,
                active_contract_ref: Some("ctr-active-p".into()),
                quote_revision_digest: None,
            },
            None,
        )
        .expect("late decision");
        assert_eq!(
            late.closure_reason,
            ClosedBasisReason::LateAfterDeadlineNoRule
        );
        assert!(!late.allow_allocation);
        assert!(!late.allow_service_issuance);

        let mut applied = BTreeSet::new();
        let req = TransferToNewContractRequest {
            transfer_key: "xfer-z57-1".into(),
            new_contract_ref: "ctr-e31-33000".into(),
            new_contract_accepted: true,
            new_calculation_total: rub(33_000),
            supplementary_agreement_ref: Some("agr-1500".into()),
            pending_or_confirmed_refund_minor: 0,
        };
        // Blocked while refund hold exists.
        assert_eq!(
            evaluate_transfer_to_new_contract(
                &decision,
                &TransferToNewContractRequest {
                    pending_or_confirmed_refund_minor: 1,
                    ..req.clone()
                },
                &applied
            ),
            Err(ProblemCode::RecoveryRequired)
        );
        // Blocked while new E31 contract is not accepted.
        assert_eq!(
            evaluate_transfer_to_new_contract(
                &decision,
                &TransferToNewContractRequest {
                    new_contract_accepted: false,
                    ..req.clone()
                },
                &applied
            ),
            Err(ProblemCode::InvoiceTransitionInvalid)
        );
        // Blocked when supplementary 1500 has no explicit agreement.
        assert_eq!(
            evaluate_transfer_to_new_contract(
                &decision,
                &TransferToNewContractRequest {
                    supplementary_agreement_ref: None,
                    ..req.clone()
                },
                &applied
            ),
            Err(ProblemCode::ValidationInvalid)
        );
        // Approved transfer preserves auto_charge = false and reports 1500 supplementary.
        assert_eq!(
            evaluate_transfer_to_new_contract(&decision, &req, &applied),
            Ok(TransferDecision::Approved {
                transferable: rub(31_500),
                supplementary_due: rub(1_500),
                auto_charge: false,
            })
        );
        applied.insert(req.transfer_key.clone());
        // Replay excludes second transfer.
        assert_eq!(
            evaluate_transfer_to_new_contract(&decision, &req, &applied),
            Ok(TransferDecision::AlreadyApplied)
        );
    }
}
