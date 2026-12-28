use billium_core::{DecimalId, PrefixedUlid, ProblemCode, UtcTimestamp};
use billium_platform::valid_reference;
use serde::{Deserialize, Serialize};

use super::{ArchivedCallback, CallbackState, PaymentAction, PaymentAttempt, VerifiedCharge};
use billium_core::Money;

/// Specific reconciliation reason recorded when a verified or unverified callback
/// cannot be accepted as confirmation of the declared attempt.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CallbackMismatchReason {
    /// Signature or archive integrity verification failed.
    SignatureInvalid,
    /// Event identifier inside the signed body differs from custody metadata.
    EventIdMismatch,
    /// Same event identifier reused for conflicting operation or economic material.
    EventIdReusedWithConflict,
    /// Environment/contour does not match the scoped attempt.
    EnvironmentMismatch,
    /// Seller reference does not match the scoped attempt.
    SellerMismatch,
    /// Merchant account or revision does not match the frozen reservation.
    MerchantMismatch,
    /// Payer/customer reference does not match the invoice owner.
    PayerMismatch,
    /// Currency in the payment amount or cumulative totals differs from the attempt.
    CurrencyMismatch,
    /// Order / business intent reference does not match the reservation.
    OrderMismatch,
    /// Invoice reference does not match the bound invoice.
    InvoiceMismatch,
    /// Attempt reference does not match the persisted attempt.
    AttemptMismatch,
    /// Operation reference does not match the persisted attempt.
    OperationMismatch,
    /// Provider action does not match the persisted attempt action.
    ActionMismatch,
    /// Execute/capture confirmation lacks captured funds (authorization alone is insufficient).
    CaptureRequired,
    /// Confirmed amount is smaller than the declared attempt while partial settlement is disallowed.
    AmountMismatch,
    /// Confirmed amount exceeds the declared attempt amount.
    AmountExceedsAttempt,
    /// Missing or invalid stable effect identifier on a positive confirmed outcome.
    InvalidEffectIdentity,
    /// Negative amount or cumulative total.
    InvalidAmount,
    /// Terminal state regression or conflicting revision material.
    RevisionConflict,
}

impl CallbackMismatchReason {
    /// Stable machine-readable wire/DB reason code.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::SignatureInvalid => "signature_invalid",
            Self::EventIdMismatch => "event_id_mismatch",
            Self::EventIdReusedWithConflict => "event_id_reused_with_conflict",
            Self::EnvironmentMismatch => "environment_mismatch",
            Self::SellerMismatch => "seller_mismatch",
            Self::MerchantMismatch => "merchant_mismatch",
            Self::PayerMismatch => "payer_mismatch",
            Self::CurrencyMismatch => "currency_mismatch",
            Self::OrderMismatch => "order_mismatch",
            Self::InvoiceMismatch => "invoice_mismatch",
            Self::AttemptMismatch => "attempt_mismatch",
            Self::OperationMismatch => "operation_mismatch",
            Self::ActionMismatch => "action_mismatch",
            Self::CaptureRequired => "capture_required",
            Self::AmountMismatch => "amount_mismatch",
            Self::AmountExceedsAttempt => "amount_exceeds_attempt",
            Self::InvalidEffectIdentity => "invalid_effect_identity",
            Self::InvalidAmount => "invalid_amount",
            Self::RevisionConflict => "revision_conflict",
        }
    }

    /// Corresponding Billium problem catalog code.
    pub const fn problem_code(self) -> ProblemCode {
        match self {
            Self::SignatureInvalid => ProblemCode::AuthDenied,
            _ => ProblemCode::ObservationConflict,
        }
    }
}

/// Classification of a verified callback that passed all binding checks.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CallbackMatchOutcome {
    /// Full declared amount captured (or refunded/voided).
    FullConfirmed,
    /// Contract explicitly permits partial payment; accepted separately from mismatch.
    PartialPaymentAccepted,
    /// Authorization succeeded without fund capture; no cash effect or issuance permitted.
    AuthorizedOnly,
    /// Terminal authenticated absence of financial effect.
    TerminalNoEffect,
    /// Pending or unknown provider state.
    InProgress,
}

/// Expected immutable binding coordinates assembled from tenant scope, reservation,
/// persisted attempt, and optional E46 invoice binding.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VerifiedCallbackExpectation {
    /// Tenant environment/contour.
    pub environment: String,
    /// Seller reference owning the payment.
    pub seller_ref: String,
    /// Payer/customer reference on the bound invoice, when bound to an invoice.
    pub payer_ref: Option<String>,
    /// Invoice reference bound to the attempt, when bound to an invoice.
    pub invoice_ref: Option<String>,
    /// Whether the contract permits partial settlement below the declared attempt amount.
    pub allow_partial_settlement: bool,
    /// Whether invoice-bound callbacks must explicitly carry payer, order, invoice, and attempt fields.
    pub require_invoice_coordinates: bool,
}

/// Validate a verified callback against archived custody metadata, frozen attempt,
/// and expected scope/invoice coordinates. Distinguishes capture from authorization
/// and authorized partial payments from amount discrepancies.
pub fn match_verified_callback(
    evidence: &ArchivedCallback,
    charge: &VerifiedCharge,
    attempt: &PaymentAttempt,
    expected: &VerifiedCallbackExpectation,
) -> Result<CallbackMatchOutcome, CallbackMismatchReason> {
    let root = &attempt.reservation;
    let material = &charge.material;
    if charge.provider_event_id != evidence.provider_event_id {
        return Err(CallbackMismatchReason::EventIdMismatch);
    }
    if let Some(env) = &charge.environment {
        if env != &expected.environment {
            return Err(CallbackMismatchReason::EnvironmentMismatch);
        }
    } else if expected.require_invoice_coordinates {
        return Err(CallbackMismatchReason::EnvironmentMismatch);
    }
    if let Some(seller) = &charge.seller_ref {
        if seller != &expected.seller_ref {
            return Err(CallbackMismatchReason::SellerMismatch);
        }
    } else if expected.require_invoice_coordinates {
        return Err(CallbackMismatchReason::SellerMismatch);
    }
    if charge.merchant_account_ref != root.admission.merchant.account_ref
        || evidence.merchant_revision_ref != root.admission.merchant.revision_ref
    {
        return Err(CallbackMismatchReason::MerchantMismatch);
    }
    if let Some(exp_payer) = &expected.payer_ref {
        match &charge.payer_ref {
            Some(got) if got == exp_payer => {}
            Some(_) => return Err(CallbackMismatchReason::PayerMismatch),
            None if expected.require_invoice_coordinates => {
                return Err(CallbackMismatchReason::PayerMismatch);
            }
            None => {}
        }
    } else if charge.payer_ref.is_some() {
        return Err(CallbackMismatchReason::PayerMismatch);
    }
    if let Some(order) = &charge.order_ref {
        if order != &root.intent.intent_ref {
            return Err(CallbackMismatchReason::OrderMismatch);
        }
    } else if expected.require_invoice_coordinates {
        return Err(CallbackMismatchReason::OrderMismatch);
    }
    if let Some(exp_inv) = &expected.invoice_ref {
        match &charge.invoice_ref {
            Some(got) if got == exp_inv => {}
            Some(_) => return Err(CallbackMismatchReason::InvoiceMismatch),
            None if expected.require_invoice_coordinates => {
                return Err(CallbackMismatchReason::InvoiceMismatch);
            }
            None => {}
        }
    } else if charge.invoice_ref.is_some() {
        return Err(CallbackMismatchReason::InvoiceMismatch);
    }
    if let Some(att_ref) = &charge.attempt_ref {
        if att_ref != &attempt.attempt_ref {
            return Err(CallbackMismatchReason::AttemptMismatch);
        }
    } else if expected.require_invoice_coordinates {
        return Err(CallbackMismatchReason::AttemptMismatch);
    }
    if charge.operation_ref != attempt.operation.operation_ref {
        return Err(CallbackMismatchReason::OperationMismatch);
    }
    if material.action != attempt.operation.action {
        return Err(CallbackMismatchReason::ActionMismatch);
    }
    if charge.money.currency != attempt.operation.money.currency
        || material
            .totals()
            .iter()
            .any(|m| m.currency != charge.money.currency)
    {
        return Err(CallbackMismatchReason::CurrencyMismatch);
    }
    if charge.money.minor < 0 || material.totals().iter().any(|m| m.minor < 0) {
        return Err(CallbackMismatchReason::InvalidAmount);
    }
    if material.state == CallbackState::Succeeded
        && (charge.money.minor == 0 || !valid_reference(&charge.stable_effect_id))
    {
        return Err(CallbackMismatchReason::InvalidEffectIdentity);
    }
    if material.state == CallbackState::Failed && charge.money.minor != 0 {
        return Err(CallbackMismatchReason::InvalidAmount);
    }
    let effect_total = match material.action {
        PaymentAction::Execute | PaymentAction::Capture => material.captured_total,
        PaymentAction::Authorize => material.authorized_total,
        PaymentAction::Refund => material.refunded_total,
        PaymentAction::Void => material.voided_total,
        PaymentAction::Cancel => return Err(CallbackMismatchReason::ActionMismatch),
    };
    if matches!(
        material.state,
        CallbackState::Pending | CallbackState::Unknown
    ) {
        return Ok(CallbackMatchOutcome::InProgress);
    }
    if material.state == CallbackState::Failed {
        return Ok(CallbackMatchOutcome::TerminalNoEffect);
    }
    if charge.money.minor > effect_total.minor {
        return Err(
            if matches!(
                material.action,
                PaymentAction::Execute | PaymentAction::Capture
            ) {
                CallbackMismatchReason::CaptureRequired
            } else {
                CallbackMismatchReason::AmountMismatch
            },
        );
    }
    if material.action == PaymentAction::Authorize {
        return Ok(CallbackMatchOutcome::AuthorizedOnly);
    }
    if expected.require_invoice_coordinates && charge.money.minor > attempt.operation.money.minor {
        return Err(CallbackMismatchReason::AmountExceedsAttempt);
    }
    if charge.money.minor < attempt.operation.money.minor {
        if (!expected.require_invoice_coordinates || expected.allow_partial_settlement)
            && matches!(
                material.action,
                PaymentAction::Execute | PaymentAction::Capture
            )
        {
            return Ok(CallbackMatchOutcome::PartialPaymentAccepted);
        }
        return Err(CallbackMismatchReason::AmountMismatch);
    }
    Ok(CallbackMatchOutcome::FullConfirmed)
}

/// Immutable record of an isolated/quarantined callback response kept for reconciliation.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuarantinedCallback {
    /// Archived callback evidence identity.
    pub evidence_ref: PrefixedUlid,
    /// Provider event identifier from custody metadata.
    pub provider_event_id: String,
    /// Matched operation reference, when known.
    pub operation_ref: Option<String>,
    /// Matched attempt reference, when known.
    pub attempt_ref: Option<PrefixedUlid>,
    /// Stable reconciliation reason code.
    pub reason: String,
    /// Human/diagnostic detail (never contains secrets).
    pub detail: String,
    /// Timestamp when the callback was isolated.
    pub recorded_at: UtcTimestamp,
}

/// Summary of an accepted verified callback revision retained in response history.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VerifiedCallbackRecord {
    /// Archived callback evidence identity.
    pub evidence_ref: PrefixedUlid,
    /// Provider event identifier authenticated in the archived frame.
    pub provider_event_id: String,
    /// Operation reference confirmed by the callback.
    pub operation_ref: String,
    /// Normalized provider state.
    pub state: CallbackState,
    /// Confirmed or reported amount.
    pub money: Money,
    /// Monotonic provider revision as decimal string.
    pub provider_revision: DecimalId,
}

#[cfg(test)]
#[path = "callback_match_tests.rs"]
mod tests;
