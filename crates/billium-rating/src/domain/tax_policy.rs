use billium_core::{BusinessDate, DecimalId, ProblemCode};
use billium_platform::valid_reference;
use serde::{Deserialize, Serialize};

/// Host-published validity of an opaque billing tax correction policy.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TaxCorrectionPolicy {
    /// Stable host policy identity.
    pub policy_ref: String,
    /// Immutable host edition.
    pub policy_version: String,
    /// First permitted correction date, inclusive.
    pub effective_from: BusinessDate,
    /// Last permitted correction date, inclusive.
    pub effective_to: Option<BusinessDate>,
}

impl TaxCorrectionPolicy {
    /// Validate publication metadata without interpreting jurisdictional rules.
    pub fn validate(&self) -> Result<(), ProblemCode> {
        if !valid_reference(&self.policy_ref)
            || !valid_reference(&self.policy_version)
            || self
                .effective_to
                .is_some_and(|end| end < self.effective_from)
        {
            return Err(ProblemCode::ValidationInvalid);
        }
        Ok(())
    }

    /// Require the host-selected correction date to remain within the published interval.
    pub fn permits(&self, date: BusinessDate) -> Result<(), ProblemCode> {
        self.validate()?;
        if date < self.effective_from || self.effective_to.is_some_and(|end| date > end) {
            return Err(ProblemCode::OperationFinancialHold);
        }
        Ok(())
    }
}

/// Optimistic publication command input.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PublishTaxPolicyInput {
    /// Current frontier revision, absent for first publication.
    pub expected_revision: Option<DecimalId>,
    /// Host-approved policy metadata.
    pub policy: TaxCorrectionPolicy,
}

/// Current append-only policy frontier returned by SemanticQuery.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TaxPolicyHead {
    /// Exact policy revision and digest to pin in correction commands.
    pub pin: TaxPolicyPin,
    /// Immutable host edition metadata.
    pub policy: TaxCorrectionPolicy,
}

/// Authority pinned to a replacement tax snapshot.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TaxPolicyPin {
    /// Stable policy identity.
    pub policy_ref: String,
    /// Monotonic published frontier revision.
    pub revision: DecimalId,
    /// Canonical digest of the published metadata.
    pub digest: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validity_is_inclusive_and_missing_end_is_open() -> Result<(), Box<dyn std::error::Error>> {
        let mut policy = TaxCorrectionPolicy {
            policy_ref: "billing-tax".into(),
            policy_version: "v1".into(),
            effective_from: "2026-01-01".parse()?,
            effective_to: Some("2026-12-31".parse()?),
        };
        for date in ["2026-01-01", "2026-12-31"] {
            policy.permits(date.parse()?)?;
        }
        for date in ["2025-12-31", "2027-01-01"] {
            assert_eq!(
                policy.permits(date.parse()?),
                Err(ProblemCode::OperationFinancialHold)
            );
        }
        policy.effective_to = None;
        policy.permits("2100-01-01".parse()?)?;
        policy.effective_to = Some("2025-12-31".parse()?);
        assert_eq!(policy.validate(), Err(ProblemCode::ValidationInvalid));
        Ok(())
    }
}
