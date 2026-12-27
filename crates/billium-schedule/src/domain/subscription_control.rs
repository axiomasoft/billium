use std::fmt;

use billium_core::{DecimalId, ProblemCode, UtcTimestamp};
use billium_usage::digest;
use serde::{Deserialize, Serialize};

/// Canonical schema identifier for subscription control records.
pub const SUBSCRIPTION_CONTROL_SCHEMA_V1: &str = "billium.subscription_control.v1";

/// Operational lifecycle state separate from automatic renewal preference.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SubscriptionLifecycleState {
    /// Subscription is active within its paid term.
    Active,
    /// Freeze was requested and waits for shift, document, or queue clearances.
    FreezePending,
    /// Freeze applied after all prerequisites cleared at verified check version.
    Frozen,
    /// Payment overdue on this subscription only (does not affect siblings).
    PastDue,
}

/// Auto-renewal directive bound strictly to one subscription.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "mode",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum RenewalDirective {
    /// Automatic renewal at period end is enabled.
    Enabled,
    /// Automatic renewal is disabled starting at `effective_at` without resetting paid term.
    Disabled {
        /// Date/time from which future renewals are cancelled.
        effective_at: UtcTimestamp,
        /// Explicit business reason.
        reason: String,
        /// Idempotent command ID that recorded the prohibition.
        command_id: String,
        /// Instant when the prohibition was recorded.
        disabled_at: UtcTimestamp,
    },
}

/// Machine-readable blocker preventing a freeze transition from committing.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FreezeBlocker {
    /// One or more operational shifts are still open.
    OpenShift,
    /// One or more documents are not yet confirmed.
    UnconfirmedDocument,
    /// One or more processing queues have pending items (blocks freeze even if shifts closed).
    PendingQueue,
}

/// Point-in-time verification snapshot inspected immediately before committing a freeze.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FreezeReadinessCheck {
    /// Monotonic version of the verification check (CAS before commit).
    pub check_version: DecimalId,
    /// Count of open shifts.
    pub open_shifts: u32,
    /// Count of unconfirmed documents.
    pub unconfirmed_documents: u32,
    /// Count of incomplete/pending queues.
    pub pending_queues: u32,
    /// Verification timestamp (UTC `Z`).
    pub checked_at: UtcTimestamp,
    /// Receipt references backing this verification snapshot.
    pub source_receipt_refs: Vec<String>,
}

impl FreezeReadinessCheck {
    /// Return all active blockers in deterministic sorted order.
    pub fn blockers(&self) -> Vec<FreezeBlocker> {
        let mut out = Vec::new();
        if self.open_shifts > 0 {
            out.push(FreezeBlocker::OpenShift);
        }
        if self.unconfirmed_documents > 0 {
            out.push(FreezeBlocker::UnconfirmedDocument);
        }
        if self.pending_queues > 0 {
            out.push(FreezeBlocker::PendingQueue);
        }
        out
    }

    /// True only when shifts, documents, AND queues are all cleared.
    pub fn is_clear(&self) -> bool {
        self.open_shifts == 0 && self.unconfirmed_documents == 0 && self.pending_queues == 0
    }
}

/// Permitted historical actions on past paid periods (preserved on cancel/freeze/past-due).
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HistoricalAccessAction {
    /// Read historical data for a paid period.
    ReadArchive,
    /// Print trial balance / OSV for a paid period.
    PrintTrialBalance,
    /// Export records for a paid period.
    Export,
    /// Close an already-paid historical period.
    ClosePaidPeriod,
}

/// Result of evaluating whether a subscription should renew at `period_start`.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RenewalDecision {
    /// Eligible for automatic renewal.
    Renew,
    /// Timely or effective cancellation prevents renewal.
    SkipCancelled,
    /// Blocked because the subscription is frozen.
    BlockedFrozen,
    /// Blocked because automatic execution of disputed commands is halted for rollback.
    BlockedAutoExecHalted,
    /// Denied because caller does not own the contract/tenant.
    DeniedForeignContract,
}

/// Outcome returned by subscription control commands.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ControlOutcome {
    /// State changed and revision incremented.
    Updated,
    /// Idempotent replay returning the prior receipt without extra transitions.
    Replayed,
    /// Freeze held pending open shift, unconfirmed document, or pending queue receipts.
    HeldWaitingReceipts,
}

/// Immutable versioned snapshot of one subscription's renewal and freeze state.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SubscriptionControlState {
    /// Closed schema identifier (`billium.subscription_control.v1`).
    pub schema: String,
    /// Subscription identifier.
    pub subscription_ref: String,
    /// Owning contract identifier.
    pub contract_ref: String,
    /// Owning tenant identifier.
    pub tenant_ref: String,
    /// Product code (e.g., `"aifina"`, `"airesto"`).
    pub product_code: String,
    /// Operational lifecycle state.
    pub lifecycle: SubscriptionLifecycleState,
    /// Independent auto-renewal directive.
    pub auto_renew: RenewalDirective,
    /// Preserved end of currently paid service term (never reset by cancel or freeze wait).
    pub paid_through: UtcTimestamp,
    /// Start of current period.
    pub current_period_start: UtcTimestamp,
    /// Start of next scheduled renewal period.
    pub next_period_start: UtcTimestamp,
    /// Monotonic state revision.
    pub revision: DecimalId,
    /// Latest verified freeze check version accepted.
    pub verified_check_version: DecimalId,
    /// Last inspected freeze readiness check, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_freeze_check: Option<FreezeReadinessCheck>,
    /// Active freeze blockers keeping the subscription in `FreezePending`.
    pub waiting_blockers: Vec<FreezeBlocker>,
    /// Instant when freeze committed, if `Frozen`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frozen_at: Option<UtcTimestamp>,
    /// True when automatic execution of disputed commands is halted for rollback verification.
    pub auto_exec_halted: bool,
    /// RFC 8785 JCS SHA-256 digest covering all fields except `digest`.
    pub digest: String,
}

impl SubscriptionControlState {
    /// Recompute the canonical digest.
    pub fn reseal(&mut self) -> Result<(), SubscriptionControlError> {
        self.digest.clear();
        self.digest = digest(self, "digest").map_err(|p| {
            SubscriptionControlError::new(
                p,
                "control_digest_failed",
                "failed to compute subscription control digest",
            )
        })?;
        Ok(())
    }
}

/// Durable command receipt used for lost-response recovery and idempotent replay.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ControlReceipt {
    /// Unique idempotency command ID.
    pub command_id: String,
    /// Canonical digest of the command input payload.
    pub command_digest: String,
    /// Subscription targeted by the command.
    pub subscription_ref: String,
    /// Owning contract reference.
    pub contract_ref: String,
    /// Owning tenant reference.
    pub tenant_ref: String,
    /// Outcome produced on first execution.
    pub outcome: ControlOutcome,
    /// Revision produced by the command.
    pub resulting_revision: DecimalId,
    /// Timestamp when the receipt was persisted (UTC `Z`).
    pub recorded_at: UtcTimestamp,
    /// Captured state snapshot at command completion.
    pub state_snapshot: SubscriptionControlState,
}

/// Read-only rollback reconciliation summary preserving renewal prohibitions.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ControlReconciliationView {
    /// Subscription identifier.
    pub subscription_ref: String,
    /// Current lifecycle state.
    pub lifecycle: SubscriptionLifecycleState,
    /// True when automatic execution of disputed commands is halted.
    pub auto_exec_halted: bool,
    /// True when renewal prohibition remains intact and enforced.
    pub renewal_prohibition_preserved: bool,
    /// Preserved paid term boundary.
    pub paid_through: UtcTimestamp,
    /// Current blockers, if any.
    pub waiting_blockers: Vec<FreezeBlocker>,
    /// Current state digest.
    pub digest: String,
}

/// Structured error preserving active rights when a control command is refused.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SubscriptionControlError {
    /// Canonical Billium problem code.
    pub problem: ProblemCode,
    /// Stable machine-readable error code.
    pub code: &'static str,
    /// Non-sensitive diagnostic detail.
    pub detail: String,
    /// Unchanged subscription state when available.
    pub preserved_state: Option<Box<SubscriptionControlState>>,
}

impl SubscriptionControlError {
    /// Create an error without a preserved state snapshot.
    pub fn new(problem: ProblemCode, code: &'static str, detail: impl Into<String>) -> Self {
        Self {
            problem,
            code,
            detail: detail.into(),
            preserved_state: None,
        }
    }

    /// Attach unchanged state to this refusal.
    pub fn with_state(mut self, state: SubscriptionControlState) -> Self {
        self.preserved_state = Some(Box::new(state));
        self
    }
}

impl fmt::Display for SubscriptionControlError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} ({:?}): {}", self.code, self.problem, self.detail)
    }
}

impl std::error::Error for SubscriptionControlError {}

pub(crate) fn bump_control_rev(current: DecimalId) -> Result<DecimalId, SubscriptionControlError> {
    let next = current.get().checked_add(1).ok_or_else(|| {
        SubscriptionControlError::new(
            ProblemCode::ValidationInvalid,
            "revision_overflow",
            "subscription control revision overflow",
        )
    })?;
    DecimalId::new(next).map_err(|d| {
        SubscriptionControlError::new(ProblemCode::ValidationInvalid, "invalid_revision", d)
    })
}

pub(crate) fn control_command_digest<T: Serialize>(
    value: &T,
) -> Result<String, SubscriptionControlError> {
    digest(value, "digest").map_err(|p| {
        SubscriptionControlError::new(
            p,
            "command_digest_failed",
            "failed to compute command digest",
        )
    })
}

/// Registration input for one independent subscription.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SubscriptionControlInit {
    /// Subscription identifier.
    pub subscription_ref: String,
    /// Owning contract identifier.
    pub contract_ref: String,
    /// Owning tenant identifier.
    pub tenant_ref: String,
    /// Product code (e.g., `"aifina"`, `"airesto"`).
    pub product_code: String,
    /// Current period start (UTC `Z`).
    pub current_period_start: UtcTimestamp,
    /// Paid term end boundary (UTC `Z`).
    pub paid_through: UtcTimestamp,
    /// Next renewal period start (UTC `Z`).
    pub next_period_start: UtcTimestamp,
}

/// Request to disable automatic renewal on one subscription from `effective_at`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DisableRenewalRequest {
    /// Idempotent command ID.
    pub command_id: String,
    /// Target subscription.
    pub subscription_ref: String,
    /// Owning contract reference.
    pub contract_ref: String,
    /// Owning tenant reference.
    pub tenant_ref: String,
    /// Instant from which renewal is prohibited (timely or deferred).
    pub effective_at: UtcTimestamp,
    /// Request timestamp (UTC `Z`).
    pub requested_at: UtcTimestamp,
    /// Explicit reason for disabling renewal.
    pub reason: String,
}

/// Request to freeze one subscription guarded by shift, document, queue, and version checks.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FreezeSubscriptionRequest {
    /// Idempotent command ID.
    pub command_id: String,
    /// Target subscription.
    pub subscription_ref: String,
    /// Owning contract reference.
    pub contract_ref: String,
    /// Owning tenant reference.
    pub tenant_ref: String,
    /// Caller's expected check version (CAS before commit).
    pub expected_check_version: DecimalId,
    /// Fresh inspection of shifts, documents, and pending queues.
    pub check: FreezeReadinessCheck,
    /// Request timestamp (UTC `Z`).
    pub requested_at: UtcTimestamp,
}
