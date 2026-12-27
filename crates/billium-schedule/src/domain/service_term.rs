use std::fmt;

use billium_core::{DecimalId, ProblemCode, UtcTimestamp, WireMoney};
use billium_rating::RatingPeriod;
use billium_usage::digest;
use serde::{Deserialize, Serialize};

use super::{
    AddonProrationQuote, AddonProrationRefusal, Boundary, OrderLineRef, PaymentBasis, PeriodQuote,
    ReadinessEvidence,
};

/// Canonical schema identifier for service term transition records.
pub const SERVICE_TERM_TRANSITION_SCHEMA_V1: &str = "billium.service_term_transition.v1";

/// Canonical contract version for service term transition records.
pub const SERVICE_TERM_TRANSITION_VERSION_V1: &str = "v1";

/// Lifecycle state of one order line's service term decision.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ServiceTermStatus {
    /// One or both independent bases are missing or held on an obstacle.
    Waiting,
    /// Both bases confirmed; service start and end boundaries are frozen.
    Started,
}

/// Machine-readable reason why a service term has not started yet.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WaitReason {
    /// Neither payment nor readiness has been registered.
    AwaitingBothBases,
    /// Payment allocation is missing or not yet complete for this line.
    AwaitingPaymentBasis,
    /// Contract requires full invoice settlement before starting any line.
    AwaitingFullInvoicePayment,
    /// Technical readiness or activation receipt has not been received.
    AwaitingReadinessReceipt,
    /// Distribution envelope has a hold, discrepancy, quarantine, or pending observation.
    PaymentReconciliationHold,
    /// Required cloud probe or local activation receipt is incomplete or failed.
    ReadinessProbeMissing,
    /// D27b preparation rule: full license required before start; escalate to service owner.
    FullLicenseRequiredBeforeStart,
    /// Probe attempted to pre-grant paid entitlement prior to service start.
    PaidEntitlementPreGranted,
    /// Target edition does not match the ordered edition (e.g. `11` vs `12`).
    EditionMismatch,
    /// Target assignment version does not match the ordered version (e.g. `8` vs `7`).
    AssignmentVersionMismatch,
    /// Activation fell on or after the active period end; old price deferred pending next period.
    BoundaryTransitionRequired,
}

/// Recorded obstacle explaining why service start was held.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ServiceObstacle {
    /// Specific wait reason blocking start.
    pub reason: WaitReason,
    /// Human-readable diagnostic message (no secrets or client PII).
    pub detail: String,
    /// True when the obstacle must be escalated to the service owner.
    pub escalate_to_owner: bool,
    /// Timestamp when the obstacle was recorded (UTC `Z`).
    pub observed_at: UtcTimestamp,
}

/// Frozen start and end boundaries produced when a service term starts.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ResolvedServicePeriod {
    /// Half-open UTC service interval `[start, end)`.
    pub service_period: RatingPeriod,
    /// Resolved start boundary in the contract timezone.
    pub start_boundary: Boundary,
    /// Resolved end boundary in the contract timezone.
    pub end_boundary: Boundary,
    /// Contract IANA timezone identifier.
    pub timezone: String,
    /// E32 mid-period add-on proration quote when aligned prorated start applies.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proration_quote: Option<AddonProrationQuote>,
    /// E32 refusal preserving both boundaries when activation reached period end.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proration_refusal: Option<AddonProrationRefusal>,
    /// Next period freshly resolved from next terms on boundary transition.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub boundary_transition_next_period: Option<PeriodQuote>,
    /// Canonical digest of the underlying schedule [`PeriodQuote`].
    pub schedule_period_digest: String,
}

/// Immutable versioned record of one line's service start/end transition decision.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ServiceTermRecord {
    /// Closed schema identifier (`billium.service_term_transition.v1`).
    pub schema: String,
    /// Contract version (`v1`).
    pub contract_version: String,
    /// Deterministic idempotency key derived from `(contract, subscription, line, period)`.
    pub transition_key: String,
    /// Bound E30 order line reference.
    pub order_line: OrderLineRef,
    /// Monotonic version number (unchanged on idempotent replay).
    pub revision: DecimalId,
    /// Current lifecycle state (`waiting` or `started`).
    pub status: ServiceTermStatus,
    /// Sorted list of active wait reasons (empty when `started`).
    pub wait_reasons: Vec<WaitReason>,
    /// Latest blocking obstacle, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub obstacle: Option<ServiceObstacle>,
    /// Confirmed payment basis from E48, when registered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payment_basis: Option<PaymentBasis>,
    /// Accepted readiness evidence, when registered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub readiness_evidence: Option<ReadinessEvidence>,
    /// Frozen service interval once `started` (or boundary transition evidence if deferred).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub service_period: Option<ResolvedServicePeriod>,
    /// Readiness instant that anchored the service start.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_trigger_at: Option<UtcTimestamp>,
    /// Exact frozen amount for this line once `started`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frozen_amount: Option<WireMoney>,
    /// True when the service owner must resolve an obstacle (e.g., full license required).
    pub owner_escalation_required: bool,
    /// True when a readiness receipt must be requested to unblock start.
    pub readiness_receipt_requested: bool,
    /// RFC 8785 JCS SHA-256 digest covering all fields except `digest`.
    pub digest: String,
}

impl ServiceTermRecord {
    /// Recompute and set the canonical RFC 8785 JCS SHA-256 digest.
    pub fn reseal(&mut self) -> Result<(), ServiceTermError> {
        self.digest.clear();
        self.digest = digest(self, "digest").map_err(|problem| {
            ServiceTermError::new(
                problem,
                "record_digest_failed",
                "failed to compute service term record digest",
            )
        })?;
        Ok(())
    }
}

/// Separate adjustment request created when a confirmed term must shift after rollback or delay.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TermShiftAdjustmentRequest {
    /// Original immutable transition key.
    pub transition_key: String,
    /// Original immutable decision digest at the time of request.
    pub original_digest: String,
    /// Original started revision number.
    pub original_revision: DecimalId,
    /// Proposed adjusted start timestamp (UTC `Z`).
    pub proposed_start: UtcTimestamp,
    /// Explicit business justification.
    pub reason: String,
    /// RFC 8785 JCS SHA-256 digest of this adjustment request.
    pub digest: String,
}

/// Read-only reconciliation summary for rollback verification.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ServiceTermSummary {
    /// Transition key.
    pub transition_key: String,
    /// Line reference.
    pub line_ref: String,
    /// Target reference.
    pub target_ref: String,
    /// Tenant reference.
    pub tenant_ref: String,
    /// Current revision.
    pub revision: DecimalId,
    /// Current lifecycle state.
    pub status: ServiceTermStatus,
    /// Frozen start timestamp, when started.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub period_start: Option<UtcTimestamp>,
    /// Frozen end timestamp, when started.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub period_end: Option<UtcTimestamp>,
    /// Frozen amount, when started.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frozen_amount: Option<WireMoney>,
    /// Active wait reasons.
    pub wait_reasons: Vec<WaitReason>,
    /// Record digest.
    pub digest: String,
}

/// Outcome returned from attempting to record payment or readiness.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransitionOutcome {
    /// Record progressed to a new version.
    Updated,
    /// Redelivery matched the existing decision; version, dates, and effect count are unchanged.
    Replayed,
    /// Obstacle prevented start; unconfirmed share remains held and state is preserved.
    Held,
}

/// Structured refusal returned on invalid, tampered, conflicting, or halted operations.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ServiceTermError {
    /// Canonical Billium problem code.
    pub problem: ProblemCode,
    /// Stable machine-readable reason code.
    pub code: &'static str,
    /// Non-sensitive diagnostic detail.
    pub detail: String,
    /// Unchanged record snapshot when an existing transition was preserved.
    pub preserved_record: Option<Box<ServiceTermRecord>>,
}

impl ServiceTermError {
    /// Build a structured error without a preserved record.
    pub fn new(problem: ProblemCode, code: &'static str, detail: impl Into<String>) -> Self {
        Self {
            problem,
            code,
            detail: detail.into(),
            preserved_record: None,
        }
    }

    /// Attach the unchanged record snapshot to this refusal.
    pub fn with_record(mut self, record: ServiceTermRecord) -> Self {
        self.preserved_record = Some(Box::new(record));
        self
    }
}

impl fmt::Display for ServiceTermError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} ({:?}): {}", self.code, self.problem, self.detail)
    }
}

impl std::error::Error for ServiceTermError {}
