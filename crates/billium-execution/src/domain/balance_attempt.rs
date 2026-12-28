use billium_core::{Money, PrefixedUlid, ProblemCode, UtcTimestamp};
use billium_platform::valid_reference;
use serde::{Deserialize, Serialize};

/// Policy governing a payment started before its deadline and confirmed after it.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LateConfirmationPolicy {
    /// Hold for settlement review when no explicit late-confirmation rule is approved.
    #[default]
    SettlementReview,
    /// Permit settlement when the attempt started strictly before the deadline.
    AllowStartedBeforeDeadline,
}

impl LateConfirmationPolicy {
    /// Wire/DB identifier.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::SettlementReview => "settlement_review",
            Self::AllowStartedBeforeDeadline => "allow_started_before_deadline",
        }
    }

    /// Parse from DB representation.
    pub fn parse(raw: &str) -> Result<Self, ProblemCode> {
        match raw {
            "settlement_review" => Ok(Self::SettlementReview),
            "allow_started_before_deadline" => Ok(Self::AllowStartedBeforeDeadline),
            _ => Err(ProblemCode::LookupUnavailable),
        }
    }
}

/// Request to reserve a single payment attempt for the remaining open balance of an issued invoice.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct InvoicePaymentRequest {
    /// Originating business context.
    pub source_context: String,
    /// Stable business intent identity, independent of command retry keys.
    pub intent_ref: String,
    /// Provider idempotency identity persisted before egress.
    pub operation_ref: String,
    /// Merchant revision selected by the caller.
    pub merchant_revision_ref: String,
    /// Billing account owning the invoice.
    pub billing_account_ref: String,
    /// Issued invoice whose remaining balance is being reserved.
    pub invoice_ref: String,
    /// Requested payment method code, checked against authoritative allowed methods.
    pub payment_method: String,
    /// Exact remaining amount to reserve.
    pub money: Money,
    /// Payment initiation deadline; must not exceed invoice due date if present.
    pub deadline: UtcTimestamp,
    /// Policy applied if confirmation arrives after the deadline.
    #[serde(default)]
    pub late_policy: LateConfirmationPolicy,
    /// True only when the contract permits partial settlement below the declared amount.
    #[serde(default)]
    pub allow_partial_settlement: bool,
}

impl InvoicePaymentRequest {
    /// Validate syntax and positivity before touching locks.
    pub fn validate(&self) -> Result<(), ProblemCode> {
        let valid_refs = [
            &self.source_context,
            &self.intent_ref,
            &self.operation_ref,
            &self.merchant_revision_ref,
            &self.billing_account_ref,
            &self.invoice_ref,
            &self.payment_method,
        ]
        .into_iter()
        .all(|r| valid_reference(r));
        if self.money.minor <= 0 || !valid_refs {
            return Err(ProblemCode::ValidationInvalid);
        }
        Ok(())
    }

    /// Convert to the base execution intent stored in `billium_execution_reservation`.
    pub fn to_payment_intent(&self) -> crate::PaymentIntent {
        crate::PaymentIntent {
            source_context: self.source_context.clone(),
            intent_ref: self.intent_ref.clone(),
            operation_ref: self.operation_ref.clone(),
            merchant_revision_ref: self.merchant_revision_ref.clone(),
            money: self.money,
        }
    }
}

/// Authoritative invoice snapshot read under row lock.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct InvoiceBasisSnapshot {
    /// Current invoice status (`draft`, `issued`, `partially_paid`, `paid`, `uncollectible`).
    pub status: String,
    /// Current open balance (`total - credited - allocated`).
    pub open: Money,
    /// Optional authoritative payment deadline from invoice obligations.
    pub due_at: Option<UtcTimestamp>,
}

/// Coarse outcome state of a reserved invoice payment attempt.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttemptState {
    /// Reserved or dispatched without a confirmed terminal outcome. Never released on timeout.
    Pending,
    /// Provider confirmed the exact effect.
    Confirmed,
    /// Provider confirmed no financial effect occurred. Unlocks a new attempt after re-reading debt.
    Declined,
}

/// Latest persisted attempt linked to the locked invoice.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PriorInvoiceAttempt {
    /// Reservation identifier.
    pub reservation_ref: PrefixedUlid,
    /// Caller source context frozen at reservation time.
    pub source_context: String,
    /// Business intent identifier.
    pub intent_ref: String,
    /// Provider operation identifier.
    pub operation_ref: String,
    /// Merchant revision reference frozen at reservation time.
    pub merchant_revision_ref: String,
    /// Billing account owning the invoice.
    pub billing_account_ref: String,
    /// Invoice reference bound to the reservation.
    pub invoice_ref: String,
    /// Payment method frozen at reservation time.
    pub payment_method: String,
    /// Reserved amount.
    pub money: Money,
    /// Deadline frozen at reservation time.
    pub deadline: UtcTimestamp,
    /// Late confirmation policy frozen at reservation time.
    pub late_policy: LateConfirmationPolicy,
    /// Whether partial settlement below the declared amount is permitted.
    pub allow_partial_settlement: bool,
    /// Current outcome state.
    pub state: AttemptState,
    /// Timestamp when provider egress started, if dispatched.
    pub started_at: Option<UtcTimestamp>,
}

/// Decision produced under the invoice lock before creating any durable reservation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReserveDecision {
    /// Exact replay of an already-admitted attempt; do not start a second egress.
    ReplayExisting,
    /// All guards passed; create a new reservation and binding.
    CreateNew,
}

/// Check prior attempt state, remaining balance, allowed payment method, and deadline under lock.
pub fn evaluate_invoice_attempt(
    request: &InvoicePaymentRequest,
    basis: &InvoiceBasisSnapshot,
    prior: Option<&PriorInvoiceAttempt>,
    allowed_methods: &[&str],
    now: UtcTimestamp,
) -> Result<ReserveDecision, ProblemCode> {
    request.validate()?;
    if let Some(prev) = prior {
        if prev.intent_ref == request.intent_ref || prev.operation_ref == request.operation_ref {
            let same = prev.source_context == request.source_context
                && prev.intent_ref == request.intent_ref
                && prev.operation_ref == request.operation_ref
                && prev.merchant_revision_ref == request.merchant_revision_ref
                && prev.billing_account_ref == request.billing_account_ref
                && prev.invoice_ref == request.invoice_ref
                && prev.payment_method == request.payment_method
                && prev.money == request.money
                && prev.deadline.inner() == request.deadline.inner()
                && prev.late_policy == request.late_policy
                && prev.allow_partial_settlement == request.allow_partial_settlement;
            return if same {
                Ok(ReserveDecision::ReplayExisting)
            } else {
                Err(ProblemCode::IdempotencyConflict)
            };
        }
        match prev.state {
            AttemptState::Pending => return Err(ProblemCode::RecoveryRequired),
            AttemptState::Confirmed => return Err(ProblemCode::IdempotencyConflict),
            AttemptState::Declined => {}
        }
    }
    match basis.status.as_str() {
        "issued" | "partially_paid" => {}
        "draft" => return Err(ProblemCode::InvoiceTransitionInvalid),
        _ => return Err(ProblemCode::InvoiceFrozen),
    }
    if basis.open.currency != request.money.currency {
        return Err(ProblemCode::MoneyCurrencyMismatch);
    }
    if basis.open.minor <= 0 || request.money.minor > basis.open.minor {
        return Err(ProblemCode::AllocationExceedsOpen);
    }
    if request.money.minor != basis.open.minor {
        return Err(ProblemCode::ValidationInvalid);
    }
    if !allowed_methods.contains(&request.payment_method.as_str()) {
        return Err(ProblemCode::CapabilityUnsupported);
    }
    if now.inner() >= request.deadline.inner()
        || basis
            .due_at
            .is_some_and(|due| now.inner() >= due.inner() || request.deadline.inner() > due.inner())
    {
        return Err(ProblemCode::KeyExpired);
    }
    Ok(ReserveDecision::CreateNew)
}

/// Customer-visible resolution option when funds arrive for a closed invoice.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SettlementOption {
    /// Return the received amount to the payer.
    Refund,
    /// Seek explicit agreement for the supplementary difference on the new calculation.
    SupplementaryAgreement,
}

/// Disposition of an arriving confirmed payment relative to invoice state and deadline.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "disposition", rename_all = "snake_case")]
pub enum PaymentArrivalDisposition {
    /// Payment may proceed to explicit allocation.
    SettleEligible,
    /// Payment arrived for a closed invoice or zero open balance; held separately.
    #[serde(rename_all = "camelCase")]
    ClosedBasisHeld {
        /// Stable hold reason.
        reason: String,
        /// Amount received on the closed basis.
        received: Money,
        /// Positive difference against a newer calculation, if supplied.
        supplementary_due: Option<Money>,
        /// Never auto-charge the difference.
        auto_charge: bool,
        /// Never auto-issue provisioning rights.
        auto_issue: bool,
        /// Allowed operator/customer actions.
        options: Vec<SettlementOption>,
    },
    /// Payment started before the deadline but confirmed after it without an explicit rule.
    #[serde(rename_all = "camelCase")]
    LateAfterDeadlineHeld {
        /// Stable hold reason.
        reason: String,
        /// Amount confirmed after the deadline.
        received: Money,
        /// Never auto-charge.
        auto_charge: bool,
        /// Never auto-issue provisioning rights.
        auto_issue: bool,
    },
}

/// Reason emitted when confirmation arrives after deadline without an explicit rule.
pub const LATE_CONFIRMATION_REASON: &str = "confirmed_after_deadline_without_rule";

/// Classify an arriving confirmed payment against closed-invoice and deadline rules.
#[expect(
    clippy::too_many_arguments,
    reason = "Pure classifier takes the exact invoice, payment, timing, and policy inputs"
)]
pub fn classify_payment_arrival(
    invoice_status: &str,
    invoice_open: Money,
    received: Money,
    started_at: Option<UtcTimestamp>,
    confirmed_at: UtcTimestamp,
    deadline: Option<UtcTimestamp>,
    new_calculation_total: Option<Money>,
    late_policy: LateConfirmationPolicy,
) -> Result<PaymentArrivalDisposition, ProblemCode> {
    if invoice_open.currency != received.currency {
        return Err(ProblemCode::MoneyCurrencyMismatch);
    }
    if received.minor <= 0 {
        return Err(ProblemCode::ValidationInvalid);
    }
    let closed = invoice_open.minor == 0
        || matches!(
            invoice_status,
            "paid" | "uncollectible" | "void" | "closed_no_effect"
        );
    if closed {
        let supplementary_due = match new_calculation_total {
            Some(total) => {
                if total.currency != received.currency {
                    return Err(ProblemCode::MoneyCurrencyMismatch);
                }
                let diff = total.minor - received.minor;
                (diff > 0).then_some(Money::new(diff, received.currency))
            }
            None => None,
        };
        return Ok(PaymentArrivalDisposition::ClosedBasisHeld {
            reason: crate::CLOSED_BASIS_REASON.into(),
            received,
            supplementary_due,
            auto_charge: false,
            auto_issue: false,
            options: vec![
                SettlementOption::Refund,
                SettlementOption::SupplementaryAgreement,
            ],
        });
    }
    if let Some(d) = deadline
        && confirmed_at.inner() > d.inner()
    {
        let permitted_late = late_policy == LateConfirmationPolicy::AllowStartedBeforeDeadline
            && started_at.is_some_and(|s| s.inner() < d.inner());
        if !permitted_late {
            return Ok(PaymentArrivalDisposition::LateAfterDeadlineHeld {
                reason: LATE_CONFIRMATION_REASON.into(),
                received,
                auto_charge: false,
                auto_issue: false,
            });
        }
    }
    Ok(PaymentArrivalDisposition::SettleEligible)
}

/// Read the latest reserved attempt bound to an invoice.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReadInvoicePayment {
    /// Billing account owning the invoice.
    pub billing_account_ref: String,
    /// Invoice reference to inspect.
    pub invoice_ref: String,
    /// Optional newer calculation total for closed-invoice supplementary delta reporting.
    #[serde(default)]
    pub new_calculation_total: Option<Money>,
}

/// Scoped read model used by checkout recovery ("Проверить оплату").
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InvoicePaymentView {
    /// Frozen reservation identity.
    pub reservation_ref: PrefixedUlid,
    /// Provider attempt identity once started.
    pub attempt_ref: Option<PrefixedUlid>,
    /// Business intent identity.
    pub intent_ref: String,
    /// Provider operation idempotency key.
    pub operation_ref: String,
    /// Billing account owning the invoice.
    pub billing_account_ref: String,
    /// Invoice reference.
    pub invoice_ref: String,
    /// Frozen payment method.
    pub payment_method: String,
    /// Reserved amount.
    pub money: Money,
    /// Attempt outcome state.
    pub state: AttemptState,
    /// Dispatch start timestamp, if egress was claimed.
    pub started_at: Option<UtcTimestamp>,
    /// Frozen payment deadline.
    pub deadline: UtcTimestamp,
    /// Frozen late confirmation policy.
    pub late_policy: LateConfirmationPolicy,
    /// Current invoice status.
    pub invoice_status: String,
    /// Current open balance on the invoice.
    pub invoice_open: Money,
    /// True when the buyer may poll the existing attempt outcome.
    pub check_payment_allowed: bool,
    /// True only after a confirmed decline while positive open balance remains.
    pub new_attempt_allowed: bool,
    /// Always false while outcome is unknown or before explicit settlement.
    pub debit_allowed: bool,
    /// Always false from execution alone; requires confirmed payment and explicit allocation.
    pub issuance_allowed: bool,
    /// Closed-basis or late-confirmation disposition when applicable.
    pub arrival_disposition: Option<PaymentArrivalDisposition>,
    /// True when one or more callbacks were quarantined for reconciliation.
    #[serde(default)]
    pub reconciliation_required: bool,
    /// Accepted verified callback revisions preserved for audit.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub verified_responses: Vec<super::VerifiedCallbackRecord>,
    /// Isolated/quarantined callback responses with explicit mismatch reasons.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub quarantined_callbacks: Vec<super::QuarantinedCallback>,
}

#[cfg(test)]
#[path = "balance_attempt_tests.rs"]
mod tests;
