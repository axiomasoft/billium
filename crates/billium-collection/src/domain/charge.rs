use crate::{ConsentKey, add_seconds};
use billium_core::{DecimalId, ProblemCode, UtcTimestamp};
use billium_platform::valid_reference;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Authenticated classification of a definitive provider refusal.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeclineCategory {
    /// Insufficient available funds.
    InsufficientFunds,
    /// Definitive transient network refusal.
    TemporaryNetwork,
    /// Issuer temporarily unavailable.
    IssuerUnavailable,
    /// Retryable provider refusal.
    SoftDecline,
    /// Saved card expired.
    CardExpired,
    /// Issuer prohibits the charge.
    DoNotHonor,
    /// Fraud control refusal.
    FraudSuspected,
    /// Invalid funding account.
    InvalidAccount,
    /// Mandate withdrawn.
    RevokedMandate,
    /// Permanent refusal.
    HardDecline,
}

/// Explicit bounded retry policy for saved-method charges.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DunningChargePolicy {
    /// Upper bound on definitive business refusals.
    pub max_business_declines: u32,
    /// Explicitly permitted refusal classifications.
    pub retryable_declines: Vec<DeclineCategory>,
    /// Exact multiplier in basis points.
    pub backoff_multiplier_bps: u32,
    /// Maximum scheduled backoff.
    pub max_backoff_seconds: u32,
    /// Deterministic spread added within the maximum backoff.
    #[serde(default)]
    pub jitter_max_seconds: u32,
}

impl DunningChargePolicy {
    /// Reject unbounded retry policies.
    pub fn validate(&self) -> Result<(), ProblemCode> {
        if self.max_business_declines == 0
            || self.max_business_declines > 100
            || self.backoff_multiplier_bps < 10_000
            || self.max_backoff_seconds == 0
        {
            return Err(ProblemCode::ValidationInvalid);
        }
        Ok(())
    }

    /// Apply the donor's integer-floor basis-point delay within the original deadline.
    pub fn retry_at(
        &self,
        category: DeclineCategory,
        declines: u32,
        delay: u32,
        at: UtcTimestamp,
        deadline: UtcTimestamp,
    ) -> Result<Option<UtcTimestamp>, ProblemCode> {
        self.validate()?;
        if declines == 0
            || declines >= self.max_business_declines
            || !self.retryable_declines.contains(&category)
        {
            return Ok(None);
        }
        let seconds = (u128::from(delay) * u128::from(self.backoff_multiplier_bps) / 10_000)
            .max(u128::from(delay));
        let seconds = u32::try_from(seconds.min(u128::from(self.max_backoff_seconds)))
            .map_err(|_| ProblemCode::ValidationInvalid)?;
        let next = add_seconds(at, seconds)?;
        Ok((next.inner() <= deadline.inner()).then_some(next))
    }

    /// Spread a retry reproducibly using the donor's case/step/UTC-microsecond identity.
    pub fn jittered_retry_at(
        &self,
        base: UtcTimestamp,
        at: UtcTimestamp,
        deadline: UtcTimestamp,
        identity: (&str, &str),
    ) -> Result<Option<UtcTimestamp>, ProblemCode> {
        let timestamp = format!("{:.6}", at.inner());
        let digest = Sha256::digest(format!("{}\0{}\0{timestamp}", identity.0, identity.1));
        let sample = u32::from_be_bytes([digest[0], digest[1], digest[2], digest[3]]);
        let jitter = u64::from(sample) % (u64::from(self.jitter_max_seconds) + 1);
        let base_seconds = base.inner().as_second() - at.inner().as_second();
        let remaining = i64::from(self.max_backoff_seconds)
            .checked_sub(base_seconds)
            .filter(|remaining| *remaining >= 0)
            .ok_or(ProblemCode::ValidationInvalid)?;
        let seconds = u32::try_from(jitter.min(remaining.unsigned_abs()))
            .map_err(|_| ProblemCode::ValidationInvalid)?;
        let next = add_seconds(base, seconds)?;
        Ok((next.inner() <= deadline.inner()).then_some(next))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
/// Exclusive owner of recurring scheduling.
pub enum RecurringOwnerMode {
    /// Billium controls charge scheduling.
    BilliumScheduler,
    /// Provider controls recurring charges.
    ProviderAutonomousSubscription,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
/// Versioned host authority for an agreement component.
pub struct RecurringOwner {
    /// Host agreement identity.
    pub agreement_ref: String,
    /// Host component identity.
    pub component_ref: String,
    /// Identity of the scheduling authority.
    pub owner_ref: String,
    /// Consecutive compare-and-set revision.
    pub revision: DecimalId,
    /// Generation invalidating previously admitted work.
    pub generation: DecimalId,
    /// Scheduling responsibility.
    pub mode: RecurringOwnerMode,
    /// Whether this authority remains active.
    pub active: bool,
}

impl RecurringOwner {
    /// Validate opaque host references.
    pub fn validate(&self) -> Result<(), ProblemCode> {
        if ![&self.agreement_ref, &self.component_ref, &self.owner_ref]
            .into_iter()
            .all(|value| valid_reference(value))
        {
            return Err(ProblemCode::ValidationInvalid);
        }
        Ok(())
    }

    /// Require the exact active scheduler and generation pinned by the case.
    pub fn permits(&self, target: &DunningCollection) -> Result<(), ProblemCode> {
        if !self.active
            || self.mode != RecurringOwnerMode::BilliumScheduler
            || &target.owner != self
        {
            return Err(ProblemCode::OperationFinancialHold);
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
/// Immutable mandate and generation pinned to a case.
pub struct DunningCollection {
    /// Saved-method consent pinned by the case.
    pub key: ConsentKey,
    /// Scheduling ownership pinned by the case.
    pub owner: RecurringOwner,
}
