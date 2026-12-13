use billium_core::{DecimalId, Money, PrefixedUlid, ProblemCode, UtcTimestamp};
use billium_platform::valid_reference;
use serde::{Deserialize, Serialize};

/// Immutable archive receipt supplied by the host queue. The original signed
/// bytes stay in the secure callback archive, including transport headers.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ArchivedCallback {
    /// Qualified route used to receive the original.
    pub merchant_revision_ref: String,
    /// Host archive handle scoped to the tenant, seller and route.
    pub secure_payload_ref: String,
    /// SHA-256 of the original archived frame.
    pub payload_digest: String,
    /// Event identifier reported at intake. Verification must corroborate it.
    pub provider_event_id: String,
}

/// Durable queue work identity returned at intake and consumed by the reducer.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReduceCallback {
    /// Immutable evidence row.
    pub evidence_ref: PrefixedUlid,
}

/// A successful payment operation authenticated by the qualified merchant driver.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct VerifiedCharge {
    /// Event identity authenticated in the archived frame.
    pub provider_event_id: String,
    /// Provider economic identity independent of event and delivery keys.
    #[serde(default)]
    pub stable_effect_id: String,
    /// Signed operation identity.
    pub operation_ref: String,
    /// Signed account identity.
    pub merchant_account_ref: String,
    /// Actual confirmed amount.
    pub money: Money,
    /// Provider time of the effect.
    pub observed_at: UtcTimestamp,
    /// Authenticated cumulative material; omitted only for legacy immediate charges.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub material: Option<VerifiedMaterial>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
/// Successful operation and its provider-ordered cumulative root snapshot.
pub struct VerifiedMaterial {
    /// Authenticated provider lifecycle state; legacy callbacks imply success.
    #[serde(default)]
    pub state: CallbackState,
    /// Original action whose result was authenticated.
    pub action: super::PaymentAction,
    /// Monotonic numeric provider revision, encoded as a decimal string.
    pub provider_revision: DecimalId,
    /// Total authorization for the root.
    pub authorized_total: Money,
    /// Total captured funds for the root.
    pub captured_total: Money,
    /// Total returned funds for the root.
    pub refunded_total: Money,
    /// Total released authorization for the root.
    pub voided_total: Money,
}

impl VerifiedCharge {
    /// Tie authenticated material to the retained delivery and frozen attempt.
    pub fn validate(
        &self,
        evidence: &ArchivedCallback,
        root: &super::Reservation,
    ) -> Result<(), ProblemCode> {
        if self.provider_event_id != evidence.provider_event_id
            || self.merchant_account_ref != root.admission.merchant.account_ref
            || evidence.merchant_revision_ref != root.admission.merchant.revision_ref
            || self.operation_ref != root.intent.operation_ref
            || self.money != root.intent.money
            || self.money.minor <= 0
            || !valid_reference(&self.stable_effect_id)
        {
            return Err(ProblemCode::ObservationConflict);
        }
        Ok(())
    }

    /// Normalize legacy immediate-charge evidence to its first cumulative snapshot.
    pub fn material(&self) -> Result<VerifiedMaterial, ProblemCode> {
        Ok(self.material.clone().unwrap_or(VerifiedMaterial {
            state: CallbackState::Succeeded,
            action: super::PaymentAction::Execute,
            provider_revision: DecimalId::new(1).map_err(|_| ProblemCode::ValidationInvalid)?,
            authorized_total: self.money,
            captured_total: self.money,
            refunded_total: Money::new(0, self.money.currency),
            voided_total: Money::new(0, self.money.currency),
        }))
    }

    /// Bind provider evidence to the exact frozen root or child attempt.
    pub fn validate_attempt(
        &self,
        evidence: &ArchivedCallback,
        attempt: &super::PaymentAttempt,
    ) -> Result<VerifiedMaterial, ProblemCode> {
        let root = &attempt.reservation;
        let material = self.material()?;
        if self.provider_event_id != evidence.provider_event_id
            || self.merchant_account_ref != root.admission.merchant.account_ref
            || evidence.merchant_revision_ref != root.admission.merchant.revision_ref
            || self.operation_ref != attempt.operation.operation_ref
            || material.action != attempt.operation.action
            || self.money.currency != attempt.operation.money.currency
            || self.money.minor < 0
            || (material.state == CallbackState::Succeeded
                && (self.money.minor == 0 || !valid_reference(&self.stable_effect_id)))
            || (material.state == CallbackState::Failed && self.money.minor != 0)
            || material
                .totals()
                .iter()
                .any(|money| money.currency != self.money.currency || money.minor < 0)
        {
            return Err(ProblemCode::ObservationConflict);
        }
        let effect = match material.action {
            super::PaymentAction::Execute | super::PaymentAction::Capture => {
                material.captured_total
            }
            super::PaymentAction::Authorize => material.authorized_total,
            super::PaymentAction::Refund => material.refunded_total,
            super::PaymentAction::Void => material.voided_total,
            super::PaymentAction::Cancel => return Err(ProblemCode::ObservationConflict),
        };
        if self.money.minor > effect.minor {
            return Err(ProblemCode::ObservationConflict);
        }
        Ok(material)
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
/// Normalized provider material status, independent of delivery success.
pub enum CallbackState {
    /// Accepted and still processing.
    Pending,
    /// Provider cannot yet establish an outcome.
    Unknown,
    /// Positive authenticated economic effect.
    #[default]
    Succeeded,
    /// Terminal authenticated absence of an effect.
    #[serde(alias = "declined", alias = "no_effect")]
    Failed,
}

impl CallbackState {
    /// Pinned payment observation status vocabulary.
    pub fn wire(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Unknown => "accepted-unknown",
            Self::Succeeded => "succeeded",
            Self::Failed => "failed-terminal",
        }
    }

    /// Reject terminal regressions while retaining exceptional late success.
    pub fn may_follow(self, prior: Self) -> bool {
        match prior {
            Self::Succeeded => self == Self::Succeeded,
            Self::Failed => matches!(self, Self::Failed | Self::Succeeded),
            _ => true,
        }
    }
}

impl VerifiedMaterial {
    /// All cumulative monetary dimensions in stable order.
    pub fn totals(&self) -> [Money; 4] {
        [
            self.authorized_total,
            self.captured_total,
            self.refunded_total,
            self.voided_total,
        ]
    }

    /// Cumulative material cannot decrease an accepted dimension.
    pub fn covers(&self, prior: &Self) -> bool {
        self.totals()
            .iter()
            .zip(prior.totals())
            .all(|(next, old)| next.minor >= old.minor)
    }
}
