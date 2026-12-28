use std::fmt;

use billium_core::{DecimalId, ProblemCode, UtcTimestamp, decimal_i64};
use billium_usage::digest;
use serde::{Deserialize, Serialize};

use super::{NormalizedTariffTerms, SnapshotVersionAnchor, TariffEdition, TariffSelection};

/// Canonical schema identifier for plan change records.
pub const PLAN_CHANGE_SCHEMA_V1: &str = "billium.plan_change.v1";

/// Whether a tariff change applies immediately or waits until period boundary `T`.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangeTiming {
    /// Upgrades and seat additions take effect immediately upon prerequisites.
    EffectiveImmediately,
    /// Downgrades, seat reductions, and slot removals wait until period end `T`.
    PendingEndOfPeriod,
}

/// Lifecycle state of one plan change decision.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanChangeStatus {
    /// Waiting on E33 confirmation or S04 baseline validation.
    WaitingPrerequisites,
    /// Scheduled downgrade held until period boundary `T`.
    ScheduledPendingEop,
    /// Change applied; single Tariffler basis handed off.
    Applied,
}

/// Explicit seat accounting view keeping occupied seats, limit, and remaining rights distinct.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SeatUsageSnapshot {
    /// Currently occupied concurrent seats.
    pub occupied_seats: u32,
    /// Active contractual seat limit (does NOT reflect pending downgrade before `T`).
    pub effective_limit: u32,
    /// Unused paid entitlement (`max(effective_limit - occupied_seats, 0)`).
    pub entitled_remaining: u32,
    /// Seats occupied above the active limit (`max(occupied_seats - effective_limit, 0)`).
    pub excess_seats: u32,
    /// True only when a new seat may be acquired without exceeding `effective_limit`.
    pub new_seat_allowed: bool,
    /// Preserved paid right expiration timestamp (never reset by downgrade refusal/hold).
    pub paid_right_through: UtcTimestamp,
    /// Active edition at the evaluated instant.
    pub active_edition: TariffEdition,
    /// Pending future limit scheduled for `pending_effective_at`, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_limit: Option<u32>,
    /// Timestamp when the pending downgrade becomes effective (`T`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_effective_at: Option<UtcTimestamp>,
}

/// Single authoritative basis handed off to Tariffler to mint one new full S04 snapshot.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TarifflerSnapshotBasis {
    /// Deterministic unique basis reference (`bsn_<hex>`).
    pub basis_ref: String,
    /// Owning tenant reference.
    pub tenant_ref: String,
    /// Contract reference.
    pub contract_ref: String,
    /// Subscription reference.
    pub subscription_ref: String,
    /// Plan change key that triggered this basis.
    pub source_change_key: String,
    /// Command ID of the change.
    pub source_command_id: String,
    /// Previous verified S04 snapshot revision.
    pub prior_snapshot_rev_ref: String,
    /// Previous snapshot policy epoch.
    #[serde(with = "decimal_i64")]
    pub prior_policy_epoch: i64,
    /// Expected epoch of the new snapshot (`prior_policy_epoch + 1`).
    #[serde(with = "decimal_i64")]
    pub expected_new_policy_epoch: i64,
    /// Effective normalized terms for the new snapshot.
    pub terms: NormalizedTariffTerms,
    /// Instant from which the new snapshot becomes valid.
    pub valid_from: UtcTimestamp,
    /// Preserved period end boundary.
    pub preserved_period_end: UtcTimestamp,
    /// RFC 8785 JCS SHA-256 digest covering all fields except `digest`.
    pub digest: String,
}

/// Immutable versioned record of one tariff change request.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PlanChangeRecord {
    /// Closed schema identifier (`billium.plan_change.v1`).
    pub schema: String,
    /// Deterministic key (`plc_<hex>`).
    pub change_key: String,
    /// Idempotent command ID.
    pub command_id: String,
    /// Owning tenant reference.
    pub tenant_ref: String,
    /// Contract reference.
    pub contract_ref: String,
    /// Subscription reference.
    pub subscription_ref: String,
    /// Period reference under which the change was requested.
    pub period_ref: String,
    /// Monotonic subscription plan revision after this record.
    pub revision: DecimalId,
    /// Timing classification (`effective_immediately` or `pending_end_of_period`).
    pub timing: ChangeTiming,
    /// Lifecycle status.
    pub status: PlanChangeStatus,
    /// Previous selection prior to this change.
    pub previous_selection: TariffSelection,
    /// Target selection requested.
    pub target_selection: TariffSelection,
    /// Effective timestamp (`requested_at` for upgrades, `T` for downgrades).
    pub effective_from: UtcTimestamp,
    /// Active period end preserved across waits, refusals, and downgrades.
    pub preserved_period_end: UtcTimestamp,
    /// Wait/hold reason when `status == WaitingPrerequisites`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait_reason: Option<String>,
    /// Single Tariffler snapshot basis ref emitted once applied.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot_basis_ref: Option<String>,
    /// RFC 8785 JCS SHA-256 digest covering all fields except `digest`.
    pub digest: String,
}

impl PlanChangeRecord {
    /// Recompute canonical digest.
    pub fn reseal(&mut self) -> Result<(), PlanChangeError> {
        self.digest.clear();
        self.digest = digest(self, "digest").map_err(|p| {
            PlanChangeError::new(p, "plan_change_digest_failed", "failed to compute digest")
        })?;
        Ok(())
    }
}

/// Read-only comparison between a basis emitted by Billium and the returned S04 snapshot.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SnapshotComparison {
    /// Basis reference checked.
    pub basis_ref: String,
    /// Prior snapshot revision.
    pub prior_snapshot_rev_ref: String,
    /// Returned snapshot revision.
    pub returned_snapshot_rev_ref: String,
    /// True when epoch, edition, seat cap, and revision all match expectations.
    pub matches: bool,
    /// Diagnostic mismatch list (empty when `matches == true`).
    pub mismatches: Vec<String>,
}

/// Read-only rollback view pairing the current active decision with any pending change.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PlanRollbackView {
    /// Subscription reference.
    pub subscription_ref: String,
    /// Current verified snapshot anchor.
    pub active_snapshot: SnapshotVersionAnchor,
    /// Pending end-of-period change, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_change: Option<PlanChangeRecord>,
    /// True if an externally supplied snapshot is older than the active epoch.
    pub external_snapshot_is_stale: bool,
    /// Preserved period end.
    pub preserved_period_end: UtcTimestamp,
}

/// Outcome of a plan change or boundary transition command.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanChangeOutcome {
    /// State progressed to a new revision.
    Updated,
    /// Downgrade recorded as pending until period boundary `T`.
    ScheduledPendingEop,
    /// Idempotent replay; revision and basis count unchanged.
    Replayed,
    /// Prerequisite missing; active rights preserved with wait reason.
    HeldWaiting,
}

/// Structured error preserving active rights when a plan change is refused.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PlanChangeError {
    /// Canonical Billium problem code.
    pub problem: ProblemCode,
    /// Stable machine-readable error code.
    pub code: &'static str,
    /// Non-sensitive diagnostic detail.
    pub detail: String,
    /// Unchanged active seat limit and paid-through timestamp when a subscription exists.
    pub preserved_rights: Option<Box<SeatUsageSnapshot>>,
}

impl PlanChangeError {
    /// Construct a new error without preserved rights.
    pub fn new(problem: ProblemCode, code: &'static str, detail: impl Into<String>) -> Self {
        Self {
            problem,
            code,
            detail: detail.into(),
            preserved_rights: None,
        }
    }

    /// Attach unchanged active rights to this refusal.
    pub fn with_rights(mut self, rights: SeatUsageSnapshot) -> Self {
        self.preserved_rights = Some(Box::new(rights));
        self
    }
}

impl fmt::Display for PlanChangeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} ({:?}): {}", self.code, self.problem, self.detail)
    }
}

impl std::error::Error for PlanChangeError {}
