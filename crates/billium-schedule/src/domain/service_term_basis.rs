use billium_core::{ProblemCode, UtcTimestamp, WireMoney, decimal_i64};
use billium_ledger::{
    ALLOCATION_DISTRIBUTION_VERSION_V1, AllocationDistributionV1, AllocationReconciliationStatus,
    validate_distribution_version,
};
use billium_platform::valid_reference;
use billium_usage::digest;
use jiff::tz::TimeZone;
use serde::{Deserialize, Serialize};

use super::{ScheduleTerms, ServiceTermError, WaitReason};

/// Commercial start cadence governing how service start/end boundaries are computed.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StartProfile {
    /// Each target point gets a full period of identical duration starting on its own readiness.
    SeparatePerTarget,
    /// Shared end boundary; mid-period starts apply calendar-day proration via E32.
    AlignedPeriodProrated,
}

/// Target deployment kind determining which readiness evidence is required before start.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ServiceTargetKind {
    /// Cloud site requiring a technical probe without paid entitlement (D27b ordering rule).
    CloudSite,
    /// Local installation starting only on the contract-defined activation receipt.
    LocalActivation,
}

/// Immutable reference binding one commercial order line (E30) to its billing contract.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct OrderLineRef {
    /// Confirmed order identifier (e.g., `k8`).
    pub order_ref: String,
    /// Quote snapshot reference (e.g., `q8`).
    pub quote_ref: String,
    /// Verified E26/E30 quote revision digest (`sha256:...`).
    pub quote_revision_digest: String,
    /// Subscription identity owning this service line.
    pub subscription_ref: String,
    /// Contract identity governing timezone and start profile.
    pub contract_ref: String,
    /// Target billing period identifier.
    pub period_ref: String,
    /// Commercial order line reference.
    pub line_ref: String,
    /// Ledger obligation reference expected in E48 allocation distribution.
    pub obligation_ref: String,
    /// Exact target installation or site reference bound to this line.
    pub target_ref: String,
    /// Cloud or local target classification.
    pub target_kind: ServiceTargetKind,
    /// Owning customer/tenant reference.
    pub tenant_ref: String,
    /// Billing account owning the invoice and obligations.
    pub billing_account_ref: String,
    /// Expected exact line amount in minor units.
    pub expected_amount: WireMoney,
    /// Expected placement/assignment version (e.g., `7`).
    #[serde(with = "decimal_i64")]
    pub expected_assignment_version: i64,
    /// Expected product entitlement edition (e.g., `12`).
    #[serde(with = "decimal_i64")]
    pub expected_edition: i64,
    /// Start cadence profile for this line.
    pub start_profile: StartProfile,
    /// Pinned calendar, timezone, component, and price reference.
    pub terms: ScheduleTerms,
}

impl OrderLineRef {
    /// Validate all references, digest format, numeric bounds, and IANA timezone.
    pub fn validate(&self) -> Result<(), ServiceTermError> {
        let refs_ok = [
            self.order_ref.as_str(),
            self.quote_ref.as_str(),
            self.subscription_ref.as_str(),
            self.contract_ref.as_str(),
            self.period_ref.as_str(),
            self.line_ref.as_str(),
            self.obligation_ref.as_str(),
            self.target_ref.as_str(),
            self.tenant_ref.as_str(),
            self.billing_account_ref.as_str(),
            self.terms.component.component_ref.as_str(),
            self.terms.component.agreement_ref.as_str(),
            self.terms.component.customer_ref.as_str(),
            self.terms.component.billing_account_ref.as_str(),
            self.terms.component.price.price_ref.as_str(),
        ]
        .into_iter()
        .all(valid_reference);
        if !refs_ok {
            return Err(ServiceTermError::new(
                ProblemCode::ValidationInvalid,
                "invalid_order_line_reference",
                "order line contains an invalid reference",
            ));
        }
        if !billium_ledger::valid_digest(&self.quote_revision_digest) {
            return Err(ServiceTermError::new(
                ProblemCode::ValidationInvalid,
                "quote_digest_invalid",
                "quote_revision_digest must be a valid sha256 digest",
            ));
        }
        if self.expected_amount.minor <= 0 {
            return Err(ServiceTermError::new(
                ProblemCode::ValidationInvalid,
                "invalid_expected_amount",
                "expected_amount must be strictly positive",
            ));
        }
        if self.expected_assignment_version <= 0 || self.expected_edition <= 0 {
            return Err(ServiceTermError::new(
                ProblemCode::ValidationInvalid,
                "invalid_expected_version",
                "expected assignment version and edition must be positive",
            ));
        }
        if self.terms.component.billing_account_ref != self.billing_account_ref {
            return Err(ServiceTermError::new(
                ProblemCode::ValidationInvalid,
                "billing_account_mismatch",
                "schedule component billing account does not match order line",
            ));
        }
        TimeZone::get(&self.terms.calendar.timezone).map_err(|_| {
            ServiceTermError::new(
                ProblemCode::ValidationInvalid,
                "invalid_timezone",
                "contract timezone is not a valid IANA identifier",
            )
        })?;
        Ok(())
    }

    /// Derive the deterministic transition key from `(contract, subscription, line, period)`.
    ///
    /// Delivery event IDs are intentionally excluded so redelivery with a new event ID
    /// resolves to the exact same transition record.
    pub fn transition_key(&self) -> Result<String, ServiceTermError> {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct KeyMaterial<'a> {
            contract_ref: &'a str,
            subscription_ref: &'a str,
            line_ref: &'a str,
            period_ref: &'a str,
        }
        let d = digest(
            &KeyMaterial {
                contract_ref: &self.contract_ref,
                subscription_ref: &self.subscription_ref,
                line_ref: &self.line_ref,
                period_ref: &self.period_ref,
            },
            "digest",
        )
        .map_err(|problem| {
            ServiceTermError::new(
                problem,
                "transition_key_failed",
                "failed to compute canonical transition key",
            )
        })?;
        Ok(format!("stx_{}", &d[7..55]))
    }
}

/// Verified payment confirmation extracted from an E48 `AllocationDistributionV1` envelope.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PaymentBasis {
    /// Contract version of the E48 distribution envelope (`v1`).
    pub contract_version: String,
    /// Monotonic distribution version string (`v1:<invRev>:<payRev>:<maxPostedSeq>`).
    pub distribution_version: String,
    /// Verified RFC 8785 JCS SHA-256 digest of the source distribution envelope.
    pub distribution_digest: String,
    /// Invoice owning the allocated obligation line.
    pub invoice_ref: String,
    /// Obligation reference bound to the order line.
    pub obligation_ref: String,
    /// Economic basis reference from the ledger line.
    pub basis_ref: String,
    /// Exact amount allocated to this line.
    pub allocated_amount: WireMoney,
    /// Remaining unpaid balance on this line (zero when ready for start).
    pub remaining_amount: WireMoney,
    /// Latest active allocation entry reference from the payment.
    pub allocation_ref: String,
    /// Timestamp when the payment basis was observed/confirmed.
    pub confirmed_at: UtcTimestamp,
}

/// Outcome of validating an E48 distribution envelope for one order line.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PaymentCheck {
    /// Line is fully allocated and cleared for start (subject to readiness).
    Confirmed(Box<PaymentBasis>),
    /// Payment is valid in structure/target/amount but held or awaiting settlement.
    Held(WaitReason, String),
}

impl PaymentBasis {
    /// Validate an E48 [`AllocationDistributionV1`] envelope against the pinned [`OrderLineRef`].
    ///
    /// Rejects unsupported contract versions, tampered digests, foreign accounts, wrong targets,
    /// and amount mismatches immediately without mutating service state.
    pub fn check_distribution(
        dist: &AllocationDistributionV1,
        order_line: &OrderLineRef,
        confirmed_at: UtcTimestamp,
    ) -> Result<PaymentCheck, ServiceTermError> {
        validate_distribution_version(&dist.contract_version).map_err(|problem| {
            ServiceTermError::new(
                problem,
                "distribution_version_unsupported",
                format!(
                    "unsupported allocation distribution version: {}",
                    dist.contract_version
                ),
            )
        })?;
        if dist.contract_version != ALLOCATION_DISTRIBUTION_VERSION_V1 {
            return Err(ServiceTermError::new(
                ProblemCode::SchemaUnsupported,
                "distribution_version_unsupported",
                "allocation distribution contract version must be v1",
            ));
        }
        let expected_digest = digest(dist, "digest").map_err(|problem| {
            ServiceTermError::new(
                problem,
                "distribution_digest_failed",
                "failed to verify allocation distribution digest",
            )
        })?;
        if dist.digest != expected_digest {
            return Err(ServiceTermError::new(
                ProblemCode::ValidationInvalid,
                "distribution_digest_mismatch",
                "allocation distribution digest does not match envelope contents",
            ));
        }
        if dist.billing_account_ref != order_line.billing_account_ref {
            return Err(ServiceTermError::new(
                ProblemCode::ValidationInvalid,
                "tenant_mismatch",
                "allocation distribution billing account does not match order line",
            ));
        }
        let line = dist
            .verify_target_binding(
                &order_line.billing_account_ref,
                &dist.invoice_ref,
                &order_line.obligation_ref,
            )
            .map_err(|problem| {
                ServiceTermError::new(
                    problem,
                    "target_mismatch",
                    format!(
                        "obligation {} not found in distribution {}",
                        order_line.obligation_ref, dist.invoice_ref
                    ),
                )
            })?;
        if let Some(charge_line_ref) = &line.charge_line_ref
            && charge_line_ref != &order_line.line_ref
        {
            return Err(ServiceTermError::new(
                ProblemCode::IdempotencyConflict,
                "target_mismatch",
                format!(
                    "distribution line {charge_line_ref} does not match order line {}",
                    order_line.line_ref
                ),
            ));
        }
        let expected_cur = order_line.expected_amount.currency;
        if [
            line.total.currency,
            line.allocated.currency,
            line.remaining.currency,
        ]
        .into_iter()
        .any(|cur| cur != expected_cur)
        {
            return Err(ServiceTermError::new(
                ProblemCode::MoneyCurrencyMismatch,
                "currency_mismatch",
                "distribution line currency does not match order line",
            ));
        }
        if line.total.minor != order_line.expected_amount.minor {
            return Err(ServiceTermError::new(
                ProblemCode::IdempotencyConflict,
                "amount_mismatch",
                format!(
                    "distribution line total {} != expected {}",
                    line.total.minor, order_line.expected_amount.minor
                ),
            ));
        }
        if !dist.conservation_ok
            || dist.reconciliation_status == AllocationReconciliationStatus::Discrepancy
        {
            let detail = dist
                .reconciliation_reasons
                .first()
                .cloned()
                .unwrap_or_else(|| "distribution_reconciliation_discrepancy".into());
            return Ok(PaymentCheck::Held(
                WaitReason::PaymentReconciliationHold,
                detail,
            ));
        }
        let Some(pay) = &dist.payment else {
            return Ok(PaymentCheck::Held(
                WaitReason::AwaitingPaymentBasis,
                "missing_payment_basis".into(),
            ));
        };
        if pay.held || pay.refund_mismatch || pay.quarantined_count > 0 || pay.pending {
            let reason = pay
                .discrepancy_reason
                .clone()
                .or_else(|| dist.reconciliation_reasons.first().cloned())
                .unwrap_or_else(|| "payment_held_or_pending".into());
            return Ok(PaymentCheck::Held(
                WaitReason::PaymentReconciliationHold,
                reason,
            ));
        }
        if line.remaining.minor > 0 {
            let detail = if line.allocated.minor > 0 {
                "partial_line_allocation_incomplete"
            } else {
                "unallocated_line_balance_remaining"
            };
            return Ok(PaymentCheck::Held(
                WaitReason::AwaitingPaymentBasis,
                detail.into(),
            ));
        }
        if line.allocated.minor != order_line.expected_amount.minor {
            return Err(ServiceTermError::new(
                ProblemCode::IdempotencyConflict,
                "amount_mismatch",
                format!(
                    "allocated amount {} != expected {}",
                    line.allocated.minor, order_line.expected_amount.minor
                ),
            ));
        }
        if !line.eligible {
            return Ok(PaymentCheck::Held(
                WaitReason::AwaitingFullInvoicePayment,
                dist.reason
                    .clone()
                    .unwrap_or_else(|| "full_payment_required".into()),
            ));
        }
        let Some(allocation_ref) = line.last_allocation_ref.clone() else {
            return Ok(PaymentCheck::Held(
                WaitReason::AwaitingPaymentBasis,
                "missing_allocation_reference".into(),
            ));
        };
        Ok(PaymentCheck::Confirmed(Box::new(Self {
            contract_version: dist.contract_version.clone(),
            distribution_version: dist.distribution_version.clone(),
            distribution_digest: dist.digest.clone(),
            invoice_ref: dist.invoice_ref.clone(),
            obligation_ref: line.obligation_ref.clone(),
            basis_ref: line.basis_ref.clone(),
            allocated_amount: WireMoney::new(line.allocated.minor, line.allocated.currency),
            remaining_amount: WireMoney::new(line.remaining.minor, line.remaining.currency),
            allocation_ref,
            confirmed_at,
        })))
    }
}

/// Whether the technical readiness probe runs without granting paid entitlement (D27b rule).
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProbeEntitlementMode {
    /// Pre-start technical probe without paid entitlement grant or period consumption.
    WithoutPaidEntitlement,
    /// Probe requires a full license prior to start; service start must be held and escalated.
    RequiresFullLicense,
}

/// Technical readiness probe details aligned with the D27b deployment check sequence.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProbeStepCheck {
    /// Target host/resource is provisioned and reachable.
    pub resource_ready: bool,
    /// Placement/assignment version observed on the target (e.g., `7`).
    #[serde(with = "decimal_i64")]
    pub assignment_version: i64,
    /// Entitlement edition verified applicable on the target (e.g., `12`).
    #[serde(with = "decimal_i64")]
    pub edition: i64,
    /// Deployed software build reference.
    pub build_ref: String,
    /// Whether the technical login probe succeeded.
    pub login_probe_passed: bool,
    /// Whether the probe can execute without a full paid license.
    pub probe_mode: ProbeEntitlementMode,
    /// Must be `false` prior to service start (no paid entitlement pre-grant).
    pub has_paid_entitlement_grant: bool,
}

/// Independent readiness confirmation receipt supplied separately from payment.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReadinessEvidence {
    /// Canonical receipt reference for this readiness confirmation.
    pub receipt_ref: String,
    /// Confirmed order identifier matching [`OrderLineRef::order_ref`].
    pub order_ref: String,
    /// Line identifier matching [`OrderLineRef::line_ref`].
    pub line_ref: String,
    /// Exact target installation or site reference.
    pub target_ref: String,
    /// Owning tenant reference.
    pub tenant_ref: String,
    /// Cloud or local target classification.
    pub target_kind: ServiceTargetKind,
    /// Timestamp when readiness was verified (UTC `Z`).
    pub observed_at: UtcTimestamp,
    /// Technical probe evidence (required for [`ServiceTargetKind::CloudSite`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub probe: Option<ProbeStepCheck>,
    /// Contract-defined activation receipt (required for [`ServiceTargetKind::LocalActivation`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub activation_receipt_ref: Option<String>,
}
